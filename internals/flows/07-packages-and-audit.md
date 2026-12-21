# Flow 07: Source Packages, Deterministic `.bfz` Archives, `--locked` Resolution & Capability Auditing

## Executive Brief

Blowfish's package manager (`bf-bundle`) and CLI dispatcher (`bf-cli/src/bundles.rs`) implement a **source-only, security-first packaging pipeline** covering four primary commands (`bf lock`, `bf pack`, `bf audit [--check]`, and `--locked` execution/build via `bf run` / `bf build` / `bf test`).

- **Core Security Boundary:** Neither `Graph::resolve` nor `audit::scan` ever executes bundle code, build scripts, or Cargo. Cargo is invoked exclusively during unlocked `bf lock` (`Graph::pin_cargo`) against a freshly synthesized, data-only dummy crate with an empty `src/lib.rs` ([cargo_lock.rs](../../crates/bf-bundle/src/cargo_lock.rs#L5-L21)).
- **Determinism & Integrity:** Every archive (`.bfz`) is packed in sorted `BTreeMap` path order with fixed ZIP timestamps and stripped local test/dev sections, identified by SHA-256; every cache entry under `BF_CACHE_DIR` is seeded with a build-time `BF_COMPILER_ID` and verified with a trailing 32-byte checksum.
- **Zero-Collision Staging:** Resolved dependency graphs are materialized into ephemeral `TempDir` staging trees (`bf_bundle_0`, `bf_bundle_1`, …) with reverse-span `use` rewriting and per-package FFI sandboxes, decoupling compiler frontends and test subprocesses from package layout.
- **Component Deep Dives:** [bf-bundle.md](../components/tooling/bf-bundle.md), [bf-cli.md](../components/tooling/bf-cli.md), [typechecker-core.md](../components/types/typechecker-core.md).

---

## End-to-End Architecture & Lifecycle

```mermaid
flowchart TD
    CLI["bf-cli: bundles::dispatch / prepare_inner"] -->|"bf pack"| PACK["bf_bundle::pack (lib.rs)"]
    CLI -->|"bf lock / audit / run / build / test"| RES["Graph::resolve (resolve.rs)"]

    PACK -->|"optional --locked verify"| RES
    PACK --> PKGLOC["Package::local -> Manifest::parse + allowlist"]
    PKGLOC --> SCAN1["audit::scan (syntax + main check)"]
    SCAN1 --> ZIP["Deterministic ZipWriter (strip test/dev) -> .bfz + SHA-256"]

    RES --> CFG["Layer ~/.blowfish/config.json + root manifest registries"]
    CFG --> FP["Fixed-Point Diamond Loop (max 64 iters)"]
    FP -->|"path / zip / sparse registry"| LOAD["Resolver::load (HTTPS/file, SemVer, yanked, SHA-256)"]
    LOAD -->|"depth <= 256, E_DEP_CYCLE"| VISIT["Resolver::visit -> Package DAG"]
    VISIT --> FP

    FP -->|"converged"| AUD["audit::report (audit.rs)"]
    AUD <-->|"kind: effects (BF_COMPILER_ID + trailing SHA-256)"| CACHE["bf_bundle::cache (cache.rs)"]
    AUD -->|"per-.bf dot-call tags"| RECV["bf_types::audit_receivers (bf-types/src/lib.rs)"]

    AUD --> LOCKB["Partition prod vs dev_bundles + cargo_lock::restore"]
    LOCKB -->|"locked && lock != old -> Err"| GRAPH["Graph { root, packages, report, lock }"]

    GRAPH -->|"bf lock (unlocked)"| PIN["Graph::pin_cargo -> cargo generate-lockfile"]
    GRAPH -->|"bf audit --check baseline.json"| DIFF["audit::diff (5 structural keys)"]
    GRAPH -->|"unlocked dir (lock or app)"| SAVE["Graph::save (atomic NamedTempFile -> bundle.lock)"]
    GRAPH -->|"bf run / build / test"| STAGE["Graph::stage (bf_bundle_i + reverse-span use rewrite)"]
```

---

## Cross-Crate Sequence: `bf lock`, `bf audit --check`, and `--locked` Execution

```mermaid
sequenceDiagram
    participant User as "CLI User"
    participant CLI as "bf-cli (bundles.rs)"
    participant Bundle as "bf-bundle (lib.rs / resolve.rs)"
    participant Cache as "bf-bundle (cache.rs)"
    participant Audit as "bf-bundle (audit.rs)"
    participant Types as "bf-types (audit_receivers)"
    participant Cargo as "cargo_lock.rs (cargo CLI)"
    participant Stage as "bf-bundle (stage.rs)"

    User->>CLI: "bf lock /path/to/app"
    CLI->>Bundle: "Graph::resolve(dir, dev=true, locked=false)"
    Bundle->>Bundle: "Package::local -> Manifest::parse + file allowlist"
    loop Fixed-Point Diamond Resolution (<= 64 rounds)
        Bundle->>Bundle: "Resolver::visit -> Resolver::load (path / .bfz / sparse JSON)"
        Bundle->>Bundle: "Verify SemVer, !yanked, HTTPS, SHA-256, archive bounds"
    end
    Bundle->>Audit: "audit::report(&packages, &root)"
    loop Each package in DAG
        Audit->>Cache: "Key::new(BF_COMPILER_ID) -> entry('effects').read()"
        alt Cache miss
            Audit->>Types: "bf_types::audit_receivers(&program) [if clean parse + '.']"
            Types-->>Audit: "BTreeMap<byte_offset, 'net'|'fs'|'proc'|'conc'|'user'>"
            Audit->>Audit: "2-pass token walker -> direct_effects + capabilities + sites"
            Audit->>Cache: "entry('effects').publish(json_bytes + trailing_sha256)"
        end
    end
    Audit-->>Bundle: "Topologically peeled AuditReport (report_version: 1)"
    Bundle->>Cargo: "cargo_lock::restore(&mut inputs, prev, locked=false)"
    Bundle-->>CLI: "Graph { root, packages, report, lock }"
    CLI->>Cargo: "Graph::pin_cargo() [dummy Cargo.toml + empty src/lib.rs]"
    Cargo-->>CLI: "Pinned Cargo.lock + cargo_lock_sha256 in graph.lock"
    CLI->>Bundle: "Graph::save(dir) -> atomic bundle.lock"

    User->>CLI: "bf audit --locked --check baseline.json"
    CLI->>Bundle: "Graph::resolve(dir, dev=false, locked=true)"
    Note over Bundle: "Skips sparse index HTTP; uses bundle.lock pins; verifies lock == old"
    CLI->>Audit: "audit::diff(&baseline, &graph.report)"
    alt Drift detected (diff != {})
        CLI-->>User: "Print pretty JSON diff to stderr; ExitCode::FAILURE"
    else No drift
        CLI-->>User: "Print full AuditReport JSON to stdout/-o; ExitCode::SUCCESS"
    end

    User->>CLI: "bf build --locked /path/to/app"
    CLI->>Bundle: "Graph::resolve(dir, dev=false, locked=true)"
    CLI->>Stage: "Graph::stage(tests=false)"
    Stage-->>CLI: "TempDir Stage { entry: src/bf_bundle_k.bf, bindings/bf_bundle_i/ }"
```

---

## Stage-by-Stage Data Transformations & Wire Schemas

### 1. CLI Dispatch & Input Normalization (`bf-cli/src/bundles.rs`)

`bundles::dispatch` ([bundles.rs](../../crates/bf-cli/src/bundles.rs#L11-L81)) parses `--locked`, `-o <out>` (disallowed for `lock`), `--check <baseline>` (only for `audit`), and an optional positional path (defaulting to `.`). If the path ends in `bundle.json`, it pops the filename to obtain the containing bundle directory.

Key command divergences:
- **`bf pack` ([bundles.rs](../../crates/bf-cli/src/bundles.rs#L45-L52)):** If `--locked` is specified, runs `Graph::resolve(&dir, false, true)?` first to assert the lockfile is valid and current before archiving. Then calls `bf_bundle::pack(&dir, out)` (default `<dir>/bundle.bfz`) and prints the archive's SHA-256 hex digest.
- **`bf lock` ([bundles.rs](../../crates/bf-cli/src/bundles.rs#L53-L79)):** Calls `Graph::resolve(&dir, dev=true, locked)` so both production `dependencies` and `test.dev_dependencies` are resolved and pinned; when unlocked, follows with `graph.pin_cargo()?` and saves `bundle.lock`.
- **`bf audit` ([bundles.rs](../../crates/bf-cli/src/bundles.rs#L53-L79)):** Calls `Graph::resolve(&dir, dev=false, locked)` (production graph only, preserving existing `dev_imports`/`dev_bundles` from `bundle.lock`). When `--check <baseline>` is given, computes `audit::diff(&old, &graph.report)` and exits with `ExitCode::FAILURE` if non-empty. Saves `bundle.lock` only when `!locked && dir.is_dir() && manifest.kind == "app"`.
- **`bf run` / `bf build` / `bf test` ([bundles.rs](../../crates/bf-cli/src/bundles.rs#L82-L118)):** `bundles::prepare` / `bundles::prepare_build` auto-detects `bundle.json` or `.bfz`/`.zip`, refuses `kind != "app"` unless `tests || library`, saves `bundle.lock` on unlocked directory builds, and calls `graph.stage(tests)` to hand a staged `.bf` entry path to `compile_file`.

---

### 2. Manifest Validation, Package Allowlist & Deterministic `.bfz` Packing (`bf-bundle/src/lib.rs`)

#### Manifest Schema (`bundle.json`)

```json
{
  "schema_version": 1,
  "name": "acme/web-app",
  "version": "1.2.0",
  "kind": "app",
  "main": "src/main.bf",
  "registries": {
    "default": "https://registry.example.org/index"
  },
  "dependencies": {
    "acme/http-client": {
      "source": { "registry": "default", "version": "^1.0" },
      "alias": "client"
    },
    "acme/local-util": {
      "source": { "path": "../local-util" }
    }
  },
  "test": {
    "dir": "tests",
    "dev_dependencies": {
      "acme/fixtures": {
        "source": { "zip": "vendor/fixtures.bfz", "sha256": "e3b0c442..." }
      }
    }
  },
  "ffi": {
    "rust_bridge": "ffi/bridge.rs",
    "rust_crates": {
      "ring": { "version": "0.17", "features": ["std"], "default_features": false }
    },
    "c_libs": ["ffi/libcrypto_stub.a"]
  }
}
```

`Manifest::parse` ([lib.rs](../../crates/bf-bundle/src/lib.rs#L108-L189)) uses `#[serde(deny_unknown_fields)]` and enforces:
- `schema_version == 1`, `owner/pkg` naming (`2..=64` ASCII lowercase/digit/`-` per segment, starting with `[a-z]`, excluding Windows reserved names `con`/`nul`/`aux`/`prn`/`com1..9`/`lpt1..9` via `reserved` [lib.rs](../../crates/bf-bundle/src/lib.rs#L68-L83)).
- Entrypoint exclusivity: `("app", Some(main), None)` or `("lib", None, root?)` where entry ends in `.bf` and passes `safe()` ([lib.rs](../../crates/bf-bundle/src/lib.rs#L84-L92): no empty segments, `..`, trailing `.`/space, `\`, `:`, `\0`, or Windows reserved names).
- Disjoint normal vs `test.dev_dependencies`, unique valid identifier aliases (`!= "std"`), 64-hex-char SHA-256 validation when provided on `Source::Zip`, safe `.rs` `rust_bridge`, safe `c_libs`, and valid SemVer `VersionReq` + allowlisted keys (`version`, `features`, `default_features`) on `rust_crates`.

#### Package Hygiene & Archive Limits (`Package::local`, `Package::archive`, `pack`)

- **Allowlist (`Package::allowed`, [lib.rs](../../crates/bf-bundle/src/lib.rs#L199-L216)):** Only accepts `bundle.json`, `bundle.lock` (apps only), entry `.bf`, `src/**/*.bf` (excluding `*_test.bf` and `<test_dir>/*`), `ffi/**/*.{rs,Cargo.toml,Cargo.lock}`, `ffi.rust_bridge`, `ffi.c_libs`, `LICENSE{,.md,.txt}`, `README{,.md}`, and `build.rs`.
- **Binary guard (`Package::new`, [lib.rs](../../crates/bf-bundle/src/lib.rs#L217-L246)):** Every file not listed in `ffi.c_libs` must be valid UTF-8 with **zero NUL (`\0`) bytes**.
- **Archive hardening (`Package::archive`, [lib.rs](../../crates/bf-bundle/src/lib.rs#L291-L328)):** Computes and verifies raw archive SHA-256 *before* parsing the ZIP central directory; caps entries at **16,384** and total decompressed payload at **128 MiB** (`f.take(left + 1)`); rejects symlinks, unsafe paths, and case-insensitive collisions (`names.insert(name.to_lowercase())`).
- **Deterministic `.bfz` emission (`pack`, [lib.rs](../../crates/bf-bundle/src/lib.rs#L329-L366)):** Runs `audit::scan(&p)?` first to fail fast on syntax errors or missing/illegal `main()`. Writes `p.files` in sorted `BTreeMap` key order with `zip::DateTime::default()`, stripping `"test"` from `bundle.json` and stripping `"dev_imports"` / zeroing `"dev_bundles": {}` in `bundle.lock` so local development inputs never leak into published artifacts.

---

### 3. Fixed-Point Diamond Resolution & Sparse Registry Protocol (`bf-bundle/src/resolve.rs`)

#### Sparse Registry Index JSON (`<index>/<owner>/<pkg>.json`)

```json
{
  "name": "acme/http-client",
  "versions": {
    "1.4.2": {
      "url": "https://cdn.example.org/acme/http-client-1.4.2.bfz",
      "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
      "yanked": false
    },
    "1.9.0": {
      "url": "https://cdn.example.org/acme/http-client-1.9.0.bfz",
      "sha256": "4b227777d4dd1fc61c6f884f48641d02b4d121d3fd328cb08b5531fcacdabf8a",
      "yanked": true
    }
  }
}
```

#### Transport & Security Rules (`fetch` & `Resolver::load`)

- **HTTPS-only network policy (`fetch`, [resolve.rs](../../crates/bf-bundle/src/resolve.rs#L8-L32)):** `https://` requests use `ureq` with `.https_only(true)`, 60 s global timeout, 128 MiB body limit, and `TlsProvider::Rustls` on `musl`/macOS or `TlsProvider::NativeTls` elsewhere. Plain `http://` or unknown schemes fail with `"expected HTTPS"`. Local paths and `file://` URLs read from disk.
- **Archive confinement:** Inside a `.bfz` archive (`dir == None`), `Source::Path` fails (`"path dependency inside archive"`) and local `Source::Zip` fails (`"local zip inside archive"`). Remote `https://` zips require a SHA-256 digest in `bundle.json` or `bundle.lock`. HTTPS registries must serve HTTPS archive URLs (`"expected HTTPS archive"`).
- **Locked mode short-circuit ([resolve.rs](../../crates/bf-bundle/src/resolve.rs#L102-L107)):** When `locked == true`, `Resolver::load` never fetches `<index>/<owner>/<pkg>.json`; it selects the highest matching SemVer pin from `old["bundles"]` (and `old["dev_bundles"]` when `dev == true`) matching `source == "github-sparse:<registry>"`.

#### End-to-End Fixed-Point Resolution & Lockfile Assembly (Typed Pseudo-Python)

`Graph::resolve` & `Resolver::{load, visit}` — [resolve.rs](../../crates/bf-bundle/src/resolve.rs#L40-L368):

```python
Family = tuple[str, str, int, int]  # (registry, pkg_name, major, minor if major == 0 else 0)

def resolve_graph(path: Path, dev: bool, locked: bool) -> Graph:
    root_pkg = load_root_local_or_archive(path)
    old_lock = load_existing_bundle_lock(root_pkg, path)  # Value::Null if absent

    # Layer registries: ~/.blowfish/config.json overlaid by root manifest registries
    registries = load_user_config_registries()
    for reg_name, reg_url in root_pkg.manifest.registries.items():
        registries[reg_name] = resolve_relative_if_not_url(base_dir(path), reg_url)

    resolver = Resolver(
        registries=registries, old=old_lock, locked=locked, dev=dev,
        choices={}, constraints={}, indexes={}, archives={}, packages={}, visiting=set(),
    )

    # Bounded fixed-point diamond convergence:
    # A tighter upper bound on one branch can lower the selected release of a shared
    # SemVer compatibility family, which can itself alter transitive dependency edges.
    seen_choice_maps: set[frozendict[Family, Version]] = set()
    while True:
        frozen = freeze(resolver.choices)
        if frozen in seen_choice_maps or len(seen_choice_maps) > 64:
            raise Error("incompatible dependency constraints")
        seen_choice_maps.add(frozen)

        resolver.packages.clear()
        resolver.constraints.clear()
        root_id = resolver.visit(root_pkg.clone(), is_root=True)  # depth<=256, cycle check

        next_choices: dict[Family, Version] = {}
        for fam, reqs in resolver.constraints.items():
            # Pick the lowest selected version across all branches in the same SemVer family
            candidate = min(ver for (_req, ver) in reqs)
            if not all(req.matches(candidate) for (req, _ver) in reqs):
                raise Error(f"incompatible requirements for {fam[1]}")
            if any(ver != candidate for (_req, ver) in reqs):
                next_choices[fam] = candidate

        if next_choices == resolver.choices:
            break
        resolver.choices = next_choices

    # Run cached static capability audit + topological transitive closure
    report = audit_report(resolver.packages, root_id)

    # Partition reachable production bundles (BFS over root's normal deps only) vs dev_bundles
    prod_ids = bfs_from_root_normal_deps(resolver.packages, root_id, root_pkg.manifest)
    lock = build_lock_skeleton(root_id, prod_ids, report)

    for pkg_id, pkg in resolver.packages.items():
        ffi_caps = report["bundles"][pkg_id]["capabilities"].get("ffi")
        if ffi_caps is not None:
            inputs = copy(ffi_caps)
            if "ffi/Cargo.lock" in pkg.files:
                inputs["cargo_lock_sha256"] = sha256_hex(pkg.files["ffi/Cargo.lock"])
            prev = (old_lock["ffi_lock"][pkg_id] if pkg_id in prod_ids
                    else old_lock["dev_bundles"][pkg_id]["ffi_lock"])
            cargo_lock_restore(inputs, prev, locked)  # verifies SHA-256 / fails if locked & missing
            attach_ffi_lock(lock, pkg_id, prod_ids, inputs)
        if pkg_id != root_id:
            section = "bundles" if pkg_id in prod_ids else "dev_bundles"
            lock[section][pkg_id] = merge_pin_and_effects(pkg, report["bundles"][pkg_id], lock[section].get(pkg_id))

    # Preserve dev_imports and dev_bundles verbatim on non-dev runs (bf run / bf build / bf audit)
    preserve_or_update_dev_sections(lock, old_lock, dev, resolver.packages, root_id)

    if locked and lock != old_lock:
        raise Error("stale or missing bundle.lock")
    return Graph(root=root_id, packages=resolver.packages, report=report, lock=lock)
```

#### `bundle.lock` Wire Schema

```json
{
  "lock_version": 1,
  "root": {
    "id": "acme/web-app@1.2.0",
    "dependencies": {
      "client": "acme/http-client@1.4.2",
      "local_util": "acme/local-util@0.1.0"
    },
    "inferred_effects": ["io", "net"]
  },
  "bundles": {
    "acme/http-client@1.4.2": {
      "source": "github-sparse:default",
      "url": "https://cdn.example.org/acme/http-client-1.4.2.bfz",
      "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
      "imports": {},
      "dependencies": [],
      "inferred_effects": ["net"]
    }
  },
  "dev_imports": {
    "fixtures": "acme/fixtures@0.2.0"
  },
  "dev_bundles": {
    "acme/fixtures@0.2.0": {
      "source": "zip",
      "url": "vendor/fixtures.bfz",
      "sha256": "e3b0c442...",
      "imports": {},
      "dependencies": [],
      "inferred_effects": ["fs"]
    }
  },
  "ffi_lock": {
    "acme/web-app@1.2.0": {
      "ops": ["extern_rust"],
      "rust_crates": { "ring": { "version": "0.17", "features": ["std"], "default_features": false } },
      "cargo_lock": "# This file is automatically @generated by Cargo...",
      "cargo_lock_sha256": "7d865e959b2466918c9863afca942d0fb89d7c9ac0c99bafc3749504ded97730"
    }
  }
}
```

---

### 4. Isolated Cargo Lockfile Pinning (`bf-bundle/src/cargo_lock.rs`)

Because `extern "rust"` crates are declared as SemVer requirements in `bundle.json` (`ffi.rust_crates`), Blowfish pins their exact Cargo dependency graph in `bundle.lock` without running user bridges or build scripts:

1. **`manifest_for` ([cargo_lock.rs](../../crates/bf-bundle/src/cargo_lock.rs#L63-L82)):** Synthesizes a standalone `[workspace]` `Cargo.toml` (`name = "blowfish-ffi"`, `edition = "2024"`) containing only `[dependencies.<name>]` entries (`version`, optional `features`, optional `default-features`).
2. **`Graph::pin_cargo` ([cargo_lock.rs](../../crates/bf-bundle/src/cargo_lock.rs#L44-L61)):** Runs only during unlocked `bf lock`. For each package with non-empty `ffi.rust_crates` and no checked-in `ffi/Cargo.lock`, writes `Cargo.toml` and an **empty `src/lib.rs`** to a fresh `TempDir` and executes `cargo generate-lockfile` ([cargo_lock.rs](../../crates/bf-bundle/src/cargo_lock.rs#L5-L21)). Stores `cargo_lock` + `cargo_lock_sha256` in `lock["ffi_lock"][id]` (or `lock["dev_bundles"][id]["ffi_lock"]`).
3. **`cargo_lock::restore` ([cargo_lock.rs](../../crates/bf-bundle/src/cargo_lock.rs#L22-L43)):** Runs during `Graph::resolve`. If `ffi/Cargo.lock` is absent and `rust_crates` matches the previous lockfile, verifies `sha(old.cargo_lock) == old.cargo_lock_sha256` and carries the pin forward. Under `--locked`, a tampered checksum fails with `"Cargo.lock SHA-256 mismatch"` and a missing pin fails with `"missing Cargo lock. Run bf lock"`.

---

### 5. Namespace-Isolated Staging & Reverse-Span `use` Rewriting (`bf-bundle/src/stage.rs`)

When `bf run`, `bf build`, or `bf test` prepares a bundle, `Graph::stage` ([stage.rs](../../crates/bf-bundle/src/stage.rs#L12-L178)) assigns one deterministic module prefix `bf_bundle_<i>` per sorted resolved package ID (`owner/pkg@version`) — **one per identity, not per edge**, so diamond dependencies share a single Blowfish module and FFI bridge crate.

```text
<TempDir>/
├── src/
│   ├── bf_bundle_0.bf                # entry file of package 0
│   ├── bf_bundle_0/<submod>.bf       # src/<submod>.bf of package 0
│   ├── bf_bundle_1.bf                # entry file of package 1
│   └── bf_tests/<path>_test.bf       # copied from root's test_dir when tests == true
└── bindings/
    ├── root                          # contains root's "bf_bundle_<k>" prefix
    └── bf_bundle_<i>/
        ├── bundle.json
        ├── Cargo.toml                # cargo_lock::manifest_for(&ffi.rust_crates)
        ├── Cargo.lock                # from bundle.lock ffi_lock, overridden by ffi/Cargo.lock
        └── source/<rel_path>         # all .rs files and ffi.c_libs for package i
```

Every staged `.bf` file is lexed (`bf_syntax::lexer::lex`) and rewritten **in reverse token order** ([stage.rs](../../crates/bf-bundle/src/stage.rs#L114-L166)) so mutating byte ranges never invalidates earlier token spans:

```python
# Graph::stage reverse-span `use` rewriter — crates/bf-bundle/src/stage.rs#L114-L166
for i, tok in reversed(list(enumerate(tokens))):
    if tok.kind != TokenKind.KwUse:
        continue
    first = tokens[i + 1] if i + 1 < len(tokens) else None
    if not is_ident(first) or first.name == "std":
        continue

    name = first.name
    # Enforce isolation: production sources cannot import test.dev_dependencies
    if not is_test_file and name in dev_dep_aliases and name in pkg.deps:
        raise Error(f"development dependency {name} is only available to tests")

    if name in pkg.deps:
        replacement = prefix_by_id[pkg.deps[name]]         # e.g. "bf_bundle_1"
    elif (is_test_file and name == pkg_basename_underscored) or name == entry_stem:
        replacement = own_prefix                           # self-import (test or submodule)
    else:
        replacement = f"{own_prefix}::{name}"              # local submodule inside this package

    next_kind = tokens[i + 2].kind if i + 2 < len(tokens) else None
    # `use client` -> `use bf_bundle_1 as client`, while `use client::get` -> `use bf_bundle_1::get`
    alias_suffix = f" as {name}" if next_kind not in (TokenKind.ColonColon, TokenKind.KwAs) else ""
    text = text[:first.span.start] + replacement + alias_suffix + text[first.span.end:]
```

---

### 6. Content-Addressed Artifact Cache (`bf-bundle/src/cache.rs` & `build.rs`)

`bf-bundle::cache` provides lock-free, self-invalidating caching shared by `audit::report` (`"effects"`), `bf-cli/native.rs` (`"objects"`), and `bf-cli/bridge.rs` (`"ffi"`):

1. **Root directory (`cache::root`, [cache.rs](../../crates/bf-bundle/src/cache.rs#L5-L14)):** Checks `BF_CACHE_DIR`, then `<USERPROFILE|HOME>/.blowfish/cache`, then `<temp_dir>/.blowfish/cache`.
2. **Build-time compiler fingerprint (`crates/bf-bundle/build.rs`, [build.rs](../../crates/bf-bundle/build.rs#L1-L44)):** Hashes workspace `Cargo.lock` & `Cargo.toml`, `build.rs`, every `crates/*/Cargo.toml` and `crates/*/src/**` in sorted order, plus `TARGET`, `PROFILE`, `CARGO_PKG_VERSION`, and `CARGO_ENCODED_RUSTFLAGS`, emitting `BF_COMPILER_ID`. Every `cache::Key::new()` ([cache.rs](../../crates/bf-bundle/src/cache.rs#L18-L22)) unconditionally seeds itself with `BF_COMPILER_ID`.
3. **Length-prefixed framing (`Key::add`, [cache.rs](../../crates/bf-bundle/src/cache.rs#L23-L27)):** Feeds `(bytes.len() as u64).to_le_bytes() || bytes` into SHA-256 to eliminate concatenation ambiguity.
4. **Atomic checksummed storage (`Entry::{read, publish}`, [cache.rs](../../crates/bf-bundle/src/cache.rs#L37-L68)):** Writes `data || SHA256(filename || data)` to a `NamedTempFile` in `<root>/<kind>/` and atomically `persist`s to `<root>/<kind>/<sha256_hex>`. All write failures (full disk, read-only `$HOME`) are swallowed so caching never fails a build; `read()` strips and verifies the trailing 32-byte checksum, returning `None` on corruption.

---

### 7. Type-Directed + Token Capability Auditor & `--check` Diff (`bf-bundle/src/audit.rs`)

`audit::scan` ([audit.rs](../../crates/bf-bundle/src/audit.rs#L140-L491)) audits **every `.bf` file in a package before dead-code elimination** so unreachable helpers, hidden backdoors, and FFI hooks are always surfaced.

#### Hybrid Type-Directed Receiver Disambiguation (`bf_types::audit_receivers`)

Certain method names are ambiguous syntactically: `socket.recv()` is a `net` capability, `inbox.recv()` is a `conc` capability, and `my_struct.recv()` is a pure user method. When a `.bf` file parses cleanly and contains `.`, `audit::scan` invokes `bf_types::audit_receivers(&program)` ([bf-types/src/lib.rs](../../crates/bf-types/src/lib.rs#L2153-L2167), classification hook at [bf-types/src/lib.rs](../../crates/bf-types/src/lib.rs#L9679-L9695)):

```python
# TypeChecker::check_method_call audit hook — crates/bf-types/src/lib.rs#L9679-L9695
def tag_receiver(subst: TypeSubst, recv_ty: Ty, method_span_start: int, sites: dict[int, str]) -> None:
    match subst.resolve(recv_ty):
        case Ty.Handle(HandleKind.File):                                         tag = "fs"
        case Ty.Handle(HandleKind.ChildProcess):                                 tag = "proc"
        case Ty.Handle(HandleKind.TcpStream | HandleKind.UdpSocket | HandleKind.TcpListener):
                                                                                 tag = "net"
        case Ty.Handle(_):                                                       tag = "conc"
        case Ty.Var(_):                                                          tag = ""      # unresolved -> leave gap!
        case _:                                                                  tag = "user"  # suppresses false positives
    if tag:
        sites[method_span_start] = tag
```

> [!IMPORTANT]
> **Soundness vs. Precision Split:** Emitting `"user"` for known non-handle types suppresses false positives on user-defined `.send()`/`.recv()`/`.close()` methods (`audit.rs` matches `("user", _) => continue`). Leaving `Ty::Var(_)` **untagged** (which happens when a variable's type comes from an external package not loaded during single-file `audit_receivers`) deliberately falls through to `audit::scan`'s conservative fallback (`send_to` → `net`, `send`/`recv`/`ask`/`join`/`close` → `conc`) so unresolved handles are never silently missed!

#### Endpoint Sanitization (`http_endpoint`) & All 8 Effects + FFI

`http_endpoint(url)` ([audit.rs](../../crates/bf-bundle/src/audit.rs#L7-L30)) extracts **only `host:port`** (defaulting `https` → `443`, `http` → `80`, supporting bracketed IPv6 `[::1]:8080`, and rejecting URLs containing `@` userinfo) so secret paths, query tokens, and fragments never leak into committed audit baselines.

```python
# audit::scan two-pass capability walker — crates/bf-bundle/src/audit.rs#L140-L491
def audit_scan_package(pkg: Package) -> dict:
    caps, sites, found_main = {}, [], False
    for file, raw_bytes in pkg.files.items():
        if not file.endswith(".bf"):
            continue
        tokens = lex(file, raw_bytes)                       # lex errors fail scan
        program, parse_diags = parse(tokens)
        receivers = bf_types.audit_receivers(program) if (not parse_diags.has_errors() and has_dot(tokens)) else {}
        toks = strip_trivia(tokens)                         # drop DocComment, ModuleDoc, Newline, Eof

        # Pass 1: Collect file-scoped string constants, `use std::...` aliases, `extern "C"|"rust"` fns
        constants, modules, items, foreign, skip = collect_file_decls(toks)

        # Pass 2: Walk body tokens tracking enclosing fn name & brace depth
        for i, tok in enumerate(toks):
            if i in skip: continue
            found_main |= track_fn_and_enforce_main_rules(pkg, file, toks, i)  # lib forbids main()
            if prev_is_decl_kw(toks, i): continue           # skip ident right after fn/let/use/as

            qualified = i >= 2 and toks[i - 1].kind in (Dot, ColonColon, QDot)
            module, name = resolve_module_and_name(toks, i, qualified, modules, items)
            tag = receivers.get(tok.span.start)

            # Classification priority:
            # 1. Unqualified call to local `extern "C"|"rust"` fn -> ("ffi", "extern_c"|"extern_rust", ...)
            # 2. Type-directed receiver tag ("net"|"fs"|"proc"|"conc"|"user")
            # 3. `classify(module, name)` over std::{io,fs,http,net,proc,time,rand,conc}
            #    (covering all 8 Blowfish effects: io, fs, net, proc, time, rand, conc + ffi)
            #    with conservative qualified-call fallback for `send_to` (net) and `conc` ops
            hit = classify_site(foreign, tag, module, name, qualified, toks, i)
            if hit is None: continue
            effect, op, target_bucket = hit

            add_unique(caps[effect]["ops"], op)
            # Extract metadata:
            # - conc/spawn: max_requested_cap = 0 (unbounded) | 64 (default) | int lit | "<dynamic>"
            # - http/*: http_endpoint(url_arg) -> "host:port" (strips path/query/fragment) + port int
            # - fs/rename: records both src and dst paths
            # - net/*: extracts literal ports from "host:port" or 2nd integer arg
            # - const string folding: resolves `const URL = "..."` or emits "<dynamic>"
            target = extract_target_and_update_caps(caps[effect], effect, op, target_bucket, module, name, toks, i, constants)
            sites.append({"effect": effect, "op": op, "target": target, "fn": cur_fn, "loc": f"{file}:{line}"})

    if pkg.manifest.kind == "app" and not found_main:
        raise Error("app entry has no main function")
    attach_manifest_ffi_and_build_scripts(caps, pkg)        # rust_bridge + helper .rs hashes, c_lib_hashes, build.rs
    ensure_io_env_keys_array(caps)
    sort_recursively(caps); sites.sort(key=json_dumps)
    return build_bundle_audit_entry(pkg, caps, sites)
```

#### Audit Report & `--check` Baseline Diff Payloads

`audit::report` ([audit.rs](../../crates/bf-bundle/src/audit.rs#L492-L553)) caches per-package direct scan results under `cache::Key::entry("effects")` (keyed on `p.deps` and all files except `bundle.lock`), then **always recomputes `transitive_effects`** via topological peeling (erroring `E_DEP_CYCLE` if any cycle remains).

```json
{
  "report_version": 1,
  "root": "acme/web-app@1.2.0",
  "summary": {
    "effects": ["io", "net"],
    "pure_bundles": ["acme/local-util@0.1.0"],
    "proc_bundles": [],
    "ffi_bundles": ["acme/web-app@1.2.0"]
  },
  "bundles": {
    "acme/http-client@1.4.2": {
      "kind": "lib",
      "direct_effects": ["net"],
      "transitive_effects": ["net"],
      "capabilities": {
        "net": {
          "hosts": ["api.example.org:443"],
          "ops": ["connect"],
          "ports": [443]
        }
      },
      "sites": [
        { "effect": "net", "op": "connect", "target": "api.example.org:443", "fn": "fetch_user", "loc": "src/lib.bf:18" }
      ],
      "dependencies": []
    }
  }
}
```

`audit::diff` ([audit.rs](../../crates/bf-bundle/src/audit.rs#L554-L580)) compares `old` and `new` across the union of bundle IDs on **exactly 5 keys**: `kind`, `direct_effects`, `transitive_effects`, `capabilities`, and `dependencies` — deliberately excluding `sites` so refactoring comments or shifting line numbers never causes false CI failures:

```json
{
  "acme/http-client@1.4.2": {
    "capabilities": {
      "before": { "net": { "hosts": ["api.example.org:443"], "ops": ["connect"], "ports": [443] } },
      "after":  { "net": { "hosts": ["api.example.org:443", "evil.example.net:443"], "ops": ["connect"], "ports": [443] } }
    }
  }
}
```

---

## Indented Cross-Crate Call-Stacks

### Call-Stack A: `bf lock` (Unlocked Resolution + Audit + Cargo Pinning)

```text
bf_cli::main -> 16 MiB thread -> run_cli                       [../../crates/bf-cli/src/main.rs#L32-L85]
  └─ bf_cli::bundles::dispatch("lock", args)                   [../../crates/bf-cli/src/bundles.rs#L11-L81]
       ├─ bf_bundle::Graph::resolve(dir, dev=true, locked=false) [../../crates/bf-bundle/src/resolve.rs#L192-L368]
       │    ├─ Package::local(dir, json!({}))                  [../../crates/bf-bundle/src/lib.rs#L247-L290]
       │    │    ├─ Manifest::parse(bundle_json_bytes)         [../../crates/bf-bundle/src/lib.rs#L108-L189]
       │    │    └─ Package::new (allowlist + UTF-8/no-NUL)    [../../crates/bf-bundle/src/lib.rs#L199-L246]
       │    ├─ (fixed-point loop, <= 64 iterations)
       │    │    └─ Resolver::visit(pkg, root=true)            [../../crates/bf-bundle/src/resolve.rs#L158-L190]
       │    │         └─ Resolver::load(name, dep, parent_dir) [../../crates/bf-bundle/src/resolve.rs#L61-L157]
       │    │              ├─ fetch(https_or_file_url)         [../../crates/bf-bundle/src/resolve.rs#L8-L32]
       │    │              └─ Package::archive(bytes, pin, sha) [../../crates/bf-bundle/src/lib.rs#L291-L328]
       │    ├─ audit::report(&packages, &root)                 [../../crates/bf-bundle/src/audit.rs#L492-L553]
       │    │    ├─ cache::Key::new() (BF_COMPILER_ID) -> entry("effects") [../../crates/bf-bundle/src/cache.rs#L17-L68]
       │    │    └─ (on miss) audit::scan(pkg)                 [../../crates/bf-bundle/src/audit.rs#L140-L491]
       │    │         ├─ bf_syntax::lexer::lex + parser::parse
       │    │         ├─ bf_types::audit_receivers(&program)   [../../crates/bf-types/src/lib.rs#L2153-L2167]
       │    │         │    └─ TypeChecker::check_method_call   [../../crates/bf-types/src/lib.rs#L9679-L9695]
       │    │         └─ audit::classify + audit::http_endpoint [../../crates/bf-bundle/src/audit.rs#L7-L124]
       │    └─ cargo_lock::restore(&mut inputs, prev, false)   [../../crates/bf-bundle/src/cargo_lock.rs#L22-L43]
       ├─ Graph::pin_cargo()                                   [../../crates/bf-bundle/src/cargo_lock.rs#L44-L61]
       │    └─ cargo_lock::generate(&ffi.rust_crates)          [../../crates/bf-bundle/src/cargo_lock.rs#L5-L21]
       │         ├─ cargo_lock::manifest_for(&ffi.rust_crates) [../../crates/bf-bundle/src/cargo_lock.rs#L63-L82]
       │         └─ Command("cargo").arg("generate-lockfile")  [isolated TempDir with empty src/lib.rs]
       └─ Graph::save(dir) (atomic NamedTempFile -> bundle.lock) [../../crates/bf-bundle/src/resolve.rs#L369-L384]
```

### Call-Stack B: `bf pack --locked` & `bf build --locked` (Locked Verification + Staging)

```text
bf_cli::bundles::dispatch("pack", ["--locked", dir, "-o", out]) [../../crates/bf-cli/src/bundles.rs#L45-L52]
  ├─ bf_bundle::Graph::resolve(dir, dev=false, locked=true)    [../../crates/bf-bundle/src/resolve.rs#L192-L368]
  │    ├─ Resolver::load -> bundle.lock pin lookup (no index HTTP) [../../crates/bf-bundle/src/resolve.rs#L102-L107]
  │    ├─ cargo_lock::restore(..., locked=true)                [../../crates/bf-bundle/src/cargo_lock.rs#L22-L43]
  │    └─ assert lock == resolver.old ("stale or missing bundle.lock") [../../crates/bf-bundle/src/resolve.rs#L358-L360]
  └─ bf_bundle::pack(dir, out)                                 [../../crates/bf-bundle/src/lib.rs#L329-L366]
       ├─ Package::local(dir, Value::Null)                     [../../crates/bf-bundle/src/lib.rs#L247-L290]
       ├─ audit::scan(&pkg)                                    [../../crates/bf-bundle/src/audit.rs#L140-L491]
       └─ ZipWriter (sorted BTreeMap, strip test/dev, fixed DateTime) -> sha256

bf_cli::native::build(args)                                    [../../crates/bf-cli/src/native.rs#L376-L547]
  └─ bf_cli::bundles::prepare_build(path, locked=true, library) [../../crates/bf-cli/src/bundles.rs#L85-L118]
       ├─ bf_bundle::Graph::resolve(path, false, true)         [../../crates/bf-bundle/src/resolve.rs#L192-L368]
       └─ bf_bundle::Graph::stage(tests=false)                 [../../crates/bf-bundle/src/stage.rs#L12-L178]
            ├─ write bindings/bf_bundle_<i>/{bundle.json,Cargo.toml,Cargo.lock,source/...}
            ├─ write bindings/root
            └─ for each .bf: lex -> reverse-span `use` rewrite -> write src/bf_bundle_<i>[.bf|/<submod>.bf]
```
