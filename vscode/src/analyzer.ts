/**
 * @module analyzer
 *
 * Manages asynchronous semantic analysis for the Blowfish VS Code language server.
 *
 * This module bridges the fast lexical index ({@link Source} / {@link Workspace})
 * and the external `bf-analyzer` compiler worker process communicating over
 * newline-delimited JSON on stdio. It provides:
 * - Dependency-graph snapshotting with deterministic synthetic module names.
 * - Debounced, epoch-guarded background diagnostic publishing mapped back to LSP
 *   {@link Diagnostic} objects.
 * - Low-latency inferred type-site caching and ephemeral recovery snapshots for
 *   hover and completion requests (including dangling `.` / `?.` member access).
 */

import { spawn, ChildProcessWithoutNullStreams } from "node:child_process";
import path from "node:path";
import { createInterface } from "node:readline";
import { Diagnostic, Position, Range } from "vscode-languageserver/node";
import { Source } from "./indexer";
import { Workspace, stdlib } from "./workspace";

/**
 * Serializable module payload sent to the `bf-analyzer` worker.
 *
 * `imports` maps each resolved qualified import prefix (e.g. `foo::bar`) to the
 * synthetic or stdlib module name assigned in the same snapshot.
 */
type Module = { name: string; text: string; imports: Record<string, string> };

/**
 * Raw compiler diagnostic emitted by `bf-analyzer` for a module in a snapshot.
 */
type Issue = {
  /** Zero-based index into the snapshot's `files` array identifying the source file. */
  file: number;
  /** UTF-16 start offset within the referenced file's document. */
  start: number;
  /** UTF-16 end offset (exclusive) within the referenced file's document. */
  end: number;
  /** Compiler diagnostic code. */
  code: string;
  /** LSP severity value: `1` for error, `2` for warning. */
  severity: 1 | 2;
  /** Primary human-readable diagnostic message. */
  message: string;
  /** Supplementary note lines appended to `message`. */
  notes: string[];
};

/**
 * Inferred expression type site returned by `bf-analyzer` for the root file:
 * `[startOffset, endOffset, typeText, structuralFields]`.
 *
 * Offsets are UTF-16 code-unit positions into the analyzed text, and each entry
 * in `structuralFields` is a `[fieldName, fieldType]` pair. Consumers such as
 * `Features` prefer the innermost site ending at a receiver token.
 */
export type Site = [number, number, string, [string, string][]];

/**
 * JSON response frame returned by `bf-analyzer` for a single snapshot request.
 */
type Reply = { types: Site[]; diagnostics: Issue[] };

/**
 * Self-contained compilation snapshot built for one root document.
 *
 * `modules`, `files`, and `via` are parallel arrays ordered post-order so the
 * root file is always the last element. Each `via[i]` holds the token index in
 * the root file through which dependency `files[i]` was first reached (`-1` for
 * the root itself).
 */
type Snapshot = { modules: Module[]; files: Source[]; via: number[] };

/**
 * Builds a dependency-closed {@link Snapshot} rooted at `root`, substituting
 * `text` for the root file's contents while keeping dependencies at their current
 * workspace text.
 *
 * Follows module prefixes only. Resolving exported symbols here would drop
 * unknown/private imports before the compiler could diagnose them.
 *
 * @param ws - Workspace providing module root bindings and file lookups.
 * @param root - Entry document being analyzed.
 * @param text - Source text to analyze for `root` (may be a transient edit snapshot).
 * @returns Post-order snapshot ending with `root`.
 */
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
    // Use a null-prototype map so import prefixes like "constructor" cannot collide with Object.prototype.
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

/**
 * Translates raw worker {@link Issue} entries into LSP {@link Diagnostic} objects.
 *
 * Synthetic `editor_<n>` names in messages and notes are rewritten back to their
 * source file basenames. Issues originating in an imported dependency are anchored
 * on the root file's import token (via `Snapshot.via`) with the original file
 * location preserved in `relatedInformation`.
 *
 * @param s - Snapshot that produced `issues`.
 * @param issues - Diagnostics returned by `bf-analyzer`.
 * @returns LSP diagnostics ready to publish for the root document.
 */
