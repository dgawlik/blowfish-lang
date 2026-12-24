# Blowfish Runtime Specification

> **Status:** v1.0 Draft — Simplified & Hardened Specification (Round 10)
> **Related:** [LANGUAGE.md](./LANGUAGE.md)
> **Implementation Language:** Rust
> **Backend:** Custom Perceus IR → Cranelift (JIT & AOT)

---

## 1. Runtime Philosophy & Architecture Overview

The Blowfish Runtime is a single integrated toolchain and execution environment (`bf`) that **resolves, audits, compiles, links, and runs** Blowfish **bundles**. It turns Blowfish's compile-time inferred effect system ([LANGUAGE.md §5](./LANGUAGE.md)) into **automatic, zero-boilerplate capability visibility**:

1. **Everything Is a Bundle:** Applications (`app`) and libraries (`lib`) share one uniform package unit described by a minimal `bundle.json` manifest (metadata, dependencies, and optional FFI build inputs—**no upfront permission restriction boilerplate**).
2. **Source-Verified Capability Auditing (`bf audit`):** Rather than requiring developers to pre-declare brittle allowlists or restricting dependency capabilities upfront, `bf audit` statically analyzes the `.bf` source code of the root bundle and every direct + transitive dependency and emits a **deterministic JSON capability report** detailing exact inferred effects, stdlib operations, statically-known literal targets, call sites, and FFI/process surfaces.
3. **Optional CI Drift Detection (`--check` & `bundle.lock`):** `bf audit` always produces the full JSON report; teams can commit a baseline (`audit.json`) and run `bf audit --check audit.json` (or `bf build --locked` against `bundle.lock`'s `inferred_effects`) to catch unexpected capability changes when upgrading dependencies (e.g., a pure library suddenly introducing `net`, `proc`, or `ffi`).
4. **Reproducible & Source-Auditable:** Bundles are distributed as source (local folders, `.bfz` zip archives, or GitHub sparse index releases) pinned by a deterministic `bundle.lock` (SHA-256 verified), enabling full cross-bundle monomorphization and trustworthy source-level effect inference.

```text
  bundle.json + bundle.lock + src/**/*.bf
                     │
                     ▼
  [1. Resolver & Integrity Check]       (path / .bfz zip / GitHub sparse index + SHA-256)
                     │
                     ▼
  [2. Type & Effect Inference]          (Infer exact effect rows, stdlib ops, static literals & sites)
                     │
                     ▼
  [3. Capability Report (`bf audit`)]   (Emit deterministic JSON report; optional `--check` diff vs baseline)
                     │
                     ▼
  [4. Monomorphize & Perceus IR]        (Specialize generics/rows, biased Perceus RC, `Weak`, `mark_shared`)
                     │
                     ▼
  [5. Cranelift Codegen & Link]         (Content-addressed cache; JIT for `bf run` / `bf test` or
                                         AOT standalone executable / `--staticlib` for `bf build`)
```

---

## 2. Bundles & Packaging

### 2.1 Bundle Kinds (`app` vs `lib`)
Every Blowfish project is a **bundle** defined by a root `bundle.json` manifest:
- **`app` bundle:** An executable bundle with an explicit `main` entry file (`fn main()`, `effect fn main()`, or `(effect) fn main(args: Array[Str])`, returning `Unit`, `i32`/`Int` exit code `0..=99`, or `[#Ok(()) | ..]`—CLI arguments pass explicitly to `main(args)` rather than ambient globals). An `app` cannot be imported as a library dependency by another bundle.
- **`lib` bundle:** A reusable library bundle exporting its public module tree (rooted at `src/lib.bf` or explicit `src/` modules). Libraries cannot define a runnable `main` entry point.

### 2.2 Standard Bundle Layout
```text
my-bundle/
├── bundle.json          # Bundle metadata, dependencies, test config, optional FFI build config
├── bundle.lock          # Deterministic lockfile (generated/verified by `bf`)
├── src/
│   ├── main.bf          # Required if kind == "app" (or path specified in "main")
│   ├── lib.bf           # Root module if kind == "lib"
│   └── net/
│       └── client.bf    # Module `net::client` (File = Module)
└── tests/               # Optional integration/unit tests (`*_test.bf`, stripped from `bf pack`/`bf build`)
    └── client_test.bf
```

### 2.3 Source-Only Distribution & `.bfz` Archive Format
Bundles are distributed as **source packages** (no opaque precompiled bytecode):
- **Cross-platform portability:** A single archive builds natively on Windows, Linux, and macOS via Cranelift.
- **Cross-bundle monomorphization:** Row-polymorphic records/variants, const-generic arrays `[T; N]`, and Perceus RC borrow inference specialize seamlessly across bundle boundaries.
- **Trustworthy auditing:** `bf audit` always infers effects directly from `.bf` source rather than trusting self-reported binary metadata.

A zipped bundle (`.bfz`, standard ZIP with Deflate/Zstd compression) contains `bundle.json`, `src/**/*.bf`, optional `ffi/` Rust bridge source, and optional license/README files. Non-source binaries inside a `.bfz` are rejected unless explicitly listed under `ffi.c_libs`.

### 2.4 `bundle.json` Examples

**App Bundle Example:**
```json
{
  "schema_version": 1,
  "name": "acme/log-shipper",
  "version": "0.1.0",
  "kind": "app",
  "main": "src/main.bf",
  "dependencies": {
    "acme/http-client": { "source": { "registry": "default", "version": "^1.2.0" } },
    "acme/json-parser": { "source": { "path": "../json-parser" } }
  }
}
```

**Library Bundle Example (with optional Rust FFI build config):**
```json
{
  "schema_version": 1,
  "name": "acme/gzip",
  "version": "0.2.0",
  "kind": "lib",
  "root": "src/lib.bf",
  "ffi": {
    "rust_bridge": "ffi/bridge.rs",
    "rust_crates": {
      "flate2": { "version": "1.0.34", "features": ["zlib-rs"], "default_features": false }
    },
    "c_libs": []
  },
  "dependencies": {}
}
```

---

## 3. Distribution Channels, GitHub Sparse Index & `bundle.lock`

Blowfish supports three bundle distribution mechanisms:

### 3.1 Local Folder (`path`) & Dependency Graph Rules
Used for monorepos and local development:
```json
"source": { "path": "../shared/auth" }
```
- Paths resolve relative to the directory containing the importing `bundle.json`.
- **Import Name Mapping & Collision Aliases:** A dependency `"acme/weather-api"` imports into Blowfish modules under its unscoped snake-case name (`use weather_api::...`). If an importing bundle depends on two differently scoped bundles with the same short name (e.g., `"acme/json"` and `"other/json"`), it must set an explicit `"alias"` field on at least one dependency entry (e.g., `"alias": "other_json"`).
- **SemVer Resolution & Major-Version Coexistence (Diamond Dependencies):**
  - SemVer-compatible requirements for the same bundle (`^1.2.0` and `^1.4.0`) unify to a single highest compatible version (`1.4.x`) sharing one nominal type identity across the diamond.
  - SemVer-incompatible major versions (e.g., `acme/json@^1.0` and `acme/json@^2.0`) **coexist privately** as separate bundle instances with **distinct nominal type identities** (passing a `v1` nominal type into a `v2` API is a compile-time nominal mismatch error).
- **Acyclic Dependency Graph:** Cyclic bundle dependencies (`A -> B -> A`) are rejected with a hard resolver error (`E_DEP_CYCLE`).

### 3.2 Zipped Package (`.bfz` / `.zip`)
Used for vendored, offline, or direct-release bundles:
```json
"source": {
  "zip": "./vendor/http-client-1.2.0.bfz",
  "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
}
```
*(Remote `https://...` `.bfz` URLs require an explicit `sha256` or lockfile pin.)*

### 3.3 GitHub Sparse Index
Decentralized package discovery hosted on GitHub (similar to Cargo's sparse HTTP index protocol). `bf` fetches a single JSON file per bundle name over HTTPS (e.g., `https://raw.githubusercontent.com/<org>/<index-repo>/main/index/<scope>/<name>.json`):

```json
{
  "name": "acme/http-client",
  "repository": "https://github.com/acme/http-client",
  "versions": {
    "1.2.0": {
      "url": "https://github.com/acme/http-client/releases/download/v1.2.0/http-client-1.2.0.bfz",
      "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
      "inferred_effects": ["net", "time"],
      "dependencies": {
        "acme/url": "^0.3.0"
      },
      "yanked": false
    }
  }
}
```
- `inferred_effects` lets tools preview a package's direct effects before download; after download, `bf audit` **always re-infers** effects directly from `.bf` source.
- Additional/private GitHub sparse indexes can be configured in `bundle.json` (or `~/.blowfish/config.json`) under `"registries"`.

Set each registry URL to the directory containing the scope directories, including the final `/index` where applicable. A local directory also works for an offline index. For example, `"registries": {"default": "./index"}` resolves `acme/json` via `./index/acme/json.json`. The project supplies the default index location. HTTPS indexes require HTTPS archive URLs. Archive paths in an offline index can be relative to the index root.

### 3.4 Deterministic Lockfile (`bundle.lock`)
Every `app` bundle maintains a `bundle.lock` (checked into version control) that pins exact resolved versions, download URLs/paths, archive SHA-256 hashes, FFI Cargo lock digests, and verified `inferred_effects`:

```json
{
  "lock_version": 1,
  "bundles": {
    "acme/http-client@1.2.0": {
      "source": "github-sparse:default",
      "url": "https://github.com/acme/http-client/releases/download/v1.2.0/http-client-1.2.0.bfz",
      "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
      "inferred_effects": ["net", "time"],
      "dependencies": ["acme/url@0.3.1"]
    },
    "acme/url@0.3.1": {
      "source": "github-sparse:default",
      "url": "https://github.com/acme/url/releases/download/v0.3.1/url-0.3.1.bfz",
      "sha256": "4b227777d4dd1fc61c6f884f48641d02b4d121d3fd328cb08b5531fcacdabf8a",
      "inferred_effects": [],
      "dependencies": []
    }
  },
  "dev_bundles": {},
  "ffi_lock": {}
}
```
- `bf build --locked` / `bf audit --locked` fails if `bundle.lock` is stale or any archive SHA-256 or inferred `DirectEffects` set (`inferred_effects`) differs.
- Test-only `dev_dependencies` are pinned separately under `"dev_bundles"` with their aliases in `"dev_imports"` (verified by `bf test --locked`, ignored by `bf build --locked` / `bf audit --locked`).
- Local `path` dependencies omit `"sha256"` in `bundle.lock` (recording `"path"` and `"inferred_effects"` only) so active monorepo edits do not invalidate `--locked` unless their inferred effect set changes.

---

## 4. Capability Auditing & JSON Report (`bf audit`)

Blowfish tracks 8 built-in side-effect tags ([LANGUAGE.md §5.2](./LANGUAGE.md)) directly from `.bf` source code—with **zero** upfront permission manifests and **zero** runtime capability restrictions on bundles or dependencies.

### 4.1 Audited Capabilities & Operations Catalog

| Effect Tag | Audited Operations (`ops`) | Static Literal Targets Extracted (when constant, else `"<dynamic>"`) |
| :--- | :--- | :--- |
| `io` | `stdin`, `stdout`, `stderr`, `exit`, `env_get` | `env_keys` (e.g., `["LOG_LEVEL", "PORT"]`) |
| `fs` | `read`, `write`, `append`, `create`, `delete`, `rename`, `list`, `mkdir`, `stat` | `paths` (e.g., `["./out/forecast.txt", "<dynamic>"]`) |
| `net` | `dns`, `connect`, `bind`, `send_to` | `hosts` / `addrs` / `ports` (e.g., `["api.weather.test:443"]`) |
| `proc` | `spawn` | `cmds` (e.g., `["git", "<dynamic>"]`) |
| `conc` | `spawn`, `mailbox_send`, `mailbox_recv`, `ask`, `join` | `max_requested_cap` (static `cap: N` literals or `"<dynamic>"`) |
| `time` | `now`, `monotonic`, `sleep` | — |
| `rand` | `fill`, `u64` | — |
| `ffi` | `extern_c`, `extern_rust` | `extern_c_symbols`, `rust_bridge` (+ SHA-256), `rust_crates` (versions & features), `c_libs` |

### 4.2 Whole-Bundle Inference Rules
For every bundle `B` in the resolved dependency graph, `bf audit`:
1. Computes `direct_effects(B)` across **all** functions, methods, and nested closures defined in `B` (whole-bundle analysis—not dead-code pruned, inspecting `effect fn` closures constructed inside pure functions and first-class references to stdlib effectful intrinsics so hidden backdoors in uncalled code always appear in the report), excluding effects originating solely inside imported dependencies.
   - **Pure Higher-Order Functions:** A function whose inferred effect row contains *only* caller-supplied effect variables `e` (e.g., `for_each_row(csv, cb)` with zero concrete effect tags) contributes `[]` to `direct_effects(B)` and reports as pure.
   - **Exported Pure C Functions:** Exporting a pure Blowfish function via `pub extern "C" fn` does **not** add `ffi`; only calling foreign `extern "C" { ... }` / `extern "rust" { ... }` imports records `ffi`.
2. Computes `transitive_effects(B) = direct_effects(B) ∪ ⋃_{C ∈ deps(B)} transitive_effects(C)`.
3. Records every concrete effectful stdlib/FFI **call site** (`effect`, `op`, statically known constant literal `target` or `"<dynamic>"`, enclosing `fn` name, and `file:line` location) in deterministic sorted order.
4. Prominently flags `ffi` (including Cargo `build.rs` / proc-macro build-time execution surfaces and `rust_bridge` SHA-256 hashes) and `proc` bundles in the report `summary`.

### 4.3 `bf audit` JSON Report Schema
`bf audit [path] [-o audit.json]` emits a deterministic JSON report (keys and arrays canonically sorted for clean `git diff`s):

```json
{
  "report_version": 1,
  "root": "acme/weather-cli@0.1.0",
  "summary": {
    "effects": ["io", "fs", "net", "time"],
    "pure_bundles": ["acme/json@0.4.0"],
    "ffi_bundles": [],
    "proc_bundles": []
  },
  "bundles": {
    "acme/weather-cli@0.1.0": {
      "kind": "app",
      "direct_effects": ["io", "fs"],
      "transitive_effects": ["io", "fs", "net", "time"],
      "capabilities": {
        "io": { "ops": ["stdout", "stderr"], "env_keys": [] },
        "fs": { "ops": ["write", "create"], "paths": ["./out/forecast.txt"] }
      },
      "sites": [
        { "effect": "io", "op": "stderr", "target": null, "fn": "main", "loc": "src/main.bf:9" },
        { "effect": "fs", "op": "write", "target": "./out/forecast.txt", "fn": "main", "loc": "src/main.bf:18" },
        { "effect": "io", "op": "stdout", "target": null, "fn": "main", "loc": "src/main.bf:19" }
      ],
      "dependencies": ["acme/weather-api@1.0.0"]
    },
    "acme/weather-api@1.0.0": {
      "kind": "lib",
      "direct_effects": [],
      "transitive_effects": ["net", "time"],
      "capabilities": {},
      "sites": [],
      "dependencies": ["acme/http-client@1.2.0", "acme/json@0.4.0"]
    },
    "acme/http-client@1.2.0": {
      "kind": "lib",
      "direct_effects": ["net", "time"],
      "transitive_effects": ["net", "time"],
      "capabilities": {
        "net": { "ops": ["dns", "connect"], "hosts": ["<dynamic>"] },
        "time": { "ops": ["now", "sleep"] }
      },
      "sites": [
        { "effect": "net", "op": "connect", "target": "<dynamic>", "fn": "send_request", "loc": "src/lib.bf:41" },
        { "effect": "time", "op": "now", "target": null, "fn": "send_request", "loc": "src/lib.bf:37" }
      ],
      "dependencies": []
    },
    "acme/json@0.4.0": {
      "kind": "lib",
      "direct_effects": [],
      "transitive_effects": [],
      "capabilities": {},
      "sites": [],
      "dependencies": []
    }
  }
}
```

The scanner visits all production source files, including unimported modules. For parsed source the type checker identifies ambiguous method receivers before pruning. Unresolved imports and foreign declaration syntax use the source tokens and import bindings. This can conservatively classify ambiguous method names. FFI reporting records declared crates, bridge and local library hashes, bundled build scripts and the possibility of build-time execution by dependencies. Auditing does not compile Rust code or run Cargo. `bf lock` separately resolves declared Rust crates using a temporary data-only Cargo manifest and records the lock text and digest when no bundled `ffi/Cargo.lock` exists.

### 4.4 Optional CI Capability Drift Gate (`bf audit --check`)
- Running `bf audit` alone **always succeeds (exit `0`)** and prints the JSON report (or writes it via `-o audit.json`), without ever blocking execution.
- Teams wanting automated supply-chain regression checks in CI can commit `audit.json` and run **`bf audit --check audit.json`**:
  - Compares the newly inferred per-bundle `direct_effects`, `transitive_effects`, `capabilities` (`ops`, `ffi` crates/`rust_bridge` hashes), and dependency graph against the baseline (ignoring harmless line-number shifts in `sites`).
  - Exits `0` if no capabilities changed or expanded; prints a structured capability diff and exits `1` if any bundle gained new effects, operations, or FFI inputs.

---

## 5. Rust FFI Cargo Bridge (`blowfish-ffi`)

Bundles importing foreign Rust code declare their Cargo build inputs in `bundle.json` under `"ffi"` (no downstream approval gates required; all FFI surfaces are automatically reported by `bf audit`):

```json
"ffi": {
  "rust_bridge": "ffi/bridge.rs",
  "rust_crates": {
    "flate2": { "version": "1.0.34", "features": ["zlib-rs"], "default_features": false }
  },
  "c_libs": []
}
```
1. **Synthesized Cargo Shim Crate:** During `bf build` / `bf run`, `bf` synthesizes an isolated Cargo shim crate in a temporary directory per resolved package from all `extern "rust"` blocks, optional `rust_bridge` files (each namespaced into `mod bf_bridge_<bundle_hash>` and imported via `extern "rust" from "bridge"` to prevent symbol collisions), and `rust_crates` entries. Every exported shim wraps its Rust call in `std::panic::catch_unwind`, routing Rust panics cleanly to `bf_rt_panic` (exit `101`).
2. **Deterministic Pinning (`ffi_lock`):** `bf lock` hashes every `rust_bridge` file and pins the resolved Cargo `Cargo.lock` digest under `"ffi_lock"` in `bundle.lock`, so `bf build --locked` can verify the pin and pass `--locked` to Cargo. The `--release` flag selects the optimized profile. Packed applications include their lockfile when present.
3. **AOT (`bf build`):** Compiles the shim crate as a `staticlib` (`.a` / `.lib`) and links it with Cranelift's `.o`/`.obj` and `libbf_rt` into a single native binary.
4. **JIT (`bf run` / `bf test`):** Compiles the shim crate as a `cdylib` (`.dll` / `.so` / `.dylib`), loads its symbols into `cranelift-jit`, and calls `__bf_ffi_init(&BF_RT_VTABLE)` to inject `bf_alloc_str`, `bf_alloc_bytes`, and `bf_rt_panic` function pointers (ensuring clean DLL linking on Windows as well as Linux/macOS) before invoking the program.

#### Native build requirements

Build the CLI in a Rust workspace with Cargo, a host linker and the platform C toolchain available. The link driver uses the workspace's `bf-rt` sources and cached Cargo dependencies at build time. Generated crates share a Cargo target directory under the system temporary directory (`blowfish-native`). Set `BF_CACHE_DIR` to override it. The resulting executable runs independently of Cargo and the compiler. External dynamic libraries must remain available to the system loader.

For `ffi.c_libs`, list system library names or bundle-relative static archives (`.lib` on MSVC, `.a` on Unix). A Rust import names a public free function at the crate root. Use `ffi.rust_bridge` for builders, custom error conversions or other APIs. String and byte inputs can borrow `&str` and `&[u8]` for the duration of a call. Mutable inputs use `&mut String` and `&mut Vec<u8>`. The adapter copies results into memory allocated by the calling runtime.

```powershell
bf build tests/sprint9/bridge --release --locked --emit=obj,clif -o demo.exe
bf build tests/sprint9/exports.bf --staticlib -o geometry.lib
rustc --edition 2024 tests/sprint9/host.rs -L native=. -o host.exe
```

A static-library host links the platform libraries required by the runtime (including `advapi32` and `bcrypt` on Windows) and calls `bf_rt_init()` before effectful exports. The initializer is idempotent.

---

## 6. Testing, IR Inspection & CLI (`bf`)

### 6.1 Testing (`bf test`, `std::testing` & RC/Leak Instrumentation)
Both `app` and `lib` bundles may include an optional `"test"` block in `bundle.json`:

```json
"test": {
  "dir": "tests",
  "dev_dependencies": {
    "acme/assert": { "source": { "registry": "default", "version": "^1.0.0" } }
  }
}
```
- **Test Discovery & Subprocess Isolation:** `bf test` compiles files under `test.dir` (default `"tests"`, matching `*_test.bf`) against the bundle's `pub` APIs and executes all top-level `fn test_*()` and `effect fn test_*()` functions. Normal test assertions return `[#Ok(()) | #Fail(Str)]` (composable with `?`). `bf test` isolates execution in worker subprocesses so a process-wide panic (`101`) in one test never prevents remaining tests from running.
- **Built-in `std::testing` Capabilities:**
  - `testing.assert(cond: Bool, msg?: Str) -> [#Ok(()) | #Fail(Str)]`
  - `testing.assert_eq(actual, expected) -> [#Ok(()) | #Fail(Str)]` / `testing.assert_ne(actual, expected)` (formatted with universal `to_str`)
  - `testing.fail(msg: Str) -> [#Fail(Str)]`
  - `testing.expect_exit(code: i32, f: effect fn()) -> [#Ok(()) | #Fail(Str)]` — executes `f` in an isolated subprocess and verifies exit `code` (e.g., `101` for `AliasedHandleError`, `AlreadyJoinedError`, `DeadlockError`, overflow, or explicit `panic`).
  - **Perceus RC & Heap Instrumentation (`bf test` / debug builds):**
    - `testing.rc_stats(f: effect fn()) -> { allocs: usize, frees: usize, live_bytes: usize, fbip_reuses: usize, sidecars_alloc: usize, sidecars_freed: usize }` — executes `f` and returns exact allocation, free, FBIP reuse, and `SideTableEntry` counters from `libbf_rt`.
    - `testing.assert_no_leaks(f: effect fn()) -> [#Ok(()) | #Fail(Str)]` — asserts `allocs == frees && sidecars_alloc == sidecars_freed && live_bytes == 0`.
- **Leak-Check & Machine Output Flags:** `bf test --check-leaks` automatically wraps every `test_*` function with leak verification; `bf test --json` emits structured test results (`name`, `status`, `duration_ms`, `rc_stats`) for CI and LLM feedback loops; `--nocapture` streams test stdout/stderr live.
- **Zero Production Leakage:** The `"test"` block, `tests/` files, and `dev_dependencies` are **completely stripped** from `bf build`, `bf run`, `bf audit`, and `bf pack`.

```blowfish
use std::testing

effect fn test_fbip_and_weak_cleanup() {
    let stats = testing.rc_stats(effect fn() {
        let mut v = Vec.with_capacity[Int](4)
        v.push(1)
        v.push(2)
    })
    testing.assert_eq(stats.live_bytes, 0)?
    testing.assert_eq(stats.allocs, stats.frees)?
    #Ok(())
}
```

### 6.2 Compiler IR Inspection (`bf dump` & `--emit`)
To debug Perceus RC placement, FBIP reuse, `Weak` sidecar lowering, `mark_shared`, and Cranelift codegen—and to support automated compiler golden/snapshot tests—`bf` provides first-class IR inspection:

- **`bf dump <stage> [path] [--locked] [--fn <glob>] [--pass <pass>] [--json] [-o <out>]`:**
  - `ast` — Parsed AST with source spans and attached `///` doc comments.
  - `hir` — Stage 3 monomorphized Typed HIR (showing inferred types, inferred effect rows, and resolved `interface`/UFCS dispatch targets).
  - `perceus` — Stage 4 Custom Perceus SSA Block-Parameter IR showing `owned`/`borrowed` parameter modes and explicit `dup`, `drop`, `is_unique`, `drop_reuse`, `alloc_reuse`, `alloc_reuse_array`, `weak_*`, and `mark_shared` instructions.
    - `--pass=pre-rc | post-borrow | post-rc | post-fbip` (default `post-fbip`) lets developers diff Perceus IR before and after each optimization pass!
  - `clif` — Stage 5 Cranelift IR (`--pass=pre-opt | post-opt`, default `post-opt`).
  - `asm` — Capstone disassembly of Cranelift's optimized native object code before linking. JSON includes the architecture, per-function assembly, machine code size in bytes and CLIF instruction count. `bf dump clif` uses the JIT layout to preserve snapshots. Neither inspection path loads a foreign library.
  - `--fn <glob>` filters output to matching function names (e.g., `bf dump perceus src/main.bf --fn set_active`).
  - `--json` emits machine-readable IR plus per-function RC/lowering stats (`dup_count`, `drop_count`, `fbip_reuse_count`, `weak_op_count`, `mark_shared_count`, `clif_inst_count`) for automated regression tests.
- **`--emit=<stages>` on `bf build` / `bf run`:** Writes the requested artifacts (e.g., `--emit=perceus,clif,asm`). Build outputs use the requested output stem. Run outputs use the input stem in the current directory, defaulting to `out` for `.`. Run assembly reflects JIT lowering.
- **Built-In IR Verifiers:** Both the custom **Perceus IR Verifier** (checking SSA dominance, block-parameter arity/types, RC balance / no use-after-drop, and valid `drop_reuse`/`alloc_reuse` pairing) and Cranelift's `verify_function` run automatically in `bf test`, `bf dump`, and debug builds.

### 6.3 CLI Commands

| Command | Behavior |
| :--- | :--- |
| `bf run [path\|.bfz] [--emit=...] [-- args...]` | Resolves graph → type/effect checks → compiles (reusing cache) → links (loading FFI `cdylib` if needed) → executes via **Cranelift JIT** |
| `bf build [path] [--staticlib] [--release] [--checked-overflow] [--strip-docs] [--emit=...] [--locked] [-o out]` | Resolves graph → compiles via `cranelift-object` + links `libbf_rt`, `mimalloc`, and FFI `staticlib` into a standalone native executable (or Rust/C-linkable `.a`/`.lib` exporting `bf_rt_init` with `--staticlib`) |
| `bf test [path] [--filter pat] [--check-leaks] [--json] [--nocapture] [--locked]` | Compiles & runs `test.dir` with `dev_dependencies`, RC/leak instrumentation, IR verification, and subprocess panic/exit isolation |
| `bf dump <ast\|hir\|perceus\|clif\|asm> [path] [--locked] [--fn glob] [--pass P] [--json] [-o out]` | Inspects verified intermediate compiler representations and per-function Perceus RC / Cranelift IR stats |
| `bf audit [path] [-o audit.json] [--check baseline.json] [--locked]` | Resolves graph without executing code, infers whole-bundle direct & transitive capabilities, emits deterministic JSON report (and optionally diffs against a committed baseline) |
| `bf lock [path]` | Resolves Blowfish + Cargo FFI dependencies and writes/updates deterministic `bundle.lock` |
| `bf pack [path] [--locked] [-o out.bfz]` | Validates manifest & source tree (stripping `tests/`), produces a reproducible `.bfz` archive and prints its SHA-256 hash |

### 6.4 Content-Addressed Build Cache
The cache defaults to `~/.blowfish/cache/`. Set `BF_CACHE_DIR` to choose another trusted local directory. Length-prefixed SHA-256 inputs include the compiler sources and manifests, dependency lock, target, profile and compiler flags.

- `objects/` stores native objects, descriptor metadata and listings. Keys also cover the host CPU features, source contents, monomorphized IR, optimization profile, overflow checks and doc stripping.
- `ffi/` stores a separate artifact per bridge, toolchain, generated ABI, Cargo pin, source tree, native archive and link mode. The driver skips reuse for unpinned Cargo dependencies.
- `effects/` stores direct summaries for each package and its resolved import mapping. Resolution checks lockfiles and recomputes transitive effects on every invocation. Only packages with empty transitive effects appear in `pure_bundles`.

The compiler publishes entries with an atomic rename and verifies a checksum before use. Missing or damaged entries are rebuilt. Live JIT pointers and worker handles remain process-local. The final executable is linked for each build.

---

## 7. Low-Level Runtime ABI & Lifecycle (`libbf_rt`)

### 7.1 Process Startup Lifecycle (`bf_rt_init`)
Every AOT executable, JIT session, and `--staticlib` host executes a minimal 2-step runtime bootstrap (`bf_rt_init`):
1. **Initialize Allocator & Hash Seed:** Initializes `mimalloc` and seeds the per-process SipHash-1-3 random key (for intra-process pure `hash`).
2. **Enter `bf_main`:** Invokes the compiled Blowfish entry point (passing CLI `args: Array[Str]` if `main` declares it).

### 7.2 Core Runtime C-ABI Hooks (`libbf_rt`)

| Runtime Symbol | Purpose |
| :--- | :--- |
| `bf_rt_init()` | Initializes `mimalloc` and per-process SipHash-1-3 seed (also exported for `--staticlib` hosts) |
| `bf_alloc_str(ptr, len)` / `bf_alloc_bytes(ptr, len)` | Allocates fresh `header = 1` Perceus `Str` / `Array[u8]` buffers for runtime & `blowfish-ffi` returns (exposed via `BfRtVtable` in JIT `cdylib` mode) |
| `bf_rt_array_reuse_prepare` / `bf_rt_array_write_reuse` / `bf_rt_boxed_array_reuse_prepare` / `bf_rt_boxed_array_write_reuse` | Linear FBIP reuse-token runtime hooks backing `drop_reuse` + `alloc_reuse_array` on `Array[T]` and heap-boxed `[T; N]` |
| `bf_rt_side_dup(obj)` / `bf_rt_side_drop(obj, drop_fields_fn)` | The field destructor returns the allocation size in bytes so the runtime can free and account for the payload. Slow-path biased strong RC hooks for objects with an attached `SideTableEntry` (`header < 0 && (header & 1) == 1`); `bf_rt_side_drop` drops fields and calls `mi_free(obj)` immediately when `strong_rc` reaches `0`, clears `side->obj_ptr = 0x0`, and releases the object's `+1` implicit weak ref (freeing `SideTableEntry` if `weak_rc` hits `0`) |
| `bf_rt_weak_new(obj)` / `bf_rt_weak_dup(w)` / `bf_rt_weak_drop(w)` / `bf_rt_weak_upgrade(w)` / `bf_rt_weak_is_alive(w)` | Separate Swift-style sidecar weak-pointer hooks: lazily allocates/attaches `SideTableEntry` with `+1` implicit object weak ref (CAS loop if already shared-immutable; zero-alloc bit-0 tag for `.rodata`), maintains biased `weak_rc` (freeing `SideTableEntry` race-free when `weak_rc == 0`), and atomically CAS-upgrades live shared referents |
| `bf_rt_conc_spawn(entry, code, env, cap, ret, out, fallible, lease, mailbox)` | Launches a worker through a C ABI adapter. The lease keeps type descriptors alive through detached execution and result destruction. |
| `bf_rt_mark_shared` | Traverses the concrete value graph before transfer and checks exclusive handle ownership. |
| `bf_rt_reply_new` | Creates the one-shot reply and waiter used to construct a request on the caller thread. |
| `bf_rt_conc_call` | Dispatches mailbox, join and reply operations using concrete input and output layouts. |
| `bf_rt_io_exit(code)` | Terminates the process with exit code `0..=99` (values outside `0..=99` trap with `InvalidExitCode`, exit `101`) |
| `bf_rt_rc_stats_snapshot(out_stats)` | Debug/test instrumentation hook returning `{ allocs, frees, live_bytes, fbip_reuses, sidecars_alloc, sidecars_freed }` for `std::testing::rc_stats` and `bf test --check-leaks` (compiled out with zero overhead in `--release` builds) |
| `bf_rt_panic(msg_ptr, msg_len)` | Prints a structured diagnostic and aborts the process fail-fast with exit code `101` |

*(Standard OS I/O, filesystem, networking, process spawning, clocks, and OS entropy calls in `libbf_rt` wrap the platform OS APIs directly and return clean Blowfish variant errors such as `#IoError(Str)`, `#NotFound`, `#OsPermissionDenied`, or `#Timeout`.)*

### 7.3 OS operations in the JIT

Use `use std::fs`, `use std::net`, `use std::proc`, `use std::time`, `use std::rand` or `use std::io`. The table gives the **payload of #Ok** for fallible operations. Each can also return `#IoError(Str)`. Missing keys, files or executable names can return `#NotFound`. Resource methods can return `#Closed`, and socket transfers, connects and accepts can return `#Timeout`. Direct values are marked explicitly.

| Call | Result | Behavior |
| --- | --- | --- |
| `io.read_line()`, `io.stdin()` | `Str` | Read one line and remove its line ending. EOF yields an empty string. |
| `io.print(text)`, `io.stdout(text)`, `io.eprint(text)`, `io.stderr(text)` | `Unit` | Write and flush without a newline. Existing `println` and `eprintln` return `Unit` directly. |
| `io.env_get(key)` | `Str` | Read a Unicode environment variable. |
| `fs.read_text(path)`, `fs.read_bytes(path)` | `Str`, `Array[u8]` | Read a whole file. Text must be UTF-8. |
| `fs.write_text(path, text)`, `fs.append_text(path, text)`, `fs.write_bytes(path, bytes)` | `Unit` | Create or write a file. |
| `fs.mkdir(path)`, `fs.rename(from, to)`, `fs.delete(path)` | `Unit` | Make directories including parents, move a path, remove a file or empty directory. |
| `fs.list(path)`, `fs.stat(path)`, `fs.exists(path)` | `Array[Str]`, `u64`, direct `Bool` | Sorted entry names, byte length, existence. |
| `fs.open(path)`, `fs.create(path)` | `File` | Open for reading, or truncate and open for reading and writing. |
| `net.dns(host)`, `net.connect(addr)`, `net.tcp_bind(addr)`, `net.udp_bind(addr)` | `Array[Str]`, `TcpStream`, `TcpListener`, `UdpSocket` | Addresses include a port, for example `"127.0.0.1:0"` for an ephemeral local port. |
| `listener.accept()`, `socket.local_addr()` | `TcpStream`, `Str` | Accept one connection or query the current local endpoint. |
| `file.read(limit)`, `stream.read(limit)`, `file.write(bytes)`, `stream.write(bytes)` | `Array[u8]`, `Unit` for writes | A read consumes up to `limit: usize` bytes. Writes send the entire `Array[u8]`. |
| `udp.send_to(addr, bytes)`, `udp.recv_from(limit)` | `usize`, `Array[u8]` | Sent byte count or one datagram payload. The sender address is discarded. |
| `socket.set_read_timeout(ms)` | `Unit` | Set a read deadline in milliseconds for TCP streams and UDP sockets. |
| `proc.spawn(cmd, args)`, `child.wait()`, `child.kill()` | `ChildProcess`, `Int`, `Unit` | Pass optional `Array[Str]` as individual arguments. Wait returns the process exit code or -1 if unavailable. |
| `handle.close()` | `Unit` | Close for all local aliases. Dropping the final handle releases it automatically. |
| `time.now()`, `time.monotonic()`, `time.sleep(ms)` | direct `u64`, `u64`, `Unit` | Milliseconds since Unix epoch or first monotonic reading. Sleep takes `u64` milliseconds. |
| `rand.u64()`, `rand.fill(len)` | direct `u64`, fallible `Array[u8]` | OS entropy. `len` is a `usize`. Failure to obtain a direct random word traps. |

```blowfish
use std::fs
use std::io

effect fn main(args: Array[Str]) {
    let text = fs.read_text(args[0])?
    io.println(text)
    #Ok(())
}
```

Run with `bf run example.bf -- README.md`. Only arguments following `--` are passed to the program. The trampoline creates an owned `Array[Str]` and releases it after a borrowed call. An owned parameter transfers this responsibility to the compiled function.

### 7.4 Standard Process Exit Codes

| Exit Code | Meaning |
| :--- | :--- |
| `0` | Normal completion (or explicit `io.exit(0)`) |
| `1`–`99` | Application-returned exit code (`main() -> i32 \| Int`, unmatched error variant in `main() -> [#Ok(()) \| ..]` → `1`, or `io.exit(code)`) |
| `101` | Unrecoverable runtime panic (`panic(msg)`, `AliasedHandleError`, `AlreadyJoinedError`, `DeadlockError`, `InvalidExitCode`, Rust FFI panic via `catch_unwind`, bounds/overflow/div-by-zero trap) |

---

## 8. Formal `bundle.json` Schema Summary

| Key | Applies To | Required | Type / Values |
| :--- | :--- | :--- | :--- |
| `schema_version` | `app`, `lib` | Yes | Integer (`1`) |
| `name` | `app`, `lib` | Yes | Scoped string `"<scope>/<name>"` (2–64 chars per segment, starting with lowercase ASCII letter, containing `a-z`, `0-9`, `-`; excludes Windows reserved device names `con`, `prn`, `aux`, `nul`, `com1`–`com9`, `lpt1`–`lpt9`) |
| `version` | `app`, `lib` | Yes | SemVer string (`"MAJOR.MINOR.PATCH"`) |
| `kind` | `app`, `lib` | Yes | `"app"` \| `"lib"` |
| `main` | `app` | Yes (`app`) | Relative path to entry `.bf` file (e.g., `"src/main.bf"`) |
| `root` | `lib` | No (`lib`) | Root library module path (default `"src/lib.bf"`) |
| `ffi` | `app`, `lib` | No | `{ rust_bridge?, rust_crates?, c_libs? }` (FFI build/link configuration) |
| `dependencies` | `app`, `lib` | No | Map `"<scope>/<name>" -> { source, alias? }` |
| `registries` | `app`, `lib` | No | Map `"<name>" -> "<github-sparse-index-url>"` |
| `test` | `app`, `lib` | No | `{ dir?, dev_dependencies? }` |

---

## 9. End-to-End Example

**`acme/weather-cli/bundle.json`:**
```json
{
  "schema_version": 1,
  "name": "acme/weather-cli",
  "version": "0.1.0",
  "kind": "app",
  "main": "src/main.bf",
  "dependencies": {
    "acme/weather-api": { "source": { "registry": "default", "version": "^1.0.0" } }
  }
}
```

**`src/main.bf`:**
```blowfish
use std::io
use std::fs
use weather_api::fetch_forecast

effect fn main() {
    let forecast = match fetch_forecast("Warsaw") {
        #Ok(text) => text
        #Err(msg) => {
            io.eprintln("Request failed: {msg}")
            return ()
        }
    }

    match fs.write_text("./out/forecast.txt", forecast) {
        #Ok(())       => io.println("Saved forecast to ./out/forecast.txt")
        #IoError(err) => io.eprintln("Write error: {err}")
    }
}
```

The [Sprint 10 harness](crates/bf-cli/tests/sprint10_harness.rs) sets up a temporary sparse registry and loopback HTTP server for this example. Run `cargo test -p bf-cli --test sprint10_harness weather` to exercise the full graph offline after fetching compiler dependencies.

Running `bf audit -o audit.json` inspects `acme/weather-cli`, `acme/weather-api`, `acme/http-client`, and `acme/json` directly from source and emits the JSON capability report shown in Section 4.3. Running `bf audit --check audit.json` in CI verifies that dependency upgrades have not introduced unexpected capabilities.

---

## Spec Iteration Tracker

- [x] **Round 1:** Bundle packaging (`app` vs `lib`, `bundle.json`, source-only `.bfz`), distribution channels (`path`, `.bfz`, GitHub sparse index, deterministic `bundle.lock`), 8-effect taxonomy (`io`, `fs`, `net`, `proc`, `time`, `rand`, `conc`, `ffi`), single-tool `bf` CLI.
- [x] **Rounds 2–5:** Diamond dependency resolution, SemVer major-version coexistence, `bf test` + subprocess isolation + `std::testing::expect_exit`, `bundle.json`-driven `blowfish-ffi` Cargo bridge + `rust_bridge` + `catch_unwind`, explicit `main(args: Vec[Str])`, whole-bundle `DirectEffects` with pure effect-polymorphic HOFs, and standard exit codes.
- [x] **Rounds 6–8:** Removed channels, fibers, `RawBuf`, affine types; synced bounded-mailbox CoW message passing (`Thread[Msg, Ret]`, `Inbox[Msg]`, `Reply[R]`), Windows JIT `cdylib` `BfRtVtable`, `dev_bundles` in `bundle.lock`, and Swift-style sidecar weak-pointer `libbf_rt` hooks (`bf_rt_side_*`, `bf_rt_weak_*`).
- [x] **Round 9 (Audit-Only Capability Reporting):** Replaced upfront `bundle.json` capability restrictions (`effects`, `allow_effects`, `$caller`, `profiles`, `on_violation`, `BundleId` injection, `.rodata` `POLICY_TABLE`, `FS_ROOT_HANDLES`, `#PermissionDenied`/`#QuotaExceeded`, exit codes `102`/`103`) with **automatic, source-verified `bf audit` JSON capability reporting** (per-bundle direct & transitive effects, exact stdlib `ops`, static literal targets/`<dynamic>`, call sites, and FFI/process surfaces) plus optional CI drift checking (`bf audit --check <baseline.json>` and `bundle.lock` `inferred_effects`).
- [x] **Round 10 (IR Inspection & Testing Capabilities):** Added first-class compiler IR inspection (`bf dump <ast|hir|perceus|clif|asm> [--fn glob] [--pass P] [--json]` and `--emit`), built-in Perceus IR & Cranelift IR verifiers, expanded `std::testing` (`assert`, `assert_eq`, `assert_ne`, `fail`, `expect_exit`, `rc_stats`, `assert_no_leaks`), `bf test --check-leaks --json --nocapture`, and `bf_rt_rc_stats_snapshot` debug/test instrumentation hook.
