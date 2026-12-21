# `bf-bundle` — Source Bundles, Dependency Resolution, Staging, Cache & Capability Auditor

## Executive Brief

`bf-bundle` ([crates/bf-bundle/src/](../../../crates/bf-bundle/src/)) implements Blowfish's source-only package manager, deterministic `.bfz` archive packer, SemVer dependency resolver, isolated module stager, content-addressed artifact cache, Cargo lockfile pinner, and static capability auditor.

- **Inputs:** A local bundle directory (`bundle.json` + optional `bundle.lock`), a `.bfz`/`.zip` source archive, sparse registry JSON indexes (HTTPS or local `file://`), and user configuration (`~/.blowfish/config.json`).
- **Outputs:**
  - `Graph` ([resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L2-L7)): resolved package DAG, deterministic `bundle.lock` JSON, and static capability `report` JSON.
  - `Stage` ([stage.rs](../../../crates/bf-bundle/src/stage.rs#L6-L10)): an ephemeral, isolated staging directory (`TempDir`) with import-rewritten `.bf` sources and per-package FFI sandboxes ready for `bf-cli` and isolated test workers.
  - `.bfz` archives ([lib.rs](../../../crates/bf-bundle/src/lib.rs#L329-L366)) and cache entries under `BF_CACHE_DIR` ([cache.rs](../../../crates/bf-bundle/src/cache.rs#L5-L68)).
- **Upstream / Downstream Boundaries:** Consumed directly by `bf-cli` (`bundles.rs`, `native.rs`, `bridge.rs`). Calls into `bf-diagnostics`, `bf-syntax` (lexer + parser), and `bf-types::audit_receivers` for static capability auditing.

> [!IMPORTANT]
> **Source-Only Security Invariant:** Dependency resolution (`Graph::resolve`) and capability auditing (`audit::scan` / `audit::report`) **never** execute bundle code, build scripts, or Cargo. Cargo is invoked exclusively by `Graph::pin_cargo` (`bf lock`), and even then only against an isolated, data-only dummy crate with an empty `src/lib.rs` ([cargo_lock.rs](../../../crates/bf-bundle/src/cargo_lock.rs#L1-L21)).

---

## High-Level Architecture

```mermaid
flowchart TD
    IN["Input: dir / bundle.json / archive.bfz"] --> RESOLVE["Graph::resolve (resolve.rs)"]
    CFG["~/.blowfish/config.json + root registries"] --> RESOLVE
    LOCK_IN["Existing bundle.lock (optional)"] --> RESOLVE
    RESOLVE -->|"fetch HTTPS / file://"| ARCH["Package::local / Package::archive (lib.rs)"]
    ARCH -->|"Fixed-point diamond loop"| RESOLVE
    RESOLVE --> AUDIT["audit::report (audit.rs)"]
    AUDIT <-->|"Cache kind: effects"| CACHE["cache::Key / Entry (cache.rs)"]
    RESOLVE -->|"restore pinned Cargo.lock"| CLOCK["cargo_lock::restore (cargo_lock.rs)"]
    RESOLVE --> GRAPH["Graph { root, packages, report, lock }"]
    GRAPH -->|"bf lock"| PIN["Graph::pin_cargo (cargo_lock.rs)"]
    GRAPH -->|"bf run / build / test"| STAGE["Graph::stage (stage.rs)"]
    GRAPH -->|"bf audit --check"| DIFF["audit::diff (audit.rs)"]
    IN -->|"bf pack"| PACK["pack (lib.rs): scan -> strip test/dev -> deterministic .bfz"]
```

---

## 1. Manifest Schema, Package Validation & `.bfz` Packing (`lib.rs`)

### Core Data Structures

`Manifest`, `Dep`, `Source`, and `Package` — [lib.rs](../../../crates/bf-bundle/src/lib.rs#L23-L198):

```python
@dataclass
class Ffi:
    rust_bridge: str | None = None              # safe relative path ending in ".rs"
    rust_crates: dict[str, str | dict] = field(default_factory=dict)  # version req or {version, features, default_features}
    c_libs: list[str] = field(default_factory=list)                   # safe relative archive paths or system lib names

@dataclass
class TestConfig:
    dir: str | None = None                      # defaults to "tests"
    dev_dependencies: dict[str, Dep] = field(default_factory=dict)

class Source(Enum):
    Path(path: str)
    Zip(zip: str, sha256: str | None)
    Registry(registry: str, version: VersionReq)

@dataclass
class Dep:
    source: Source
    alias: str | None = None                    # defaults to pkg basename with '-' -> '_'

@dataclass
class Manifest:
    schema_version: int                         # MUST be 1
    name: str                                   # "<owner>/<pkg>"
    version: Version                            # SemVer
    kind: Literal["app", "lib"]
    main: str | None                            # required iff kind == "app"
    root: str | None                            # optional iff kind == "lib" (defaults to "src/lib.bf")
    dependencies: dict[str, Dep]
    registries: dict[str, str]                  # registry_name -> base URL or relative path
    test: TestConfig
    ffi: Ffi

@dataclass
class Package:
    manifest: Manifest
    files: dict[str, bytes]                     # BTreeMap of allowlisted relative paths -> raw bytes
    deps: dict[str, str]                        # import alias -> resolved "owner/pkg@version"
    dir: Path | None                            # canonical local dir (None for .bfz archives)
    pin: JsonValue                              # lockfile pin metadata (source, path/url, sha256)
```

### Validation & Path Hygiene Invariants

All structs use `#[serde(deny_unknown_fields)]`. `Manifest::parse` ([lib.rs](../../../crates/bf-bundle/src/lib.rs#L108-L189)) enforces:

1. **Package naming (`name_ok`, [lib.rs](../../../crates/bf-bundle/src/lib.rs#L75-L83)):** Exactly two `/`-separated segments (`owner/pkg`); each segment is 2–64 bytes, starts with `[a-z]`, contains only `[a-z0-9-]`, and is not a Windows reserved device name (`reserved`, [lib.rs](../../../crates/bf-bundle/src/lib.rs#L68-L74): `con`, `nul`, `aux`, `prn`, `com1`–`com9`, `lpt1`–`lpt9`, matched case-insensitively before the first `.`).
2. **Kind / Entrypoint exclusivity:** `("app", Some(main), None)` or `("lib", None, root?)`. Entry must be a `safe` path ending in `.bf`.
3. **Path safety (`safe`, [lib.rs](../../../crates/bf-bundle/src/lib.rs#L84-L92)):** Rejects empty segments, `..`, trailing `.` or space, Windows reserved names, and any `\`, `:`, or `\0` byte.
4. **Dependency & alias uniqueness:** No package name may appear in both `dependencies` and `test.dev_dependencies`. Derived aliases (`alias`, [lib.rs](../../../crates/bf-bundle/src/lib.rs#L93-L97)) must match `[a-z_][a-zA-Z0-9_]*`, must not equal `"std"`, and must be unique across normal and dev dependencies combined.
5. **FFI option validation:** `rust_bridge` must be a safe `.rs` path; `c_libs` entries must pass `safe()`; `rust_crates` entries must have valid SemVer `VersionReq` strings, crate names matching `[A-Za-z0-9_-]+`, and object options restricted to `{"version", "features", "default_features"}`.

### Package File Allowlist & Archive Hardening

`Package::allowed` ([lib.rs](../../../crates/bf-bundle/src/lib.rs#L199-L216)) and `Package::new` ([lib.rs](../../../crates/bf-bundle/src/lib.rs#L217-L246)) enforce strict content rules for both local directories and `.bfz` archives:

- **Allowed paths:** `bundle.json`, `bundle.lock` (apps only), the entry `.bf` file, `src/**/*.bf` (excluding `*_test.bf` and anything under `<test_dir>/`), `ffi/**/*.{rs,Cargo.toml,Cargo.lock}`, `ffi.rust_bridge`, `ffi.c_libs`, `LICENSE`, `LICENSE.md`, `LICENSE.txt`, `README`, `README.md`, and `build.rs`.
- **Text-only rule:** Every file not listed in `ffi.c_libs` must be valid UTF-8 and contain **no NUL (`\0`) bytes**.
- **Completeness:** The package must contain at least one `.bf` file, its explicit `main`/`root` entry file, and its declared `ffi.rust_bridge` file.
- **Local walk (`Package::local`, [lib.rs](../../../crates/bf-bundle/src/lib.rs#L247-L290)):** Canonicalizes `dir`, skips any directory named `target`, and only recurses into `src`, `ffi`, subdirectories of those, or directories that prefix an entry in `c_libs`/`rust_bridge`/`main`/`root`. Rejects non-regular files (e.g., symlinks) matching the allowlist.
- **Archive safety (`Package::archive`, [lib.rs](../../../crates/bf-bundle/src/lib.rs#L291-L328)):**
  - Computes SHA-256 of the raw archive bytes first and verifies against `hash` (if supplied) before decompressing.
  - Enforces a hard cap of **16,384 entries** and **128 MiB total uncompressed size** (`f.take(left + 1)` prevents zip-bomb memory exhaustion).
  - Rejects symlinks (`f.is_symlink()`), unsafe paths, and case-insensitive path collisions (`names.insert(name.to_lowercase())` prevents macOS/Windows case-folding attacks).

### Deterministic Packing (`pack`)

`pack` — [lib.rs](../../../crates/bf-bundle/src/lib.rs#L329-L366):

```python
def pack(dir: Path, out: Path) -> str:
    pkg = Package.local(dir, pin=None)
    audit.scan(pkg)  # fails early on syntax errors or missing/illegal main()
    writer = ZipWriter()
    for rel_path, content in pkg.files.items():  # BTreeMap -> deterministic sorted order
        if rel_path == "bundle.json":
            data = json.loads(content)
            data.pop("test", None)  # strip local dev_dependencies & test.dir
            content = json.dumps_pretty(data)
        elif rel_path == "bundle.lock":
            data = json.loads(content)
            data.pop("dev_imports", None)
            data["dev_bundles"] = {}  # strip local dev pins and dev Cargo.locks
            content = json.dumps_pretty(data)
        writer.write_entry(rel_path, content, last_modified_time=ZipDateTime.DEFAULT)
    archive_bytes = writer.finish()
    write_file(out, archive_bytes)
    return sha256_hex(archive_bytes)
```

---

## 2. Dependency Resolution & Lockfile Generation (`resolve.rs`)

### Transport & Registry Configuration

- **Network transport (`fetch`, [resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L8-L32)):**
  - `https://` URLs use `ureq` with `https_only(true)`, 60-second global timeout, and 128 MiB response body limit. Uses `TlsProvider::Rustls` on `musl` and macOS targets, `TlsProvider::NativeTls` elsewhere.
  - Plain filesystem paths and `file://` URLs read from disk. Any other scheme (including `http://`) is rejected (`"expected HTTPS"`).
- **Registry map layering ([resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L216-L234)):** Loads `registries` from `~/.blowfish/config.json` (`USERPROFILE` or `HOME`), then overlays the root manifest's `registries` (resolving relative paths against the root bundle's directory).

### SemVer Family & Fixed-Point Diamond Resolution

Two versions of the same package from the same registry share a **compatibility family** (`family`, [resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L40-L48)):

```python
Family = tuple[str, str, int, int]  # (registry, name, major, minor if major == 0 else 0)
```

In a diamond dependency (`A -> B -> D ^1.0` and `A -> C -> D <1.5`), greedy highest-version selection picks `D@1.9` on one branch and `D@1.4` on the other. Because downgrading `D` to `1.4` may itself change `D`'s transitive dependency edges, `Graph::resolve` runs a **bounded fixed-point loop** over the entire graph:

`Graph::resolve` & `Resolver::visit` — [resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L158-L277):

```python
def resolve_fixed_point(root_pkg: Package, resolver: Resolver) -> str:
    seen_choice_maps: set[frozendict[Family, Version]] = set()
    while True:
        if resolver.choices in seen_choice_maps or len(seen_choice_maps) > 64:
            raise Error("incompatible dependency constraints")
        seen_choice_maps.add(freeze(resolver.choices))

        resolver.packages.clear()
        resolver.constraints.clear()
        root_id = resolver.visit(root_pkg.clone(), is_root=True)

        next_choices: dict[Family, Version] = {}
        for fam, reqs in resolver.constraints.items():
            # reqs is list[(VersionReq, selected_version)]
            lowest_selected = min(v for (_, v) in reqs)
            if not all(req.matches(lowest_selected) for (req, _) in reqs):
                raise Error(f"incompatible requirements for {fam[1]}")
            if any(v != lowest_selected for (_, v) in reqs):
                next_choices[fam] = lowest_selected

        if next_choices == resolver.choices:
            return root_id
        resolver.choices = next_choices
```

```mermaid
flowchart TD
    START["Start: choices = {}"] --> LOOP["Clear packages & constraints; visit(root)"]
    LOOP --> CHECK{"Any family has\nmultiple selected versions?"}
    CHECK -->|"No (choices unchanged)"| DONE["Converged: return root_id + packages"]
    CHECK -->|"Yes"| MIN["Compute lowest_selected per family"]
    MIN --> SAT{"All VersionReqs in family\nmatch lowest_selected?"}
    SAT -->|"No"| ERR["Error: incompatible requirements"]
    SAT -->|"Yes"| CYCLE{"choices seen before\nor > 64 iterations?"}
    CYCLE -->|"Yes"| ERR2["Error: incompatible dependency constraints"]
    CYCLE -->|"No"| LOOP
```

### Source Loading & Invariants (`Resolver::load` & `Resolver::visit`)

- **Path deps ([resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L74-L77)):** Only permitted when the parent package has a local `dir` (`"path dependency inside archive"` otherwise).
- **Zip deps ([resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L78-L94)):** Remote `https://` archives require a SHA-256 hash either in `bundle.json` or carried over from `bundle.lock`. Local zip paths are disallowed inside archives.
- **Sparse registry deps ([resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L95-L155)):**
  - In `--locked` mode, skips fetching `<index>/<owner>/<pkg>.json` completely and picks the highest SemVer matching pin in `bundle.lock` (`bundles`, plus `dev_bundles` when `dev=true`).
  - In unlocked mode, fetches `<index>/<owner>/<pkg>.json`, checks `info["name"] == n`, ignores entries with `"yanked": true`, selects max matching version (overridden by `resolver.choices[family]` if already constrained and matching).
  - Enforces HTTPS archive URLs when the registry index URL is HTTPS; deduplicates downloads in `resolver.archives` by `"{source}:{path}:{hash}"`; checks unpacked `manifest.version == v`.
- **Graph visit invariants (`Resolver::visit`, [resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L158-L190)):**
  - Hard recursion depth limit of **256** (`visiting.len() > 256`).
  - Cycle detection via `visiting` set (`E_DEP_CYCLE: <id>`).
  - Dependencies must have `kind == "lib"` (`"cannot import app <id>"`).
  - Same `owner/pkg@version` reached through two edges must have identical `files` and `dir` (`"conflicting sources for <id>"`).
  - `test.dev_dependencies` are only traversed on the root package when `dev == true`.

### Lockfile Schema & Persistence (`bundle.lock`)

After convergence and `audit::report`, `Graph::resolve` ([resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L278-L368)) partitions packages via a BFS from `root` over normal (non-dev) dependencies into `prod` (`bundles` + `ffi_lock`) vs `dev_bundles` (+ `dev_imports`).

> [!WARNING]
> **Preserving Dev Pins on Production Builds:** When `dev == false` (e.g., `bf run` or `bf build`), `resolve` copies `old["dev_imports"]` and `old["dev_bundles"]` verbatim into the new lockfile so production builds do not strip test dependencies from `bundle.lock`. When `locked == true`, `lock != resolver.old` is a hard error (`"stale or missing bundle.lock"`).

`Graph::save` ([resolve.rs](../../../crates/bf-bundle/src/resolve.rs#L369-L384)) performs a byte-comparison skip-if-unchanged check and writes atomically via `NamedTempFile::new_in(dir)` + `persist`.

---

## 3. Isolated Staging & Import Rewriting (`stage.rs`)

Because multiple packages in a bundle graph can declare local modules with colliding names (e.g., two packages both having `src/util.bf`) and separate FFI crates/bridges, `Graph::stage` ([stage.rs](../../../crates/bf-bundle/src/stage.rs#L12-L178)) materializes an isolated `TempDir` tree consumed by `bf-cli` and shared read-only with test subprocess workers:

```text
<temp>/
├── src/
│   ├── bf_bundle_0.bf               # entry module of package 0 (lexicographically sorted by id)
│   ├── bf_bundle_0/<submod>.bf      # other src/*.bf files of package 0
│   ├── bf_bundle_1.bf               # entry module of package 1
│   └── bf_tests/<path>_test.bf      # only when tests=true (walked from root's test_dir)
└── bindings/
    ├── root                         # plain text containing root's "bf_bundle_<i>" prefix
    └── bf_bundle_<i>/
        ├── bundle.json
        ├── Cargo.toml               # generated via cargo_lock::manifest_for(&ffi.rust_crates)
        ├── Cargo.lock               # from bundle.lock ffi_lock, overridden by package ffi/Cargo.lock
        └── source/<rel_path>        # all .rs files and ffi.c_libs for this package
```

> [!IMPORTANT]
> **Identity-Based Prefixing:** Prefixes (`bf_bundle_0`, `bf_bundle_1`, …) are assigned **one per resolved `owner/pkg@version` identity**, not per dependency edge ([stage.rs](../../../crates/bf-bundle/src/stage.rs#L16-L21)). Two packages depending on the same library therefore resolve to the exact same Blowfish module and FFI bridge crate.

### Reverse-Span Token Rewriting Algorithm

For every staged `.bf` file, `Graph::stage` lexes the source and rewrites `use` declarations **in reverse token order** ([stage.rs](../../../crates/bf-bundle/src/stage.rs#L114-L166)) so replacing byte ranges never invalidates earlier token spans:

`Graph::stage` (use-rewriting loop) — [stage.rs](../../../crates/bf-bundle/src/stage.rs#L114-L166):

```python
for i, tok in reversed(enumerate(tokens)):
    if tok.kind != TokenKind.KwUse:
        continue
    first = tokens.get(i + 1)
    if not is_ident(first) or first.name == "std":
        continue

    name = first.name
    # Guard: production files cannot import test.dev_dependencies
    if not is_test_file and name in dev_dep_aliases and name in pkg.deps:
        raise Error(f"development dependency {name} is only available to tests")

    if name in pkg.deps:
        replacement = prefix_by_id[pkg.deps[name]]             # e.g., "bf_bundle_2"
    elif (is_test_file and name == pkg_basename_underscored) or name == entry_stem:
        replacement = own_prefix                               # self-import from tests or submodules
    else:
        replacement = f"{own_prefix}::{name}"                  # package-local submodule

    next_kind = tokens.get(i + 2).kind if i + 2 < len(tokens) else None
    # Preserve unqualified module alias for `use foo` (not `use foo::bar` or `use foo as x`)
    alias_suffix = f" as {name}" if next_kind not in (ColonColon, KwAs) else ""
    text.replace_range(first.span.start, first.span.end, replacement + alias_suffix)
```

---

## 4. Content-Addressed Artifact Cache (`cache.rs` & `build.rs`)

`bf-bundle::cache` ([cache.rs](../../../crates/bf-bundle/src/cache.rs#L1-L68)) stores immutable, disposable build artifacts used across `bf-bundle` (`"effects"`), `bf-cli/native.rs` (`"objects"`), and `bf-cli/bridge.rs` (`"ffi"`).

- **Cache root (`cache::root`, [cache.rs](../../../crates/bf-bundle/src/cache.rs#L5-L14)):** `BF_CACHE_DIR` env var → `<USERPROFILE|HOME>/.blowfish/cache` → `<temp_dir>/.blowfish/cache`.
- **Compiler self-invalidation (`crates/bf-bundle/build.rs`, [build.rs](../../../crates/bf-bundle/build.rs#L1-L44)):** At Cargo build time, `build.rs` computes `BF_COMPILER_ID` by SHA-256 hashing the workspace `Cargo.toml`/`Cargo.lock`, every crate's `Cargo.toml` and `src/` tree under `crates/`, and `TARGET`, `PROFILE`, `CARGO_PKG_VERSION`, `CARGO_ENCODED_RUSTFLAGS`. `Key::new()` ([cache.rs](../../../crates/bf-bundle/src/cache.rs#L18-L22)) unconditionally seeds every cache key with `BF_COMPILER_ID`, automatically invalidating stale caches even across local compiler edits.
- **Domain-separated hashing (`Key::add`, [cache.rs](../../../crates/bf-bundle/src/cache.rs#L23-L27)):** Every input chunk is framed as `(len as u64).to_le_bytes() || bytes` to prevent boundary-collision ambiguity.
- **Lock-free atomic publishing & tamper check (`Entry`, [cache.rs](../../../crates/bf-bundle/src/cache.rs#L37-L68)):**
  - Stored at `<root>/<kind>/<sha256_hex>`.
  - `publish` appends a 32-byte trailing checksum `SHA256(entry_filename || data)`, writes to a `NamedTempFile` in the same directory, and atomically `persist`s it. Any I/O error (read-only home, full disk) is silently ignored so caching never breaks compilation.
  - `read` strips and verifies the trailing 32-byte checksum, returning `None` on corruption or truncation.

---

## 5. Cargo Lockfile Pinning (`cargo_lock.rs`)

Packages using `extern "rust"` crates declare them under `ffi.rust_crates` in `bundle.json`. To preserve source-only auditing and deterministic builds:

- **`manifest_for` ([cargo_lock.rs](../../../crates/bf-bundle/src/cargo_lock.rs#L63-L82)):** Synthesizes an isolated, standalone `[workspace]` `Cargo.toml` (`name="blowfish-ffi"`, `edition="2024"`) containing only `[dependencies.<name>]` entries (`version`, optional `features`, optional `default-features`).
- **`Graph::pin_cargo` ([cargo_lock.rs](../../../crates/bf-bundle/src/cargo_lock.rs#L44-L61)):** Called only by `bf lock` (unlocked). For every package with non-empty `ffi.rust_crates` and no hand-maintained `ffi/Cargo.lock`, writes `Cargo.toml` + empty `src/lib.rs` into a fresh `TempDir` and runs `cargo generate-lockfile` (`generate`, [cargo_lock.rs](../../../crates/bf-bundle/src/cargo_lock.rs#L5-L21)). Stores the generated `Cargo.lock` text and its `cargo_lock_sha256` inside `lock["ffi_lock"][id]` (or `lock["dev_bundles"][id]["ffi_lock"]`).
- **`cargo_lock::restore` ([cargo_lock.rs](../../../crates/bf-bundle/src/cargo_lock.rs#L22-L43)):** Called during `Graph::resolve`. When `rust_crates` matches the previous lockfile entry and no bundled `ffi/Cargo.lock` exists, verifies `sha(old.cargo_lock) == old.cargo_lock_sha256` and carries the pin forward. Under `--locked`, a checksum mismatch or missing pin is a fatal error (`"missing Cargo lock. Run bf lock"`).

---

## 6. Static Capability Auditor & Diff (`audit.rs`)

`bf-bundle::audit` statically extracts every effect, operation, literal endpoint/path/command/env key, concurrency mailbox capacity, and FFI surface across a package graph **before reachability pruning** (so dead code and uncalled helpers are still reported).

### Two-Pass Token + Receiver-Tag Scanner (`audit::scan`)

`audit::scan` — [audit.rs](../../../crates/bf-bundle/src/audit.rs#L140-L491):

```python
def scan(pkg: Package) -> JsonValue:
    caps = {}
    sites = []
    found_main = False

    for file, raw_bytes in pkg.files.items():
        if not file.endswith(".bf"):
            continue
        tokens = lex(file, raw_bytes)           # syntax/lex errors fail scan immediately
        program = parse(tokens)
        # Hybrid pass: if AST parses cleanly and file uses `.`, ask bf-types to tag
        # OS/concurrency handle receivers by dot-call byte offset ("net"|"fs"|"proc"|"conc")
        receivers = bf_types.audit_receivers(program) if (not parse_errors and has_dot(tokens)) else {}

        # Filter out DocComment, ModuleDoc, Newline, Eof
        toks = filter_trivia(tokens)

        # Pass 1: Collect file-level declarations & mark their token spans to skip
        constants: dict[str, str] = {}          # `const X = "str"`
        modules: dict[str, str] = {}            # alias -> std module name (`use std::{fs as f}`)
        items: dict[str, tuple[str, str]] = {}  # alias -> (std_module, fn_name)
        foreign: dict[str, str] = {}            # fn_name -> ABI ("C" | "rust")
        skip: set[int] = set()
        collect_decls(toks, constants, modules, items, foreign, skip)

        # Pass 2: Walk body tokens, tracking enclosing fn name & brace depth
        for i, tok in enumerate(toks):
            if i in skip:
                continue
            update_fn_and_brace_depth(i, tok)   # enforces: lib cannot define main(); app entry must define main()
            if prev_tok_is_decl_keyword(i):     # skip tokens after fn/let/use/as
                continue

            qualified = (i >= 2 and toks[i - 1] in (Dot, ColonColon, QDot))
            module, name = resolve_symbol(toks, i, qualified, modules, items)
            receiver_tag = receivers.get(tok.span.start)

            # Priority order for classification:
            # 1. Unqualified local `extern "C"|"rust"` call -> ("ffi", "extern_c"|"extern_rust", ...)
            # 2. Type-informed handle method (`receivers[span.start]`) -> ("net"|"fs"|"proc"|"conc", op, key)
            # 3. `classify(module, name)` over std::{io,fs,http,net,proc,time,rand,conc}
            #    with qualified-call fallback for `send_to` (net) and `conc` methods
            classification = match_capability(foreign, receiver_tag, module, name, qualified, toks, i)
            if classification is None:
                continue

            effect, op, key = classification
            add_unique(caps[effect]["ops"], op)

            # Special extractors:
            # - conc/spawn: max_requested_cap = 0 (no parens) | 64 (default) | int lit | "<dynamic>"
            # - http/*: strip path/query/fragment via http_endpoint() -> "host:port" (443/80 default)
            # - fs/rename: records BOTH source (arg) and destination (arg+2) paths
            # - net/*: extracts literal ports from "host:port" or 2nd integer arg
            target = extract_target_and_metadata(caps[effect], effect, op, key, module, name, toks, i, constants)
            sites.append({"effect": effect, "op": op, "target": target, "fn": cur_fn, "loc": f"{file}:{line}"})

    if pkg.manifest.kind == "app" and not found_main:
        raise Error("app entry has no main function")

    attach_manifest_ffi_metadata(caps, pkg)     # rust_bridge + helper .rs hashes, c_libs + hashes, build.rs, possible_build_scripts_or_proc_macros
    sort_all_arrays_recursively(caps)
    sites.sort(key=json_dumps)
    return {
        "kind": pkg.manifest.kind,
        "direct_effects": list(caps.keys()),
        "transitive_effects": list(caps.keys()),
        "capabilities": caps,
        "sites": sites,
        "dependencies": sorted(set(pkg.deps.values())),
    }
```

### Capability Classification Matrix (`classify`, [audit.rs](../../../crates/bf-bundle/src/audit.rs#L32-L124))

| Stdlib Module | Effect | Tracked Operations | Target Bucket |
| :--- | :--- | :--- | :--- |
| `io` | `io` | `stdout`, `stderr`, `stdin`, `exit`, `env_get` | `env_keys` (always present on `io` even if `[]`) |
| `fs` | `fs` | `read`, `write`, `append`, `create`, `delete`, `rename`, `list`, `mkdir`, `stat`, handle `close` | `paths` |
| `http` | `net` | `connect` (`get`/`post`/…/`request*`), `read`, `accept` (`accept_tls`), `write` (`respond`) | `hosts` (sanitized via `http_endpoint` to `host:port`, rejecting `@` userinfo) + `ports` |
| `net` | `net` | `dns`, `connect`, `bind`, `send_to`, handle `accept`/`local_addr`/`read`/`write`/`recv*`/`set_read_timeout`/`close` | `hosts` or `addrs`, plus `ports` |
| `proc` | `proc` | `spawn` (`spawn`/`run`/`output`), handle `wait`/`kill`/`close` | `cmds` |
| `time` | `time` | `now`, `monotonic`, `sleep` | *(none)* |
| `rand` | `rand` | `fill`, `u64` | *(none)* |
| `conc` | `conc` | `spawn` (`spawn`/`try_spawn`), `mailbox_send`, `mailbox_recv`, `ask`, `join` | `max_requested_cap` |
| `extern` / manifest | `ffi` | `extern_c`, `extern_rust` | `extern_c_symbols`, `extern_rust_symbols`, `rust_bridge`, `rust_crates`, `c_libs`, `c_lib_hashes`, `build_scripts`, `possible_build_scripts_or_proc_macros` |

### Transitive Closure, Caching & `--check` Baseline Diff

- **Per-package caching (`audit::report`, [audit.rs](../../../crates/bf-bundle/src/audit.rs#L492-L553)):** Direct scan results are cached under cache kind `"effects"` keyed by `p.deps` and every file in `p.files` except `bundle.lock`. Transitive effects are **always recomputed** bottom-up via topological peeling (`ready` = nodes with all dependencies already processed; empty `ready` while `pending` is non-empty reports `E_DEP_CYCLE`).
- **Summary buckets:** `pure_bundles` (`transitive_effects == []`), `proc_bundles`, `ffi_bundles`, and root `effects`.
- **Baseline diff (`audit::diff`, [audit.rs](../../../crates/bf-bundle/src/audit.rs#L554-L580)):** Validates `old["report_version"] == 1` and compares the union of bundle IDs across exactly 5 structural keys: `kind`, `direct_effects`, `transitive_effects`, `capabilities`, and `dependencies`.

> [!NOTE]
> `audit::diff` intentionally omits `sites` (which contain `file:line` locations) so adding comments or refactoring line numbers without changing capabilities does not trigger false CI failures under `bf audit --check baseline.json`.

---

## Key Call-Stack: `bf lock` / `bf audit --check`

```text
bf_cli::bundles::dispatch("lock" | "audit", args)              [crates/bf-cli/src/bundles.rs#L11-L81]
  └─ bf_bundle::Graph::resolve(dir, dev, locked)               [crates/bf-bundle/src/resolve.rs#L192-L368]
       ├─ Package::local(dir) / Package::archive(bytes)        [crates/bf-bundle/src/lib.rs#L247-L328]
       │    └─ Manifest::parse(bundle_json_bytes)              [crates/bf-bundle/src/lib.rs#L108-L189]
       ├─ (fixed-point loop) Resolver::visit(pkg, root)        [crates/bf-bundle/src/resolve.rs#L158-L190]
       │    └─ Resolver::load(name, dep, parent_dir)           [crates/bf-bundle/src/resolve.rs#L61-L157]
       │         ├─ fetch(https_or_file_url)                   [crates/bf-bundle/src/resolve.rs#L8-L32]
       │         └─ Package::archive / Package::local          [crates/bf-bundle/src/lib.rs#L247-L328]
       ├─ audit::report(&packages, &root)                      [crates/bf-bundle/src/audit.rs#L492-L553]
       │    ├─ cache::Key::entry("effects") -> read / publish  [crates/bf-bundle/src/cache.rs#L17-L68]
       │    └─ audit::scan(pkg)                                [crates/bf-bundle/src/audit.rs#L140-L491]
       │         ├─ bf_syntax::lexer::lex + parser::parse
       │         └─ bf_types::audit_receivers(&program)        [crates/bf-bundle/src/audit.rs#L157]
       └─ cargo_lock::restore(&mut inputs, prev, locked)       [crates/bf-bundle/src/cargo_lock.rs#L22-L43]
  ├─ (if cmd == "lock" && !locked) Graph::pin_cargo()          [crates/bf-bundle/src/cargo_lock.rs#L44-L61]
  │    └─ cargo_lock::generate(rust_crates)                    [crates/bf-bundle/src/cargo_lock.rs#L5-L21]
  ├─ (if cmd == "audit" && --check) audit::diff(&old, &report) [crates/bf-bundle/src/audit.rs#L554-L580]
  └─ Graph::save(dir)  (atomic NamedTempFile -> bundle.lock)   [crates/bf-bundle/src/resolve.rs#L369-L384]
```