function diagnostics(s: Snapshot, issues: Issue[]): Diagnostic[] {
  // `visit` appends in post-order, so the root document is always last.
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

/**
 * Supervises a single `bf-analyzer` child process over stdio JSON lines.
 *
 * One outstanding line at a time makes cancellation and restarts unambiguous.
 * An old process can never satisfy a request sent to its replacement.
 */
class Worker {
  private child?: ChildProcessWithoutNullStreams;
  private pending?: (reply?: Reply) => void;

  /**
   * @param log - Sink for worker errors, stderr output, and timeout notices.
   */
  constructor(private log: (message: string) => void) {}

  /**
   * Terminates the active worker process, if any, and resolves any pending
   * request with `undefined`.
   */
  stop() {
    const child = this.child;
    this.child = undefined;
    this.pending?.();
    child?.kill();
  }

  /**
   * Spawns the platform-specific `bf-analyzer` executable co-located with this
   * bundle and wires stdio line framing and failure handling.
   *
   * @returns The newly spawned child process.
   */
  private start() {
    const exe = path.join(
      __dirname,
      process.platform === "win32" ? "bf-analyzer.exe" : "bf-analyzer",
    );
    const child = (this.child = spawn(exe, [], { windowsHide: true }));
    // Guard callbacks with identity comparison so a dying predecessor cannot tear down its replacement.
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

  /**
   * Sends a snapshot to the worker (spawning it lazily if needed) and waits for
   * the single JSON line response.
   *
   * Enforces a 10-second timeout; on timeout the worker is stopped and `undefined`
   * is returned. Callers must ensure no other `run()` call is currently in flight.
   *
   * @param modules - Serialized snapshot modules to analyze.
   * @returns Parsed {@link Reply}, or `undefined` on error, cancellation, or timeout.
   */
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

/**
 * Queued analysis work item processed sequentially by {@link Analyzer.pump}.
 */
type Job = {
  /** Target document being analyzed. */
  file: Source;
  /** Source text submitted for `file` (may differ from `file.text` for recovery snapshots). */
  text: string;
  /** Resolves the caller with inferred type sites, or `undefined` if canceled/failed. */
  finish: (sites?: Site[]) => void;
  /** When `true`, publishes diagnostics and updates `dependencies`/`cache`; otherwise acts as a transient query. */
  publish: boolean;
};

/**
 * Orchestrates background diagnostic publishing and on-demand type-site queries
 * for open Blowfish documents.
 *
 * Uses monotonic `epoch` invalidation and a debounced dirty set so stale worker
 * responses are never published, while prioritizing short-deadline completion and
 * hover queries ahead of queued diagnostic jobs.
 */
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

  /**
   * @param ws - Workspace providing open documents, trust state, and module resolution.
   * @param send - Callback that publishes LSP diagnostics for a document URI and version.
   * @param log - Diagnostic logging callback forwarded to the underlying worker.
   */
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

  /**
   * Returns whether semantic analysis should run for `file`.
   *
   * Skips analysis when diagnostics are disabled, the workspace is untrusted, or
   * the document belongs to the bundled stdlib or a read-only `blowfish:` archive.
   */
  private active(file: Source) {
    return (
      this.enabled &&
      this.ws.trusted &&
      !file.path.startsWith(stdlib + path.sep) &&
      !file.doc.uri.startsWith("blowfish:")
    );
  }

  /**
   * Updates analyzer settings, resets any in-flight work, and schedules a fresh
   * pass across all open documents.
   *
   * @param settings - User configuration; `diagnostics` defaults to enabled and
   *   `diagnosticDelay` is clamped to `[0, 2000]` ms (default `160`).
   */
  configure(settings: { diagnostics?: boolean; diagnosticDelay?: number }) {
    this.enabled = settings.diagnostics !== false;
    this.delay = Math.max(0, Math.min(2000, settings.diagnosticDelay ?? 160));
    this.stop();
    this.changed();
  }

  /**
   * Cancels all pending/in-flight jobs, clears caches and dependency tracking,
   * and shuts down the `bf-analyzer` worker process.
   */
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

  /**
   * Invalidates affected documents after a workspace edit, close, or watched-file
   * change and schedules a debounced diagnostic run.
   *
   * @param uri - URI of the changed or closed document; omit to invalidate all open documents.
   * @param closed - When `true`, immediately clears published diagnostics for `uri`.
   */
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
      // Re-dirty files with non-std imports and zero recorded deps so newly appearing modules get picked up.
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

  /**
   * Drains {@link queue} sequentially so only one request is in flight on the
   * worker at a time.
   *
   * Results from superseded epochs are discarded silently. Publishing jobs record
   * the transitive dependency URI set (excluding the root itself), cache inferred
   * sites, and emit LSP diagnostics; non-publishing jobs only populate `lastQuery`.
   */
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
            // `s.files` ends with the root file, so slice it off to keep only dependency URIs.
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

  /**
   * Returns inferred type sites for `file` to power hover and completion.
   *
   * When `pos` is omitted (e.g. hover), returns cached sites immediately if
   * present. When `pos` is given (e.g. completion), recovers a dangling `.` or
   * `?.` in a private snapshot without publishing errors from that snapshot. A
   * slow compiler must not block the lexical index, so on-demand queries are
   * prioritized ahead of background jobs and fall back to cached sites after 80 ms.
   *
   * @param file - Active document being queried.
   * @param pos - Optional cursor position for member-access recovery.
   * @returns Inferred {@link Site} list, or cached/empty sites on timeout or inactive files.
   */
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
      // Preserve existing call syntax instead of blanking out a dot before an argument list.
      if (file.word(i + 2) === "(") {
        if (this.cache.has(file)) return this.cache.get(file)!;
      } else {
        text =
          text.slice(0, dot.start) +
          " ".repeat(end - dot.start) +
          text.slice(end);
      }
      // Complete a still-open body when the user types at EOF so the worker can type-check the receiver.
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
      // Prepend interactive queries ahead of background diagnostic jobs.
      this.queue.unshift(job);
      void this.pump();
    });
  }
}
