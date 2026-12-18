import { homedir } from "node:os";
import { maxSatisfying } from "semver";
import fs from "node:fs";
import path from "node:path";
import { createHash } from "node:crypto";
import { unzipSync } from "fflate";
import { URI } from "vscode-uri";
import { TextDocument } from "vscode-languageserver-textdocument";
import { CompletionItemKind as Kind } from "vscode-languageserver/node";
import { Source, Binding, identifier } from "./indexer";

export const stdlib = path.resolve(__dirname, "../stdlib");
const key = (p: string) => (process.platform === "win32" ? p.toLowerCase() : p);
const alias = (name: string) => name.split("/").at(-1)!.replaceAll("-", "_");
type Dependency = {
  alias?: string;
  source?: {
    path?: string;
    zip?: string;
    sha256?: string;
    registry?: string;
    version?: string;
  };
};
interface Manifest {
  name?: string;
  main?: string;
  root?: string;
  dependencies?: Record<string, Dependency>;
  test?: { dir?: string; dev_dependencies?: Record<string, Dependency> };
  registries?: Record<string, string>;
}
interface Project {
  root: string;
  src: string;
  entry: string;
  manifest: Manifest;
  test: boolean;
}
function isFile(p: string) {
  try {
    return fs.statSync(p, { throwIfNoEntry: false })?.isFile() ?? false;
  } catch {
    return false;
  }
}

