/**
 * @module workspace
 *
 * Manages open buffers, disk and archive reads, Blowfish bundle discovery, and
 * cross-module symbol resolution for the VS Code language server.
 *
 * {@link Workspace} sits between the lexical indexer ({@link Source}) and both
 * {@link Features} and {@link Analyzer}:
 * - In untrusted workspaces (`trusted = false`), all filesystem access outside
 *   the bundled standard library ({@link stdlib}) is blocked.
 * - `.bfz` package archives are unpacked entirely in memory under read-only
 *   content-addressed `blowfish:/<sha256>/...` virtual URIs without executing
 *   build scripts or writing files to disk.
 * - Bundle manifests (`bundle.json`), lockfiles (`bundle.lock`), local sparse
 *   registries, and `blowfish.packages` overrides are resolved to map `use`
 *   paths to {@link Binding} descriptors.
 */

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

/** Absolute filesystem path to the bundled Blowfish standard library directory. */
export const stdlib = path.resolve(__dirname, "../stdlib");

/**
 * Normalizes a filesystem path or URI for map lookups.
 *
 * Lowercases paths on Windows to align with case-insensitive filesystem semantics;
 * leaves paths untouched on POSIX platforms.
 */
const key = (p: string) => (process.platform === "win32" ? p.toLowerCase() : p);

/**
 * Derives the default Blowfish module alias from a `scope/package` bundle name
 * by taking the trailing segment and replacing hyphens with underscores.
 */
const alias = (name: string) => name.split("/").at(-1)!.replaceAll("-", "_");

/**
 * Shape of a single dependency entry in `bundle.json` under `dependencies` or
 * `test.dev_dependencies`.
 */
type Dependency = {
  /** Optional local module alias overriding the name derived from the bundle ID. */
  alias?: string;
  /** Source descriptor locating the dependency on disk, in a `.bfz` archive, or in a registry. */
  source?: {
    /** Relative or absolute path to an unpacked bundle directory. */
    path?: string;
    /** Relative or absolute path (or `file://` URI) to a `.bfz` archive. */
    zip?: string;
    /** Expected SHA-256 hex digest used to verify a `.bfz` archive. */
    sha256?: string;
    /** Named registry key looked up in `manifest.registries` or `~/.blowfish/config.json`. */
    registry?: string;
    /** SemVer requirement used when falling back to an unlocked local sparse registry index. */
    version?: string;
  };
};

/**
 * Subset of `bundle.json` fields consulted by {@link Workspace} during project
 * layout discovery and dependency resolution.
 */
interface Manifest {
  /** Bundle identifier (typically `scope/package`). */
  name?: string;
  /** Entry `.bf` file path for executable/app bundles. */
  main?: string;
  /** Optional root `.bf` file path for library bundles (takes precedence over `main`). */
  root?: string;
  /** Runtime dependencies keyed by bundle name. */
  dependencies?: Record<string, Dependency>;
  /** Test runner configuration and test-only dependencies. */
  test?: { dir?: string; dev_dependencies?: Record<string, Dependency> };
  /** Named registry base URLs or local index directories. */
  registries?: Record<string, string>;
}

/**
 * Resolved bundle layout metadata cached per source file.
 */
interface Project {
  /** Enclosing bundle root directory (or `blowfish:/<sha256>` virtual root). */
  root: string;
  /** Directory containing top-level source modules (usually `<root>/src`). */
  src: string;
  /** Entry `.bf` file path for the bundle (defaults to `<root>/src/lib.bf`). */
  entry: string;
  /** Parsed `bundle.json` manifest, or `{}` if absent or unreadable. */
  manifest: Manifest;
  /** Whether the queried source file resides inside the bundle's configured test directory. */
  test: boolean;
}

/**
 * Checks synchronously whether `p` exists and refers to a regular file,
 * returning `false` on missing entries or filesystem errors.
 *
 * @param p - Filesystem path to inspect.
 * @returns `true` if `p` is an accessible regular file.
 */
function isFile(p: string) {
  try {
    return fs.statSync(p, { throwIfNoEntry: false })?.isFile() ?? false;
  } catch {
    return false;
  }
}

