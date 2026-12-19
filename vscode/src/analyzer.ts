import { spawn, ChildProcessWithoutNullStreams } from "node:child_process";
import path from "node:path";
import { createInterface } from "node:readline";
import { Diagnostic, Position, Range } from "vscode-languageserver/node";
import { Source } from "./indexer";
import { Workspace, stdlib } from "./workspace";

type Module = { name: string; text: string; imports: Record<string, string> };
type Issue = {
  file: number;
  start: number;
  end: number;
  code: string;
  severity: 1 | 2;
  message: string;
  notes: string[];
};
export type Site = [number, number, string, [string, string][]];
type Reply = { types: Site[]; diagnostics: Issue[] };
type Snapshot = { modules: Module[]; files: Source[]; via: number[] };

// Follow module prefixes only. Resolving exported symbols here would drop
// unknown/private imports before the compiler could diagnose them.
function snapshot(ws: Workspace, root: Source, text: string): Snapshot {
  const modules: Module[] = [],
    files: Source[] = [],
    via: number[] = [];
  const names = new Map<string, string>();
  function visit(file: Source, through: number): string {
    const known = names.get(file.path);
    if (known) return known;
    const isStdlibFile =
      path.basename(path.dirname(file.path)) === "stdlib" ||
      file.path.startsWith(stdlib + path.sep);
    const name = isStdlibFile
      ? "std::" + path.basename(file.path, ".bf")
      : "editor_" + names.size;
    names.set(file.path, name);
    const imports: Record<string, string> = Object.create(null);
    for (const imp of file.imports) {
      if (imp.path[0] === "std") continue;
      let binding = ws.roots(file).get(imp.path[0]);
      for (let n = 1; binding?.module; n++) {
        if (binding.module.endsWith(".bf")) {
          const dep = ws.file(binding.module);
          if (dep)
            imports[imp.path.slice(0, n).join("::")] = visit(
              dep,
              file === root ? imp.at : through,
            );
          break;
        }
        if (n >= imp.path.length) break;
        binding = ws.members(binding).find((b) => b.name === imp.path[n]);
      }
    }
    modules.push({ name, text: file === root ? text : file.text, imports });
    files.push(file);
    via.push(through);
    return name;
  }
  visit(root, -1);
  return { modules, files, via };
}

function diagnostics(s: Snapshot, issues: Issue[]): Diagnostic[] {
  const root = s.files.at(-1)!;
  const displayNames = new Map(
    s.modules.map((m, i) => [m.name, path.basename(s.files[i].path, ".bf")]),
  );
  return issues.map((d) => {
    const file = s.files[d.file];
    const range = Range.create(
      file.doc.positionAt(d.start),
      file.doc.positionAt(d.end),
    );
    const message = [d.message, ...d.notes]
      .join("\n")
      .replace(/\beditor_\d+\b/g, (name) => displayNames.get(name) ?? name);
    const result: Diagnostic = {
      range,
      message,
      source: "bf",
      severity: d.severity,
      code: d.code,
    };
    if (file !== root) {
      const t = root.tokens[s.via[d.file]];
      result.range = Range.create(
        root.doc.positionAt(t.start),
        root.doc.positionAt(t.end),
      );
      result.message =
        path.basename(file.path) +
        " (" +
        (range.start.line + 1) +
        "): " +
        message;
      result.relatedInformation = [
        { location: { uri: file.doc.uri, range }, message },
      ];
    }
    return result;
  });
}

// One outstanding line at a time makes cancellation and restarts unambiguous.
// An old process can never satisfy a request sent to its replacement.
class Worker {
  private child?: ChildProcessWithoutNullStreams;
  private pending?: (reply?: Reply) => void;
  constructor(private log: (message: string) => void) {}
  stop() {
    const child = this.child;
    this.child = undefined;
    this.pending?.();
    child?.kill();
  }
  private start() {
    const exe = path.join(
      __dirname,
      process.platform === "win32" ? "bf-analyzer.exe" : "bf-analyzer",
    );
    const child = (this.child = spawn(exe, [], { windowsHide: true }));
    const fail = (reason: unknown) => {
      if (this.child !== child) return;
      this.log("Blowfish analysis unavailable: " + reason);
      this.stop();
    };
    child.on("error", fail);
    child.stdin.on("error", fail);
    child.on("exit", (code) => fail("worker exited " + code));
    child.stderr.on("data", (data) => this.log(String(data)));
    createInterface({ input: child.stdout }).on("line", (line) => {
      if (this.child !== child) return;
      try {
        const reply = JSON.parse(line);
        if (reply.error) this.log(reply.error);
        this.pending?.(reply.error ? undefined : reply);
      } catch (err) {
        fail(err);
      }
    });
    return child;
  }
  run(modules: Module[]) {
    const child = this.child ?? this.start();
    return new Promise<Reply | undefined>((resolve) => {
      const timer = setTimeout(() => {
        this.log("Blowfish analysis timed out");
        this.stop();
      }, 10000);
      this.pending = (reply) => {
        clearTimeout(timer);
        this.pending = undefined;
        resolve(reply);
      };
      child.stdin.write(JSON.stringify(modules) + "\n");
    });
  }
}