export class Workspace {
  open = new Map<string, Source>();
  private cache = new Map<string, { stamp: string; file: Source }>();
  virtual = new Map<string, string>();
  private archives = new Map<string, string>();
  private projects = new Map<string, Project>();
  private exports = new Map<Source, Binding[]>();
  private resolving = new Set<Source>();
  private namespaces = new Map<Source, Map<string, Binding>>();
  constructor(
    public trusted = true,
    public packages: Record<string, string> = {},
  ) {}
  change(doc: TextDocument) {
    const uri = URI.parse(doc.uri);
    const file = new Source(doc, uri.scheme === "file" ? uri.fsPath : doc.uri);
    this.open.set(key(file.path), file);
    this.invalidate();
  }
  close(uri: string) {
    const u = URI.parse(uri);
    this.open.delete(key(u.scheme === "file" ? u.fsPath : uri));
    this.invalidate();
  }
  invalidate() {
    this.projects.clear();
    this.exports.clear();
    this.resolving.clear();
    this.namespaces.clear();
  }
  // Dependencies outside the workspace may change without a VS Code watch event.
  begin(doc: TextDocument) {
    this.invalidate();
    const u = URI.parse(doc.uri);
    return this.open.get(key(u.scheme === "file" ? u.fsPath : doc.uri))!;
  }
  private read(p: string): string | undefined {
    if (this.virtual.has(p)) return this.virtual.get(p);
    if (p.startsWith("blowfish:")) return;
    if (!this.trusted && !p.startsWith(stdlib + path.sep)) return;
    try {
      if (isFile(p)) return fs.readFileSync(p, "utf8");
    } catch {}
  }
  private json(p: string) {
    try {
      return JSON.parse(this.read(p) ?? "{}") ?? {};
    } catch {
      return {};
    }
  }
  file(p: string): Source | undefined {
    const id = key(p),
      live = this.open.get(id);
    if (live) return live;
    const virtual = this.virtual.has(p);
    if (!virtual && !this.trusted && !p.startsWith(stdlib + path.sep)) return;
    try {
      const stat = virtual
        ? undefined
        : fs.statSync(p, { throwIfNoEntry: false });
      if (!virtual && !stat?.isFile()) return;
      const stamp = virtual ? p : stat!.mtimeMs + ":" + stat!.size;
      const old = this.cache.get(id);
      if (old?.stamp === stamp) return old.file;
      const text = this.read(p);
      if (text === undefined) return;
      const file = new Source(
        TextDocument.create(
          virtual ? p : URI.file(p).toString(),
          "blowfish",
          0,
          text,
        ),
        p,
      );
      if (this.cache.size >= 256)
        this.cache.delete(this.cache.keys().next().value!);
      this.cache.set(id, { stamp, file });
      return file;
    } catch {
      return;
    }
  }
  private project(file: Source): Project {
    const cached = this.projects.get(file.path);
    if (cached) return cached;
    const archive = file.path.match(/^(blowfish:\/[a-f0-9]+)\//)?.[1];
    let dir = archive ?? path.dirname(file.path),
      src = "";
    const join = archive ? path.posix.join : path.join;
    let manifest: Manifest = {};
    if (this.trusted) {
      for (let d = dir; ; d = path.dirname(d)) {
        if (path.basename(d) === "src" && !src) src = d;
        if (archive || isFile(join(d, "bundle.json"))) {
          dir = d;
          manifest = this.json(join(dir, "bundle.json"));
          src = join(dir, "src");
          break;
        }
        if (path.dirname(d) === d) break;
      }
    }
    const test =
      typeof manifest.test?.dir === "string" ? manifest.test.dir : "tests";
    const entry = manifest.root ?? manifest.main;
    const result = {
      root: dir,
      manifest,
      src: src || dir,
      entry: join(dir, typeof entry === "string" ? entry : "src/lib.bf"),
      test: file.path.startsWith(join(dir, test) + path.sep),
    };
    this.projects.set(file.path, result);
    return result;
  }
  // Never run a package build or extract files to disk. A virtual URI contains
  // only the content digest and the source path, so definitions stay read-only.
  private archive(p: string, expected?: string) {
    const stat = fs.statSync(p);
    if (!stat.isFile() || stat.size > 128 * 1024 ** 2) return;
    const id = [p, stat.mtimeMs, stat.size, expected].join(":");
    if (this.archives.has(id)) return this.archives.get(id);
    const data = fs.readFileSync(p),
      hash = createHash("sha256").update(data).digest("hex");
    if (expected && expected.toLowerCase() !== hash) return;
    const root = "blowfish:/" + hash;
    let left = 128 * 1024 ** 2;
    const files = unzipSync(data, {
      filter: (f) => {
        if (f.name !== "bundle.json" && !f.name.endsWith(".bf")) return false;
        if (
          f.name
            .split("/")
            .some((s) => !s || s === ".." || s === "." || /[\\:]/.test(s))
        )
          return false;
        if ((left -= f.originalSize) < 0) throw Error("Oversized bundle");
        return true;
      },
    });
    for (const [name, bytes] of Object.entries(files))
      this.virtual.set(root + "/" + name, Buffer.from(bytes).toString());
    this.archives.set(id, root);
    return root;
  }
  private dependency(project: Project, name: string, dep: Dependency) {
    const { root, manifest } = project;
    const override = Object.hasOwn(this.packages, name)
      ? this.packages[name]
      : undefined;
    const source = dep.source ?? {};
    let location = override ?? source.path ?? source.zip,
      hash = override ? undefined : source.sha256;
    let base = root;
    if (!location && source.registry) {
      const lock = this.json(path.join(root, "bundle.lock"));
      const id =
        (lock.root?.dependencies ?? {})[dep.alias ?? alias(name)] ??
        lock.dev_imports?.[dep.alias ?? alias(name)];
      const pin = lock.bundles?.[id] ?? lock.dev_bundles?.[id];
      location = pin?.url;
      hash = pin?.sha256;
      const registry =
        manifest.registries?.[source.registry] ??
        this.json(path.join(homedir(), ".blowfish", "config.json"))
          .registries?.[source.registry];
      if (typeof registry === "string" && !/^https?:/i.test(registry)) {
        base = registry.startsWith("file://")
          ? URI.parse(registry).fsPath
          : path.resolve(root, registry);
        // Prefer the compiler's exact lock entry. For an unlocked local index
        // a bare semver requirement has Cargo's implicit caret semantics.
        if (
          !pin &&
          typeof source.version === "string" &&
          /^[a-z][\w-]*\/[a-z][\w-]*$/.test(name)
        ) {
          const index = this.json(path.join(base, name + ".json"));
          if (index.name !== name || !index.versions) return;
          const range = source.version
            .replace(/^(?=\d)/, "^")
            .replaceAll(",", " ");
          const versions = Object.keys(index.versions).filter(
            (v) => !index.versions[v].yanked,
          );
          const chosen = maxSatisfying(versions, range);
          if (!chosen) return;
          location = index.versions[chosen].url;
          hash = index.versions[chosen].sha256;
        }
      } else if (
        !location?.startsWith("file://") &&
        !path.isAbsolute(location ?? "")
      )
        return;
    }
    if (typeof location !== "string" || !location || /^https?:/i.test(location))
      return;
    if (
      root.startsWith("blowfish:") &&
      (!override || !path.isAbsolute(override))
    )
      return;
    const p = location.startsWith("file://")
      ? URI.parse(location).fsPath
      : path.resolve(base, location);
    const dir = fs.statSync(p, { throwIfNoEntry: false })?.isDirectory()
      ? p
      : this.archive(p, hash);
    if (!dir) return;
    const join = dir.startsWith("blowfish:") ? path.posix.join : path.join;
    const m = this.json(join(dir, "bundle.json"));
    if (m.name && m.name !== name) return;
    return join(dir, m.root ?? m.main ?? "src/lib.bf");
  }
  private module(file: Source, name: string, target: string): Binding {
    return {
      name,
      file,
      at: -1,
      module: target,
      signature: "module " + name,
      kind: Kind.Module,
      docs: "",
    };
  }
  private children(file: Source, dir: string) {
    const names = new Set<string>();
    const virtual = dir.startsWith("blowfish:");
    const join = virtual ? path.posix.join : path.join;
    if (!virtual) {
      try {
        for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
          if (entry.isDirectory() || entry.name.endsWith(".bf"))
            names.add(entry.name);
        }
      } catch {}
    }
    const prefix = dir + (virtual ? "/" : path.sep);
    for (const p of virtual
      ? this.virtual.keys()
      : Array.from(this.open.values(), (f) => f.path)) {
      if (p.startsWith(prefix))
        names.add(p.slice(prefix.length).split(virtual ? "/" : path.sep)[0]);
    }
    const result: Binding[] = [];
    for (const item of names) {
      const name = item.replace(/\.bf$/, "");
      if (
        identifier.test(name) &&
        (!names.has(name + ".bf") || item.endsWith(".bf"))
      )
        result.push(this.module(file, name, join(dir, item)));
    }
    return result;
  }
  roots(file: Source) {
    const cached = this.namespaces.get(file);
    if (cached) return cached;
    const roots = new Map<string, Binding>();
    roots.set("std", this.module(file, "std", stdlib));
    if (
      this.trusted &&
      (path.isAbsolute(file.path) || file.path.startsWith("blowfish:"))
    ) {
      const project = this.project(file),
        m = project.manifest;
      for (const b of this.children(file, project.src))
        if (b.name !== "std") roots.set(b.name, b);
      if (
        isFile(project.entry) ||
        this.virtual.has(project.entry) ||
        this.open.has(key(project.entry))
      ) {
        const own =
          project.test && typeof m.name === "string"
            ? alias(m.name)
            : path.basename(project.entry, ".bf");
        if (own !== "std")
          roots.set(own, this.module(file, own, project.entry));
      }
      const deps = {
        ...m.dependencies,
        ...(project.test ? m.test?.dev_dependencies : {}),
      };
      for (const [name, dep] of Object.entries(deps)) {
        try {
          const target = this.dependency(project, name, dep);
          const n = dep.alias ?? alias(name);
          if (n === "std" || !identifier.test(n)) continue;
          const b = this.module(file, n, target ?? "");
          if (!target)
            b.docs =
              "Source unavailable for " +
              name +
              ". Set blowfish.packages to a local copy.";
          roots.set(n, b);
        } catch {
          /* An unavailable dependency must not hide other imports. */
        }
      }
    }
    this.namespaces.set(file, roots);
    return roots;
  }
  members(b: Binding): Binding[] {
    if (!b.module) return [];
    if (!b.module.endsWith(".bf"))
      return this.children(b.file, b.module).filter(
        (m) => b.module !== stdlib || m.name !== "prelude",
      );
    const file = this.file(b.module);
    if (!file) return [];
    if (this.exports.has(file)) return this.exports.get(file)!;
    if (this.resolving.has(file) || this.resolving.size > 48) return [];
    this.resolving.add(file);
    const result = file.globals.filter((g) => g.pub);
    for (const imp of file.imports)
      if (imp.pub) {
        const target = this.resolve(file, imp.path);
        if (target)
          result.push({
            ...target,
            name: imp.alias,
            docs: imp.docs || target.docs,
          });
      }
    this.resolving.delete(file);
    this.exports.set(file, result);
    return result;
  }
  resolve(file: Source, parts: string[]) {
    let b = this.roots(file).get(parts[0]);
    for (const name of parts.slice(1))
      b = b && this.members(b).find((item) => item.name === name);
    return b;
  }
  imported(file: Source) {
    return file.imports.flatMap((imp) => {
      const b = this.resolve(file, imp.path);
      return b ? [{ ...b, name: imp.alias, docs: imp.docs || b.docs }] : [];
    });
  }
  get builtins() {
    return ["prelude", "collections", "mem", "ffi"].flatMap(
      (name) => this.file(path.join(stdlib, name + ".bf"))?.globals ?? [],
    );
  }
  get prelude() {
    return this.file(path.join(stdlib, "prelude.bf"))!;
  }
}