/**
 * Central document store, archive loader, and module resolver for a Blowfish
 * LSP session.
 *
 * Maintains two tiers of state:
 * - **Persistent state** (`open`, `cache`, `virtual`, `archives`): open editor
 *   buffers, timestamp-validated disk sources, and immutable content-addressed
 *   archive contents.
 * - **Derived state** (`projects`, `exports`, `resolving`, `namespaces`):
 *   bundle layouts, exported bindings, and namespace tables cleared on every
 *   {@link invalidate} call.
 *
 * All disk reads outside {@link stdlib} are gated by {@link trusted}.
 */
export class Workspace {
  /** Currently open editor documents indexed by {@link key}. */
  open = new Map<string, Source>();
  /** Bounded disk/virtual {@link Source} cache keyed by {@link key}, validated by mtime and size. */
  private cache = new Map<string, { stamp: string; file: Source }>();
  /** In-memory contents of `.bfz` archive entries keyed by `blowfish:/<sha256>/<path>` URI. */
  virtual = new Map<string, string>();
  /** Memoized archive extractions keyed by `<path>:<mtimeMs>:<size>:<expectedDigest>`. */
  private archives = new Map<string, string>();
  /** Cached enclosing {@link Project} metadata keyed by raw source file path. */
  private projects = new Map<string, Project>();
  /** Cached public export lists (`pub` items and `pub use` re-exports) per module {@link Source}. */
  private exports = new Map<Source, Binding[]>();
  /** Active recursion-guard set preventing cycles and runaway depth in {@link members}. */
  private resolving = new Set<Source>();
  /** Cached top-level namespace binding maps returned by {@link roots}. */
  private namespaces = new Map<Source, Map<string, Binding>>();

  /**
   * Creates a new workspace instance.
   *
   * @param trusted - Whether reading files outside {@link stdlib} is permitted.
   *   Servers typically initialize this to `false` until the client confirms workspace trust.
   * @param packages - Local path/archive overrides mapping bundle names to filesystem paths
   *   (sourced from the `blowfish.packages` setting).
   */
  constructor(
    public trusted = true,
    public packages: Record<string, string> = {},
  ) {}

  /**
   * Registers or updates an open LSP document and clears derived resolution caches.
   *
   * @param doc - Latest synchronized text document from the LSP client.
   */
  change(doc: TextDocument) {
    const uri = URI.parse(doc.uri);
    const file = new Source(doc, uri.scheme === "file" ? uri.fsPath : doc.uri);
    this.open.set(key(file.path), file);
    this.invalidate();
  }

  /**
   * Removes a closed document from {@link open} and clears derived resolution caches.
   *
   * @param uri - Document URI reported by the LSP `didClose` notification.
   */
  close(uri: string) {
    const u = URI.parse(uri);
    this.open.delete(key(u.scheme === "file" ? u.fsPath : uri));
    this.invalidate();
  }

  /**
   * Clears all derived project, namespace, and export caches without evicting
   * open buffers, timestamp-checked file sources, or extracted archive contents.
   */
  invalidate() {
    this.projects.clear();
    this.exports.clear();
    this.resolving.clear();
    this.namespaces.clear();
  }

  /**
   * Prepares a fresh resolution snapshot for an interactive request on `doc`.
   *
   * Dependencies outside the workspace may change without a VS Code watch event.
   *
   * @param doc - Active open document for which the request is being evaluated.
   * @returns The corresponding {@link Source} entry from {@link open}.
   */
  begin(doc: TextDocument) {
    this.invalidate();
    const u = URI.parse(doc.uri);
    return this.open.get(key(u.scheme === "file" ? u.fsPath : doc.uri))!;
  }

  /**
   * Reads raw UTF-8 text from {@link virtual} or disk while enforcing workspace trust.
   *
   * Returns `undefined` for missing `blowfish:` virtual URIs, untrusted paths
   * outside {@link stdlib}, non-files, or I/O errors.
   *
   * @param p - Filesystem path or `blowfish:` virtual URI.
   * @returns File contents as UTF-8 text, or `undefined` if unavailable or disallowed.
   */
  private read(p: string): string | undefined {
    if (this.virtual.has(p)) return this.virtual.get(p);
    if (p.startsWith("blowfish:")) return;
    if (!this.trusted && !p.startsWith(stdlib + path.sep)) return;
    try {
      if (isFile(p)) return fs.readFileSync(p, "utf8");
    } catch {}
  }