type Job = {
  file: Source;
  text: string;
  finish: (sites?: Site[]) => void;
  publish: boolean;
};
export class Analyzer {
  private worker: Worker;
  private timer?: NodeJS.Timeout;
  private queue: Job[] = [];
  private busy = false;
  private epoch = 0;
  private cache = new Map<Source, Site[]>();
  private lastQuery?: { file: Source; text: string; sites: Site[] };
  private dependencies = new Map<Source, Set<string>>();
  private dirty = new Set<Source>();
  private enabled = true;
  private delay = 160;
  constructor(
    private ws: Workspace,
    private send: (
      uri: string,
      version: number | undefined,
      issues: Diagnostic[],
    ) => void,
    private log: (message: string) => void,
  ) {
    this.worker = new Worker(log);
  }
  private active(file: Source) {
    return (
      this.enabled &&
      this.ws.trusted &&
      !file.path.startsWith(stdlib + path.sep) &&
      !file.doc.uri.startsWith("blowfish:")
    );
  }
  configure(settings: { diagnostics?: boolean; diagnosticDelay?: number }) {
    this.enabled = settings.diagnostics !== false;
    this.delay = Math.max(0, Math.min(2000, settings.diagnosticDelay ?? 160));
    this.stop();
    this.changed();
  }
  stop() {
    this.epoch++;
    clearTimeout(this.timer);
    this.worker.stop();
    this.queue.splice(0).forEach((job) => job.finish());
    this.dirty.clear();
    this.cache.clear();
    this.lastQuery = undefined;
    this.dependencies.clear();
  }
  changed(uri?: string, closed = false) {
    this.epoch++;
    clearTimeout(this.timer);
    for (const job of this.queue.splice(0)) job.finish();
    this.lastQuery = undefined;
    if (closed && uri) this.send(uri, undefined, []);
    const open = new Set(this.ws.open.values());
    for (const old of this.dependencies.keys())
      if (!open.has(old)) {
        this.dependencies.delete(old);
        this.cache.delete(old);
      }
    for (const old of this.dirty) if (!open.has(old)) this.dirty.delete(old);
    for (const file of open) {
      if (!this.active(file)) {
        this.send(file.doc.uri, file.doc.version, []);
        continue;
      }
      const deps = this.dependencies.get(file);
      if (
        !uri ||
        !deps ||
        file.doc.uri === uri ||
        deps.has(uri) ||
        file.imports.some((i) => i.path[0] !== "std" && !deps.size)
      ) {
        this.cache.delete(file);
        this.dirty.add(file);
      }
    }
    this.timer = setTimeout(() => {
      for (const file of this.dirty)
        this.queue.push({
          file,
          text: file.text,
          publish: true,
          finish: () => {},
        });
      void this.pump();
    }, this.delay);
  }
  private async pump() {
    if (this.busy) return;
    this.busy = true;
    while (this.queue.length) {
      const epoch = this.epoch,
        job = this.queue.shift()!;
      const { file } = job;
      try {
        const s = snapshot(this.ws, file, job.text);
        const result = await this.worker.run(s.modules);
        if (epoch === this.epoch && result) {
          if (job.publish) {
            this.dependencies.set(
              file,
              new Set(s.files.slice(0, -1).map((f) => f.doc.uri)),
            );
            this.dirty.delete(file);
            this.cache.set(file, result.types);
            this.send(
              file.doc.uri,
              file.doc.version,
              diagnostics(s, result.diagnostics),
            );
          }
          if (!job.publish)
            this.lastQuery = { file, text: job.text, sites: result.types };
          job.finish(result.types);
          continue;
        }
        if (epoch === this.epoch && job.publish)
          this.send(file.doc.uri, file.doc.version, []);
      } catch (err) {
        this.log(String(err));
      }
      job.finish();
    }
    this.busy = false;
  }
  // Recover a dangling dot in a private snapshot only. Never publish errors
  // from that snapshot. A slow compiler must not block the lexical index.
  async sites(file: Source, pos?: Position): Promise<Site[]> {
    if (!this.active(file)) return [];
    let text = file.text;
    if (pos) {
      const off = file.doc.offsetAt(pos);
      let i = file.before(off);
      const word = file.tokens[i];
      if (word && /^[\p{ID_Start}_]/u.test(word.text) && off <= word.end) i--;
      const dot = file.tokens[i];
      if (!dot || ![".", "?."].includes(dot.text))
        return this.cache.get(file) ?? [];
      const end = word === dot ? dot.end : word.end;
      if (file.word(i + 2) === "(") {
        if (this.cache.has(file)) return this.cache.get(file)!;
      } else {
        text =
          text.slice(0, dot.start) +
          " ".repeat(end - dot.start) +
          text.slice(end);
      }
      // Complete a still-open body when the user types at EOF.
      if (!text.slice(end).trim()) {
        for (let j = i; j >= 0; j--) {
          const token = file.tokens[j];
          if (token.pair === undefined && ["{", "(", "["].includes(token.text))
            text += token.text === "{" ? "}" : token.text === "(" ? ")" : "]";
        }
      }
    } else if (this.cache.has(file)) return this.cache.get(file)!;
    if (this.lastQuery?.file === file && this.lastQuery.text === text)
      return this.lastQuery.sites;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        const index = this.queue.indexOf(job);
        if (index !== -1) this.queue.splice(index, 1);
        resolve(this.cache.get(file) ?? []);
      }, 80);
      const job: Job = {
        file,
        text,
        publish: false,
        finish: (sites) => {
          clearTimeout(timer);
          resolve(sites ?? this.cache.get(file) ?? []);
        },
      };
      this.queue.unshift(job);
      void this.pump();
    });
  }
}