  /**
   * Reads and parses a JSON file via {@link read}, returning `{}` on missing
   * files, invalid JSON, or nullish payloads.
   *
   * @param p - Filesystem path or `blowfish:` virtual URI to parse.
   * @returns Parsed JSON object, or an empty object on failure.
   */
  private json(p: string) {
    try {
      return JSON.parse(this.read(p) ?? "{}") ?? {};
    } catch {
      return {};
    }
  }

  /**
   * Loads an indexed {@link Source} for a filesystem path or virtual archive URI.
   *
   * Live open buffers in {@link open} always take precedence over cached or
   * on-disk files. Non-virtual paths are rejected when untrusted unless they
   * lie inside {@link stdlib}. Cached entries are invalidated when `mtimeMs` or
   * `size` changes, and the cache is capped at 256 entries with FIFO eviction.
   *
   * @param p - Filesystem path or `blowfish:` virtual URI.
   * @returns Indexed {@link Source}, or `undefined` if inaccessible, disallowed, or not a file.
   */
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
      // Bound memory usage by evicting the oldest inserted entry (Map preserves insertion order).
      if (this.cache.size >= 256)
        this.cache.delete(this.cache.keys().next().value!);
      this.cache.set(id, { stamp, file });
      return file;
    } catch {
      return;
    }
  }

  /**
   * Discovers and caches the enclosing Blowfish {@link Project} for `file`.
   *
   * For trusted files, walks upward until locating a `bundle.json` manifest (or
   * stops immediately at a `blowfish:/<sha256>` virtual archive root) and
   * records the nearest `src` directory encountered along the way. Untrusted
   * files fall back to their containing directory with an empty manifest.
   *
   * @param file - Source document whose enclosing bundle should be resolved.
   * @returns Cached or newly computed {@link Project} descriptor.
   */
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

  /**
   * Safely unpacks a `.bfz` archive into {@link virtual} under a content-addressed
   * `blowfish:/<sha256>` root URI.
   *
   * Never runs a package build or extracts files to disk. A virtual URI contains
   * only the content digest and the source path, so definitions stay read-only.
   * Enforces a 128 MiB limit on both the archive file size and total extracted
   * byte count, checks an optional expected SHA-256 digest, and retains only
   * `bundle.json` and `.bf` entries free of path-traversal segments.
   *
   * @param p - Filesystem path to the `.bfz` archive.
   * @param expected - Optional expected SHA-256 hex digest (case-insensitive).
   * @returns Virtual root URI (`blowfish:/<sha256>`), or `undefined` if rejected.
   * @throws Error if cumulative uncompressed entry sizes exceed 128 MiB.
   */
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
        // Reject traversal, empty segments, backslashes, and drive/scheme colons.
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

  /**
   * Resolves a declared bundle dependency to its entry `.bf` file path or virtual URI.
   *
   * Resolution precedence:
   * 1. Explicit local override from `this.packages` (disables digest verification).
   * 2. Direct `source.path` or `source.zip` from `bundle.json`.
   * 3. Registry dependency: checks `bundle.lock` pins first (`root.dependencies` /
   *    `dev_imports`), then falls back to a local sparse registry index configured
   *    in `manifest.registries` or `~/.blowfish/config.json` using Cargo-style
   *    implicit caret SemVer matching across non-yanked versions.
   *
   * Remote `http(s):` locations are never fetched, and dependencies declared
   * inside virtual archives cannot reference relative filesystem paths unless
   * overridden with an absolute path in `blowfish.packages`.
   *
   * @param project - Depending bundle's resolved {@link Project}.
   * @param name - Dependency bundle name (key from `dependencies` / `dev_dependencies`).
   * @param dep - Dependency specification from `bundle.json`.
   * @returns Entry `.bf` path or `blowfish:` virtual URI, or `undefined` if unavailable.
   */
  private dependency(project: Project, name: string, dep: Dependency) {
    const { root, manifest } = project;
    // Guard with Object.hasOwn so names like "constructor" cannot hit prototype properties.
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
    // Prevent untrusted/virtual archives from escaping to relative paths on the host disk.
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
    // Reject mismatched bundles when the target declares a different package name.
    if (m.name && m.name !== name) return;
    return join(dir, m.root ?? m.main ?? "src/lib.bf");
  }

  /**
   * Constructs a synthetic module {@link Binding} pointing at a directory or `.bf` file.
   *
   * @param file - Source document in whose scope the module binding appears.
   * @param name - Local identifier exposed for the module.
   * @param target - Resolved directory path, `.bf` file path, virtual URI, or `""` if unresolved.
   * @returns A `Kind.Module` binding descriptor with `at = -1`.
   */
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

  /**
   * Enumerates immediate child `.bf` modules and subdirectories under `dir`.
   *
   * For disk directories, merges filesystem entries with paths of currently open
   * buffers in {@link open}; for virtual archive directories, scans keys in
   * {@link virtual}. Only valid Blowfish identifiers are returned, and when both
   * `<name>.bf` and a directory `<name>/` exist, the `.bf` file takes precedence.
   *
   * @param file - Source file requesting the listing (used as the owner on returned bindings).
   * @param dir - Directory path or `blowfish:` virtual prefix to list.
   * @returns Child module bindings.
   */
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

  /**
   * Computes and caches the top-level module namespace visible from `file`.
   *
   * Always includes `std` mapped to {@link stdlib}. When trusted and `file` has
   * an absolute or `blowfish:` path, also adds:
   * - Direct children of the enclosing bundle's `src` directory.
   * - The bundle's own entry module (named after the bundle alias in test files,
   *   or the entry filename stem otherwise).
   * - Declared `dependencies` (plus `test.dev_dependencies` inside test files),
   *   creating placeholder bindings with explanatory docs when a dependency's
   *   source is unavailable so other imports remain unaffected.
   *
   * `std` is reserved and cannot be shadowed by project modules or dependencies.
   *
   * @param file - Source document whose import roots should be resolved.
   * @returns Map from root module name to its {@link Binding}.
   */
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

  /**
   * Lists the exported members exposed by a module binding.
   *
   * For directory modules, returns immediate children via {@link children},
   * hiding `std::prelude` (which is implicitly in scope). For `.bf` file
   * modules, returns cached `pub` declarations and resolved `pub use`
   * re-exports, guarded against cyclic re-exports and nesting deeper than 48
   * active files.
   *
   * @param b - Module binding to inspect.
   * @returns Exported child modules or symbol bindings, or `[]` if unavailable or cyclic.
   */
  members(b: Binding): Binding[] {
    if (!b.module) return [];
    if (!b.module.endsWith(".bf"))
      return this.children(b.file, b.module).filter(
        (m) => b.module !== stdlib || m.name !== "prelude",
      );
    const file = this.file(b.module);
    if (!file) return [];
    if (this.exports.has(file)) return this.exports.get(file)!;
    // Guard against cyclic `pub use` chains and pathological re-export depth without caching partial results.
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

  /**
   * Resolves a qualified path relative to `file`'s root namespaces.
   *
   * @param file - Source document providing import root scope.
   * @param parts - Path segments (e.g. `["std", "io", "read_text"]`).
   * @returns The resolved target {@link Binding}, or `undefined` if any segment fails to resolve.
   */
  resolve(file: Source, parts: string[]) {
    let b = this.roots(file).get(parts[0]);
    for (const name of parts.slice(1))
      b = b && this.members(b).find((item) => item.name === name);
    return b;
  }

  /**
   * Resolves all `use` statements declared in `file` to their target bindings,
   * substituting each import's local alias and letting import doc comments
   * override the target's documentation.
   *
   * Unresolvable imports are omitted from the returned array.
   *
   * @param file - Indexed source document whose imports should be resolved.
   * @returns Resolved imported bindings as visible in `file`.
   */
  imported(file: Source) {
    return file.imports.flatMap((imp) => {
      const b = this.resolve(file, imp.path);
      return b ? [{ ...b, name: imp.alias, docs: imp.docs || b.docs }] : [];
    });
  }

  /**
   * Collects top-level global bindings from the implicitly available stdlib
   * modules (`prelude`, `vec`, `map`, `buffer`, `collections`, `mem`, and `ffi`).
   */
  get builtins() {
    return ["prelude", "vec", "map", "buffer", "collections", "mem", "ffi"].flatMap(
      (name) => this.file(path.join(stdlib, name + ".bf"))?.globals ?? [],
    );
  }

  /**
   * Indexed {@link Source} for the bundled `stdlib/prelude.bf` module.
   */
  get prelude() {
    return this.file(path.join(stdlib, "prelude.bf"))!;
  }
}
