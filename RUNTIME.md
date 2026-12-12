# Blowfish Runtime Specification

> **Status:** v1.0 Draft — Simplified & Hardened Specification (Round 8)
> **Related:** [LANGUAGE.md](./LANGUAGE.md)
> **Implementation Language:** Rust
> **Backend:** Custom Perceus IR → Cranelift (JIT & AOT)

---

## 1. Runtime Philosophy & Architecture Overview

The Blowfish Runtime is a single integrated toolchain and execution environment (`bf`) that **resolves, audits, compiles, links, and runs** Blowfish **bundles**. It extends Blowfish's compile-time inferred effect system ([LANGUAGE.md §5](./LANGUAGE.md)) into a **capability-enforced security model**:

1. **Everything Is a Bundle:** Applications (`app`) and libraries (`lib`) share one uniform package unit described by `bundle.json` and distributed as auditable source bundles. `bundle.json` is the **sole source of truth** for permissions—there are no runtime CLI `--allow-*` privilege escalation flags.
2. **Two-Layer Effect Enforcement:**
   - **Compile-Time Static Audit (Strict Match + Transitive Ceiling):** Compiler-inferred effect rows (`<io, fs, net, proc, time, rand, conc, ffi>`) are matched against each bundle's `bundle.json` and its downstream consumers' **strict-match** `allow_effects` declarations (covering both direct and transitive subtrees) before any code executes.
   - **In-Process Per-Bundle Capability Guard (Fine-Grained):** The compiler injects a static `BundleId` (identifying a specific `(Bundle, BoundPolicy)` instance) at every effectful standard-library call site. At runtime, Blowfish stdlib validates dynamic arguments (paths, DNS/hosts/ports, thread quotas, spawned processes) against an immutable `.rodata` policy table indexed by `BundleId`.
3. **Zero Ambient Authority & Deny-by-Default:** An omitted effect in `bundle.json` is **forbidden**. Foreign code (`ffi`) is **denied by default** and requires explicit opt-in from both the declaring bundle and every downstream importer up to the root `app`.
4. **Caller-Parameterized Generic Libraries (`$caller`):** Generic libraries (e.g., HTTP clients, config loaders) can declare `$caller` capability slots that downstream importers bind to concrete hosts, directories, or commands—preserving strict-match auditing and per-consumer sandboxing even across diamond dependencies.
5. **Reproducible & Source-Auditable:** Bundles are distributed as source (folders, `.bfz` zip archives, or GitHub sparse index releases) pinned by a deterministic `bundle.lock` (SHA-256 verified), enabling full cross-bundle monomorphization and direct source-level effect verification.

```text
  bundle.json + bundle.lock + src/**/*.bf
                     │
                     ▼
  [1. Resolver & Integrity Check]       (path / .bfz zip / GitHub sparse index + SHA-256)
                     │
                     ▼
  [2. Type & Effect Inference]          (Infer exact effect rows per function & per bundle)
                     │
                     ▼
  [3. Static Policy Auditor]            (Resolve $caller slots; check self-consistency;
                     │                   verify strict-match & transitive ceiling; gate `ffi`)
                     ▼
  [4. Monomorphize & BundleId Inject]   (Assign BundleId per (Bundle, PolicyHash) instance;
                     │                   stamp lexical BundleId on effectful stdlib calls;
                     │                   emit immutable .rodata POLICY_TABLE)
                     ▼
  [5. Perceus IR → Cranelift]           (Content-addressed cache; JIT for `bf run` or
                     │                   AOT standalone executable for `bf build`)
                     ▼
  [6. Execution with Per-Bundle Guard]  (Runtime checks POLICY_TABLE[BundleId] on every
                                         fs/net/io/proc/conc/time/rand syscall; returns
                                         #PermissionDenied/#QuotaExceeded or panics per policy)
```

---

## 2. Bundles & Packaging

### 2.1 Bundle Kinds (`app` vs `lib`)
Every Blowfish project is a **bundle** defined by a root `bundle.json` manifest:
- **`app` bundle:** An executable bundle with an explicit `main` entry file (`fn main()`, `effect fn main()`, or `(effect) fn main(args: Vec[Str])`, returning `Unit`, `i32`/`Int` exit code `0..=99`, or `[#Ok(()) | ..]`—there is **no ambient `io.args()`** so libraries never see sensitive CLI flags unless `main` passes them). An `app` cannot be imported as a library dependency by another bundle, and **cannot contain unbound `"$caller"` capability slots**.
- **`lib` bundle:** A reusable library bundle exporting its public module tree (rooted at `src/lib.bf` or explicit `src/` modules). Libraries cannot define a runnable `main` entry point and may use `"$caller"` slots for generic caller-bound capabilities.

### 2.2 Standard Bundle Layout
```text
my-bundle/
├── bundle.json          # Bundle manifest, effect policy, and dependency policies
├── bundle.lock          # Deterministic lockfile (generated/verified by `bf`)
└── src/
    ├── main.bf          # Required if kind == "app" (or path specified in "main")
    ├── lib.bf           # Root module if kind == "lib"
    └── net/
        └── client.bf    # Module `net::client` (File = Module)
```

### 2.3 Source-Only Distribution & `.bfz` Archive Format
Bundles are distributed as **source packages** (no opaque precompiled bytecode):
- **Cross-platform portability:** A single archive builds natively on Windows, Linux, and macOS via Cranelift.
- **Cross-bundle monomorphization:** Row-polymorphic records/variants, const-generic arrays `[T; N]`, policy-specialized `$caller` instances, and Perceus RC borrow inference specialize seamlessly across bundle boundaries.
- **Trustworthy auditing:** The runtime always infers effects directly from `.bf` source rather than trusting self-reported binary metadata.

A zipped bundle (`.bfz`, standard ZIP with Deflate/Zstd compression) contains `bundle.json`, `src/**/*.bf`, and optional license/README files. Non-source binaries or executables inside a `.bfz` are rejected unless explicitly declared under an audited `ffi` asset rule.

### 2.4 `bundle.json` Schema Overview

**App Bundle Example:**
```json
{
  "schema_version": 1,
  "name": "acme/log-shipper",
  "version": "0.1.0",
  "kind": "app",
  "main": "src/main.bf",
  "policy": {
    "on_violation": "error"
  },
  "effects": {
    "io": { "stdin": false, "stdout": true, "stderr": true, "env": ["LOG_LEVEL"] },
    "fs": {
      "rules": [
        { "path": "./logs", "ops": ["read", "list"] },
        { "path": "/var/spool/shipper", "ops": ["read", "write", "create"] }
      ]
    },
    "net": {
      "dns": ["ingest.acme.internal"],
      "connect": [
        { "host": "ingest.acme.internal", "ports": [443], "proto": ["tcp"] }
      ],
      "bind": []
    },
    "conc": {
      "max_threads": 4,
      "max_mailbox_len": 256
    },
    "time": true
  },
  "dependencies": {
    "acme/http-client": {
      "source": { "registry": "default", "version": "^1.2.0" },
      "on_violation": "panic",
      "allow_effects": {
        "net": {
          "dns": ["ingest.acme.internal"],
          "connect": [
            { "host": "ingest.acme.internal", "ports": [443], "proto": ["tcp"] }
          ],
          "bind": []
        },
        "time": true
      }
    },
    "acme/json-parser": {
      "source": { "path": "../json-parser" },
      "allow_effects": {}
    }
  }
}
```

**Generic Library Bundle Example (Caller-Parameterized `$caller`):**
```json
{
  "schema_version": 1,
  "name": "acme/http-client",
  "version": "1.2.0",
  "kind": "lib",
  "root": "src/lib.bf",
  "effects": {
    "net": {
      "dns": "$caller",
      "connect": "$caller",
      "bind": []
    },
    "time": true
  },
  "dependencies": {
    "acme/url": {
      "source": { "registry": "default", "version": "^0.3.0" },
      "allow_effects": {}
    }
  }
}
```

**Pure Library Bundle Example:**
```json
{
  "schema_version": 1,
  "name": "acme/json-parser",
  "version": "0.4.0",
  "kind": "lib",
  "root": "src/lib.bf",
  "effects": {},
  "dependencies": {}
}
```
An empty `"effects": {}` asserts that the library is **100% pure** (`<>`). If any function inside `acme/json-parser` calls an `effect fn`, compilation/audit fails immediately.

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
  - SemVer-compatible requirements for the same bundle (`^1.2.0` and `^1.4.0`) unify to a single highest compatible version (`1.4.x`).
  - SemVer-incompatible major versions (e.g., `acme/json@^1.0` and `acme/json@^2.0`) **coexist privately** as separate bundle instances with distinct `BundleId`s and **distinct nominal type identities** (passing a `v1` nominal type into a `v2` API is a compile-time nominal mismatch error). Each version instance remains bound by its respective importer's transitive ceiling.
- **Acyclic Dependency Graph:** Cyclic bundle dependencies (`A -> B -> A`) are rejected with a hard resolver error (`E_DEP_CYCLE`).

### 3.2 Zipped Package (`.bfz` / `.zip`)
Used for vendored, offline, or direct-release bundles:
```json
"source": {
  "zip": "./vendor/http-client-1.2.0.bfz",
  "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
}
```
*(Remote `https://...` `.bfz` URLs also require an explicit `sha256` or lockfile pin.)*

### 3.3 GitHub Sparse Index
Decentralized package discovery hosted on GitHub (similar to Cargo's sparse HTTP index protocol). Instead of cloning a monolithic index repository, `bf` fetches a single JSON file per bundle name over HTTPS (e.g., `https://raw.githubusercontent.com/<org>/<index-repo>/main/index/<scope>/<name>.json`):

```json
{
  "name": "acme/http-client",
  "repository": "https://github.com/acme/http-client",
  "versions": {
    "1.2.0": {
      "url": "https://github.com/acme/http-client/releases/download/v1.2.0/http-client-1.2.0.bfz",
      "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
      "declared_effects": ["net($caller)", "time"],
      "dependencies": {
        "acme/url": "^0.3.0"
      },
      "yanked": false
    }
  }
}
```
- **Pre-Download Effect Preview:** `declared_effects` lists the bundle's own `DirectEffects` (transitive effects are audited recursively through `dependencies`), letting `bf audit` warn about unexpected effect tags before downloading archives; after download, the compiler **always re-verifies** against actual inferred source effects.
- **Custom / Private Indexes:** Additional GitHub sparse indexes can be configured in `bundle.json` (or user config `~/.blowfish/config.json`) under `"registries"`.

### 3.4 Deterministic Lockfile (`bundle.lock`)
Every `app` bundle maintains a `bundle.lock` (checked into version control) that pins exact resolved versions, download URLs/paths, archive SHA-256 hashes, and verified effect fingerprints:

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
  }
}
```
Running `bf build --locked` or `bf audit --locked` fails if `bundle.lock` is stale or any archive hash or inferred `DirectEffects` set (`inferred_effects`) differs (full transitive `Subtree` effects are computed and verified across the locked `dependencies` graph). Test-only `dev_dependencies` are pinned in a separate `"dev_bundles"` object in `bundle.lock`—verified by `bf test --locked` and ignored by `bf build --locked` / `bf audit --locked`. Local `path` dependencies omit `"sha256"` in `bundle.lock` (recording `"path"` and `"inferred_effects"` only) so active monorepo edits do not constantly invalidate `--locked` unless their inferred effect set changes.

---

## 4. Effect Catalog & Restriction Policy Schema

The runtime aligns 1:1 with Blowfish's 8 built-in effect tags ([LANGUAGE.md §5.2](./LANGUAGE.md)):

| Effect Tag | Scope | `$caller` Supported? | Default if Omitted |
| :--- | :--- | :--- | :--- |
| `io` | Process stdio (`stdin`, `stdout`, `stderr`), process `exit`, & environment variables | `env` | Denied |
| `fs` | Filesystem directories and file operations | `rules` | Denied |
| `net` | DNS resolution, outbound connections (`connect`), inbound sockets (`bind`) | `dns`, `connect`, `bind` | Denied |
| `proc` | Spawning child OS processes and configuring `stdin`/`stdout`/`stderr` | `allow` | Denied |
| `conc` | OS threads & bounded-mailbox message passing (`spawn`, `try_spawn`, `Thread`, `Inbox`, `Reply`) | `max_threads`, `max_mailbox_len` | Denied |
| `time` | Wall-clock time, monotonic clocks, sleep/timers | No (boolean) | Denied |
| `rand` | OS cryptographic/non-deterministic entropy | No (boolean) | Denied |
| `ffi` | `extern "C"` and `extern "rust"` foreign calls | No (must be concrete & explicit) | **Denied (explicit opt-in required)** |

### 4.1 `io` — Standard I/O, Process Exit & Environment Variables
```json
"io": {
  "stdin": false,
  "stdout": true,
  "stderr": true,
  "exit": false,
  "env": ["APP_ENV", "PORT"]
}
```
- `stdin`, `stdout`, `stderr`, `exit`: booleans (default `false`). Checked **statically at audit time** against stdlib intrinsics (`io.println` requires `stdout: true`, `io.eprintln` requires `stderr: true`, `io.read_line` requires `stdin: true`, and `io.exit(code)` requires `exit: true`; violations fail static audit with `E_IO_STREAM_DENIED`). Because `exit` defaults to `false`, untrusted libraries with `stdout: true` can never abruptly terminate the host `app` process.
- `env`: explicit allowlist of readable environment variable names (`[]` by default, or `"$caller"` in a `lib`), enforced dynamically on `io.env_get(key)`. *(CLI arguments from `bf run -- args...` are passed explicitly to `app`'s `main(args: Vec[Str])`—never exposed via ambient `io.args()`.)*

### 4.2 `fs` — Filesystem Access
```json
"fs": {
  "rules": [
    { "path": "./data", "ops": ["read", "list"] },
    { "path": "./cache", "ops": ["read", "write", "create", "delete", "mkdir"] },
    { "path": "/etc/ssl/certs", "ops": ["read"] }
  ]
}
```
- **Path Resolution, Explicit `kind` & Cross-Platform Normalization:**
  - Each `fs.rules` entry may specify `"kind": "dir" | "file"` (default `"dir"`), explicitly distinguishing directory subtree rules from single-file rules even when the target does not exist yet at compile time or startup.
  - All rule paths in `bundle.json` use normalized POSIX `/` separators. At audit and runtime, paths containing NUL bytes, Windows extended prefixes (`\\?\`), UNC network paths (`\\server\share`), drive-relative paths (`C:foo`), NTFS Alternate Data Streams (`file:stream`), `..` traversal components, Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`9`, `LPT1`–`9`, with or without extensions), or trailing spaces/dots in path components are rejected. Runtime `\` separators are rejected (use POSIX `/`; case-insensitive containment matching is applied on Windows/macOS).
  - Relative paths (e.g., `./data`, `config/app.json`) resolve **relative to the process current working directory (CWD)** captured at runtime startup. Leading `..` segments escaping above `.` are rejected in manifest relative rules.
  - Absolute paths (e.g., `/etc/ssl/certs`, `C:/ProgramData/acme`) are permitted when explicitly listed.
  - **Optional Rules (`"optional": true`):** A read-only rule may set `"optional": true` (default `false`) when the target file/directory might not exist on all machines—preventing startup exit `103` and returning `#NotFound` at runtime instead.
- **TOCTOU-Safe Capability Traversal, Single-File Rules & Symlink Protection:** Rather than validating a string path and separately calling `open(path)` (which is vulnerable to symlink TOCTOU races), the runtime opens pre-validated directory handles for each allowed rule root at startup into runtime `FS_ROOT_HANDLES` and performs capability-based relative traversal (`openat` + `O_NOFOLLOW` component-by-component on Unix, matching `cap-std`; handle-verified `GetFinalPathNameByHandleW` on Windows). For **single-file rules** (`"kind": "file"`, e.g., `{ "path": "config/app.json", "kind": "file", "ops": ["read"] }`), startup anchors on the **parent directory handle** plus the exact leaf filename (`O_NOFOLLOW`), never allowing subtree traversal under it. Directory rule roots themselves cannot be deleted or renamed via `fs.delete`/`fs.rename` (only descendants inside them may be modified). Any symlink escaping outside an allowed rule root is denied, and creating symlinks or hardlinks is unconditionally disallowed in `std::fs`.
- **Operations (`ops`):** `"read"`, `"write"`, `"append"`, `"create"`, `"delete"`, `"list"`, `"mkdir"`, `"stat"`. Atomic `fs.rename(src, dst)` requires `"delete"` on `src` and `"create"` + `"write"` on `dst`.
- **Generic Library Slot:** A `lib` may write `"fs": { "rules": "$caller" }` (or constrain ops via `{ "path": "$caller", "ops": ["read"] }` so the caller chooses the directory while the library is statically limited to read-only access).

### 4.3 `net` — Networking & DNS
```json
"net": {
  "dns": ["api.example.com", "cdn.example.com"],
  "connect": [
    { "host": "api.example.com", "ports": [443], "proto": ["tcp"] },
    { "cidr": "10.0.0.0/8", "ports": [5432], "proto": ["tcp"] }
  ],
  "bind": [
    { "addr": "127.0.0.1", "ports": [8080, 8443], "proto": ["tcp"] }
  ]
}
```
- **`dns` (Explicit Allowlist):** Only hostnames explicitly listed in `dns` (or bound via `"$caller"`) may be resolved via OS DNS—both explicit `net.resolve` calls and hostname-based `net.connect(host, ...)` calls require `host` to match `dns` as well as `connect`. Hostname matching normalizes case-insensitive ASCII (punycode for IDN) with any trailing `.` stripped. Wildcards are restricted to **single-label** subdomain prefixes per RFC 6125 (`*.example.com` matches `api.example.com`, never `a.b.example.com` or apex `example.com`).
- **`connect` vs `bind` Separation, Ephemeral Ports & UDP:** Outbound client connections (`connect`) and inbound listening sockets (`bind`) are strictly separated so a client library cannot silently open a listening server port, and a server cannot phone home. `"addr"` in `bind` is an exact `/32` (IPv4) or `/128` (IPv6) address match (`0.0.0.0` does not cover `127.0.0.1` unless explicit `cidr: "0.0.0.0/0"` is used). Including port `0` in `bind` (`"ports": [0]`) permits OS-assigned ephemeral ports (useful for local servers and tests). For connectionless UDP (`"proto": ["udp"]`), every `send_to(addr, port, bytes)` datagram is validated against `net.connect`.
- **DNS Rebinding, IPv4-Mapped IPv6 & Private-IP SSRF Guard:** When connecting by hostname, the runtime requires `host` to match `dns` and a matching `host` rule in `connect` (connecting by raw IP literal skips `dns` and matches `cidr` rules directly), resolves DNS **once**, normalizes IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`), validates the resolved IP, and connects directly to that validated IP (never double-resolving). Hostname-based `connect` rules default `"deny_private_ips": true`—blocking loopback (`127.0.0.0/8`, `::1`), unspecified (`0.0.0.0/8`, `::/128`), RFC1918 private networks, IPv6 ULA (`fc00::/7`), CGNAT (`100.64.0.0/10`), NAT64 (`64:ff9b::/96`), link-local/cloud metadata (`169.254.0.0/16`, `fe80::/10`), and multicast/broadcast (`224.0.0.0/4`, `ff00::/8`, `255.255.255.255/32`) unless explicitly permitted by a matching `cidr`/`addr` rule or `"deny_private_ips": false` (`"localhost"` with `"deny_private_ips": false` covers both `127.0.0.1` and `::1`).

### 4.4 `conc` — OS Threads & Bounded Mailboxes
```json
"conc": {
  "max_threads": 4,
  "max_mailbox_len": 256
}
```
- `max_threads`: maximum concurrent OS threads created via `spawn` / `try_spawn` attributed to this bundle instance (or `"$caller"` in a `lib`). Setting `"max_threads": 0` forbids spawning new threads while still permitting message-passing operations (`send`, `ask`, `reply.send`) on caller-supplied `Thread`/`Reply` handles.
- `max_mailbox_len`: optional upper bound on the bounded mailbox capacity `cap` requested by `spawn(inbox, cap: N)` / `try_spawn(inbox, cap: N)` (defaults to `1024`, or `0` when `max_threads == 0`; may also be `"$caller"`).
- **Cycle-Free Mailboxes & Self-Deadlock Guard:** Because `Inbox[Msg]` is compile-time thread-confined and mailboxes close and drain immediately on thread exit, mailbox reference cycles are impossible. Self-`join` and self-`ask` trap immediately with `DeadlockError` (exit `101`); use `try_send`, `ask_timeout`, and `recv_timeout` for bounded waits.

### 4.5 `proc` — Spawning Child Processes
```json
"proc": {
  "allow": [
    {
      "cmd": "git",
      "stdin": "null",
      "stdout": "pipe",
      "stderr": "inherit"
    },
    {
      "cmd": "/usr/bin/ffmpeg",
      "stdin": "pipe",
      "stdout": "pipe",
      "stderr": "pipe"
    }
  ]
}
```
- `cmd`: exact executable name (resolved via `PATH`) or explicit absolute path. Shell invocation (`sh -c`, `cmd /C`) is never implicitly enabled. On Windows, `PATH` resolution explicitly **excludes the current working directory (CWD)** (unlike default `CreateProcess`) to prevent CWD executable hijacking.
- `stdin` / `stdout` / `stderr`: each stream must be explicitly set to `"null"` (discarded / `/dev/null`), `"pipe"` (captured by parent Blowfish code), or `"inherit"` (attached to parent process stdio; requires matching `io` permission).
- **Cleared Environment & OS-Boundary Escape Warning:** Spawned child processes **always start with a cleared environment (`env_clear`)** unless specific variables are explicitly forwarded in the spawn call *and* listed in the bundle's `io.env` allowlist—preventing silent leakage of parent secrets. Because child OS processes execute outside Blowfish's in-process capability guard, `bf audit` prominently flags `proc` bundles alongside `ffi` bundles as OS-boundary escape surfaces.

### 4.6 `time` and `rand`
```json
"time": true,
"rand": true
```
Boolean toggles (omitted = `false`).

### 4.7 `ffi` — Foreign Function Interface & Cargo Bridge (Deny by Default)
Because native C/Rust code called through `extern "C"` or `extern "rust"` executes outside Blowfish's in-process capability guard and can issue arbitrary OS syscalls, **`ffi` is denied by default** and **never supports `$caller`**:

```json
"ffi": {
  "allow": true,
  "extern_c": false,
  "rust_bridge": "ffi/bridge.rs",
  "rust_crates": {
    "flate2": { "version": "1.0.34", "features": ["zlib-rs"], "default_features": false }
  },
  "c_libs": []
}
```
- **Declaring Bundle:** Any bundle **importing** foreign functions via `extern "C" { ... }` or `extern "rust" { ... }` blocks **must** declare `"ffi": { "allow": true, ... }` in its own `bundle.json`, specifying exact Cargo crate versions/features under `rust_crates`, an optional audited Rust glue file under `rust_bridge` (for crates whose APIs use builders/traits/structs rather than flat free functions, compiled into the synthesized bridge crate and hashed into `bundle.lock`), and any native C libraries under `c_libs`. *(Exporting a pure Blowfish function via `pub extern "C" fn` does not escape the sandbox and does not require `ffi` opt-in.)*
- **Downstream Approval:** Every downstream bundle in the import chain up to the root `app` **must** explicitly approve `extern_c`, `rust_bridge` (boolean, default `false`), `c_libs`, and `rust_crates` (either as a crate-name allowlist `["flate2"]` or pinned version constraints `{"flate2": "^1.0"}`) in its `allow_effects.ffi`. `bf audit` prominently flags custom `rust_bridge` source files alongside `extern_c`, and `bf lock` hashes every `rust_bridge` file into `bundle.lock`'s `"ffi_lock"`.
- **Synthesized Cargo Bridge & Caching (`blowfish-ffi`):**
  1. Blowfish bundles using `extern "rust"` do **not** ship separate `Cargo.toml` files. During `bf build` / `bf run`, `bf` synthesizes an isolated Cargo shim crate in `~/.blowfish/cache/ffi/<ffi_hash>/` from all audited `extern "rust"` blocks, optional `rust_bridge` source files (each namespaced into `mod bf_bridge_<bundle_hash>` and imported via `extern "rust" from "bridge"` to prevent cross-bundle symbol collisions), and `rust_crates` entries, wrapping every exported shim in `std::panic::catch_unwind` (routing Rust panics cleanly to `bf_rt_panic`, exit `101`). Because Cargo `build.rs` scripts and proc-macros execute at **compile time** before runtime sandboxing starts, `bf audit` prominently warns about all `ffi` crates before `bf build`/`bf run` ever invokes `cargo`.
  2. `bf lock` pins the exact resolved Cargo dependency versions and generated `Cargo.lock` SHA-256 digest inside `bundle.lock` (under `"ffi_lock"`), so `bf build --locked` runs `cargo build --release --locked` reproducibly.
  3. **AOT (`bf build`):** Compiles the shim crate as a `staticlib` (`.a` / `.lib`) and links it with Cranelift's `.o`/`.obj` and `libbf_rt` into a single native binary.
  4. **JIT (`bf run` / `bf test`):** Compiles the shim crate as a `cdylib` (`.dll` / `.so` / `.dylib`), loads its symbols into `cranelift-jit`, and calls `__bf_ffi_init(&BF_RT_VTABLE)` to inject `bf_alloc_str`, `bf_alloc_bytes`, and `bf_rt_panic` function pointers (ensuring clean DLL linking on Windows as well as Linux/macOS) before invoking `bf_main`.

---

## 5. Static Effect Audit, `$caller` Binding & Transitive Ceiling

Before compiling or executing a bundle graph, `bf audit` (automatically invoked by `bf run` and `bf build`) performs three mandatory static phases:

### 5.1 Phase 1 — Self-Consistency (Inferred Effects vs Own `bundle.json`)
For every bundle `B` in the dependency graph:
1. The type & effect checker computes `DirectEffects(B)` across **all** functions and nested closures defined in `B` (whole-bundle audit—not dead-code pruned, and inspecting `effect fn` closures constructed inside pure functions as well as first-class references to `io.println`/`io.eprintln`/`io.read_line`/`io.exit`, which lower to lexical `BundleId` wrappers—matching sparse index `declared_effects` and preventing hidden backdoors in uncalled functions), excluding effects originating solely inside imported libraries' implementations.
   - **Higher-Order Effect-Polymorphic Functions:** A function whose inferred effect row contains *only* caller-supplied effect variables `e` (e.g., `for_each_row(csv, cb)` with zero concrete effect tags) contributes `{}` to `DirectEffects(B)` and is fully legal inside a pure `"effects": {}` library.
2. Every concrete tag in `DirectEffects(B)` **must** be enabled in `B`'s own `bundle.json` `"effects"` section, and static `io` intrinsics (`io.println`, `io.eprintln`, `io.read_line`, `io.exit`) must match `io.{stdout,stderr,stdin,exit}`.
   - Missing tag or disallowed stdio stream → **Compile/Audit Error** (`E_EFFECT_UNDECLARED` / `E_IO_STREAM_DENIED`).
   - Unused declared effect → **Audit Warning** (encouraging least privilege).

### 5.2 Phase 2 — `$caller` Slot Binding & Diamond Specialization
Starting from the root `app` downward along every import edge `A -> B`:
- If `B` declares a `"$caller"` slot (e.g., `net.connect: "$caller"`), `A`'s `dependencies[B].allow_effects` provides the binding:
  - If `A` is an `app`, `A` **must** supply a concrete policy (e.g., `[{ "host": "api.stripe.com", "ports": [443], "proto": ["tcp"] }]`). Unbound `"$caller"` in the root `app` is a hard audit error (`E_UNBOUND_CALLER_SLOT`).
  - If `A` is itself a `lib`, `A` may either bind a concrete value OR forward `"$caller"` upward to `A`'s own importer.
  - For partially constrained slots (e.g., `B` declares `{ "path": "$caller", "ops": ["read"] }`), `B`'s bound policy uses the caller's paths intersected with `B`'s fixed `ops` (`["read"]`), and audit fails if `A` omits `"read"`.
- **Diamond Dependency Isolation & Shared Nominal Types:** If `LibA` imports `acme/http-client@1.2.0` binding `api.stripe.com` and `LibB` imports `acme/http-client@1.2.0` binding `api.github.com`, the auditor produces **two distinct policy instances** (`(acme/http-client, PolicyHash_1)` and `(acme/http-client, PolicyHash_2)`). Neither library can access the other's bound host!
  - **Shared Nominal Type Identity per `(bundle, version)`:** Both policy instances share the **same nominal type identities** for pure data types (such as `http_client::Response` and `http_client::Header`), so `LibA` and `LibB` can exchange values cleanly across the diamond.
  - **Explicit Lexical Binding & No `$caller`-Dependent Effectful `impl`s:** Effectful functions in a `$caller` bundle always execute under the **direct importer's** bound policy instance. To keep shared nominal types unambiguous across generic/diamond boundaries, a `$caller` bundle may implement *pure* interfaces for its exported types (`Request`, `Response`) but cannot implement `$caller`-dependent effectful `interface` methods or default methods—`$caller`-bound operations are exposed as free/associated functions callable by direct importers (or wrapped by importers in closures / importer-local nominal types that lexically bind `PolicyHash_1`; see Section 6.2).

### 5.3 Phase 3 — Strict Match & Transitive Ceiling
For every bound bundle instance `B`, define:
- $\text{FixedDeclared}(B)$: all concrete (non-`$caller`) effect requirements declared by `B`.
- $\text{Effective}(B)$: `B`'s complete resolved concrete policy (with `$caller` slots bound).
- $\text{Subtree}(B) = \text{Effective}(B) \cup \bigcup_{C \in \text{deps}(B)} \text{Subtree}(C)$.

For every import edge $A \to B$, **both** conditions must hold:

$$
\text{FixedDeclared}(B) \subseteq \text{AllowEffects}_{A \to B}
\quad \text{and} \quad
\text{Subtree}(B) \subseteq \text{AllowEffects}_{A \to B}
$$

**Implications:**
1. **Strict Match on Direct Requirements:** If `B` declares a fixed host, directory, operation, command, quota, or FFI crate not permitted by `A`'s `allow_effects`, audit **fails immediately**.
2. **Transitive Ceiling Guarantee:** `A`'s `allow_effects` for `B` caps **both `B` and every transitive dependency `C` under `B`**. A malicious or unexpected update to transitive dependency `LibB` cannot silently gain `net`, `fs`, `proc`, or `ffi` without breaking `App`'s audit!
3. **Root FFI Explicit Approval:** Because `Subtree(B)` bubbles `ffi` upward through every ceiling, the root `app` can never transitively depend on an `ffi` bundle without explicitly granting `ffi` (including the exact `rust_crates` / `extern_c` flags) in its `bundle.json`.

```text
Example Transitive Ceiling:

  App (grants LibA: net[api.acme.com:443], fs[./cache: read])
   └── LibA (declares: net[api.acme.com:443]; grants LibB: fs[./cache: read])
        └── LibB (declares: fs[./cache: read])
        => Subtree(LibA) = { net[api.acme.com:443], fs[./cache: read] } <= Allow(App -> LibA)  [PASS]

  If LibB upgrades and adds `fs[./secrets: read]` or `ffi(flate2)`:
        => Subtree(LibA) exceeds Allow(App -> LibA)                                          [AUDIT FAIL]
```

**Exact Containment Lattice per Effect:**
- `io`: booleans (`false <= true`); `env` is set subset.
- `fs`: every rule path in child must be lexically contained within an allowed parent path prefix with `ops(child) ⊆ ops(parent)`. **Relative paths only statically contain relative paths, and absolute paths only statically contain absolute paths** (mixed relative/absolute fails static audit because production CWD is unknown at audit time).
- `net`: `dns(child) ⊆ dns(parent)` (single-label wildcard `api.example.com <= *.example.com`, never apex); every `connect` / `bind` rule in child must be covered by an allowed parent host/wildcard/CIDR (a child `host` rule is only statically contained by a matching parent `host`/wildcard rule, not a `cidr`; CIDR containment requires `child.prefix_len >= parent.prefix_len` with equal masked network prefix), port subset, protocol subset, and `deny_private_ips` (`true <= false`, i.e., parent allowing private IPs covers child denying them, not vice versa).
- `conc`: **tree-additive subtree budgeting** (conservative per-edge sum) for `max_threads` (`Effective(B).max_threads + sum(Subtree(C).max_threads) <= parent.max_threads`), preventing a subtree from multiplying thread quotas beyond the parent's cap even in diamond graphs; `max_mailbox_len` uses `max` (`child.max_mailbox_len <= parent.max_mailbox_len`, defaulting to `0` when `max_threads == 0`). A library cannot simultaneously declare its own `max_threads: "$caller"` and forward `"$caller"` for a dependency's `max_threads` (split explicitly or specify a fixed quota).
- `proc`: every `cmd` in child must appear in parent with identical or stricter stdio modes (`null < pipe`, `null < inherit`; `pipe` and `inherit` are incomparable and must match explicitly).
- `time` / `rand`: booleans (`false <= true`).
- `ffi`: `child.allow <= parent.allow`, `child.extern_c <= parent.extern_c`, `child.has_rust_bridge <= parent.allow_rust_bridge`, `child.c_libs ⊆ parent.c_libs`, and every crate in `child.rust_crates` must be approved in `parent.rust_crates` (matching crate name and, if specified, SemVer range).

---

## 6. In-Process Capability Enforcement (`BundleId` Guard)

Dynamic arguments (runtime `Str` paths, runtime hostnames, live thread counts) are enforced inside the process via **Compiler-Injected Lexical `BundleId`s**.

### 6.1 Policy Instances & Compile-Time `BundleId` Injection
1. Each distinct `(Bundle, PolicyHash)` instance in the audited graph receives a unique dense integer `BundleId: u32` (`0` = root `app`, `1..N` = library policy instances).
2. All effective policies are compiled into an immutable static table (`POLICY_TABLE: [BundlePolicy; N]`) placed in `.rodata` (for AOT binaries) or read-only JIT memory (for `bf run`).
3. At Stage 4 (Perceus IR lowering), every call to an effectful stdlib primitive receives the **lexically enclosing bundle instance's constant `BundleId`** as a hidden first argument:

```text
// Source in `acme/http-client` instance bound to `api.stripe.com` (BundleId = 2):
let sock = net.connect(host, 443)?

// Lowered Perceus IR:
%sock = call @bf_rt_net_connect(const_u32 2, %host, const_u16 443)
```

- **Pure Code Deduplication & Zero Overhead:** Pure `fn`s have no effect calls, never reference `POLICY_TABLE`, and are deduplicated across policy instances (even in diamond `$caller` scenarios!).
- **Unforgeable in Safe Blowfish:** `BundleId` is a compiler-only constant invisible to user code; safe Blowfish code cannot forge or pass another bundle's `BundleId`.
- **Per-Bundle Thread Quotas:** The runtime maintains a per-`BundleId` atomic counter array (`ACTIVE_THREADS[BundleId]`) checked on `spawn` / `try_spawn` and decremented automatically when each OS thread exits.

### 6.2 Cross-Bundle Callbacks (Lexical Defining-Bundle Policy)
Because `BundleId` is stamped lexically at each effectful stdlib call site, **a closure always executes under the `BundleId` of the bundle that defined it**—with **zero** TLS stack tracking or closure-header overhead:

```blowfish
// In App (BundleId = 0, allowed: <io, fs(./out: write)>)
use acme_csv::for_each_row    // Library acme/csv (BundleId = 1, pure <>)

effect fn export_rows(raw_csv: Str) {
    // App passes an effectful closure into pure library `acme/csv`.
    // Inside the closure, `fs.append_text` carries BundleId = 0 (App).
    // `acme/csv` itself still has zero `fs` capability!
    for_each_row(raw_csv, effect fn(row) {
        fs.append_text("./out/rows.log", row + "\n")
    })
}
```
- **Security Implication (Object-Capability Hygiene):** Because a callback retains its defining bundle's authority, an `app` should keep callbacks narrowly scoped (e.g., hardcoding `./out/rows.log` above rather than forwarding an arbitrary path argument from an untrusted library directly into `fs.write_text`).

### 6.3 Runtime Violation Behavior (`"error"` vs `"panic"`)
Each bundle policy carries an `on_violation` mode configured in the root `app`'s `bundle.json`:
- **`"policy": { "on_violation": "error" }` (Default):**
  - Fallible stdlib operations (`fs.*`, `net.*`, `proc.spawn`, `io.env_get`, `try_spawn`) block the OS syscall and return an open structural variant carrying a nominal error type (`std::policy`):
    ```blowfish
    pub type PolicyError = { effect: Str, bundle: Str, detail: Str }
    pub type QuotaError  = { resource: [#Thread | #Mailbox], limit: usize, bundle: Str }

    // Returned on capability policy violation:
    #PermissionDenied(PolicyError)

    // Returned on conc thread or mailbox capacity quota violation:
    #QuotaExceeded(QuotaError)
    ```
  - This integrates seamlessly with Blowfish's pure variant error model (`?` propagation), allowing services to reject untrusted user inputs (like path traversal) without crashing the server.
- **`"on_violation": "panic"` (Hardened / Per-Dependency Subtree Override):**
  - Can be enabled globally (`"policy": { "on_violation": "panic" }`) or selectively on a specific dependency (`dependencies.<dep>.on_violation: "panic"`). Setting `"panic"` on a dependency propagates **downward across its entire transitive subtree** (`panic` always overrides `"error"`).
  - Any runtime policy violation immediately prints a structured `PolicyViolationError` diagnostic and executes a **process-wide** non-unwinding fail-fast abort (consistent with [LANGUAGE.md §8.4](./LANGUAGE.md)).
- **Note on Convenience `spawn`:** Infallible `spawn { ... }` / `spawn(inbox, cap: N) { ... }` aborts on `#QuotaExceeded` (similar to OOM / `AliasedHandleError` / `AlreadyJoinedError` / `DeadlockError`), while `try_spawn` returns `[#Ok(Thread[Msg, Ret]) | #QuotaExceeded(QuotaError)]` when `"on_violation": "error"`.

---

## 7. Testing, Named Profiles & CLI (`bf`)

A single `bf` executable acts as package manager, auditor, compiler, linker, test runner, and runtime. **`bundle.json` is the sole authority for effect permissions**—`bf` intentionally provides **no** `--allow-fs`, `--allow-net`, or `--allow-all` CLI flags, preventing drift between dev runs, CI audits, and production AOT binaries.

### 7.1 Named Policy Profiles (`app` Bundles Only)
To support dev/staging/prod hosts or paths without ad-hoc CLI flags, an `app` bundle may define explicit named **`"profiles"`** inside `bundle.json` selected via `--profile <name>`:

```json
"profiles": {
  "dev": {
    "policy": { "on_violation": "error" },
    "effects": {
      "io": { "stdin": false, "stdout": true, "stderr": true, "env": ["LOG_LEVEL"] },
      "net": {
        "dns": ["localhost"],
        "connect": [{ "host": "localhost", "ports": [8443], "proto": ["tcp"], "deny_private_ips": false }],
        "bind": []
      }
    },
    "dependencies_allow_effects": {
      "acme/http-client": {
        "net": {
          "dns": ["localhost"],
          "connect": [{ "host": "localhost", "ports": [8443], "proto": ["tcp"], "deny_private_ips": false }],
          "bind": []
        },
        "time": true
      }
    }
  }
}
```
- **Explicit Replacement (No Implicit Merging) & Single Lockfile:** A profile replaces the top-level `"policy"`, `"effects"`, or specific `"dependencies_allow_effects"` blocks wholesale—preventing accidental bleed of production hosts into `dev` or `localhost` into `prod`. Profiles cannot add, remove, or change dependency versions, so a single `bundle.lock` covers every profile.
- **Full Auditability:** `bf audit --profile dev` audits a specific profile, and `bf audit --all-profiles` verifies the default manifest plus every named profile in CI.
- **`app`-Only Restriction:** `lib` bundles cannot define `"profiles"` (libraries parameterize policies via `"$caller"`).

### 7.2 Testing (`bf test` & `test` Manifest Block)
Both `app` and `lib` bundles may include a `"test"` block in `bundle.json` governing `bf test`:

```json
"test": {
  "dir": "tests",
  "effects": {
    "io": { "stdout": true, "stderr": true },
    "fs": { "rules": [{ "path": "./tests/fixtures", "ops": ["read", "list"] }] }
  },
  "bind_caller": {
    "net": {
      "dns": ["localhost"],
      "connect": [{ "host": "localhost", "ports": [18080], "proto": ["tcp"], "deny_private_ips": false }],
      "bind": []
    }
  },
  "dependencies_allow_effects": {
    "acme/http-client": {
      "net": {
        "dns": ["localhost"],
        "connect": [{ "host": "localhost", "ports": [18080], "proto": ["tcp"], "deny_private_ips": false }],
        "bind": []
      },
      "time": true
    }
  },
  "dev_dependencies": {
    "acme/assert": { "source": { "registry": "default", "version": "^1.0.0" }, "allow_effects": {} }
  }
}
```
- **Test Discovery, Public Visibility & Subprocess Isolation:** `bf test` compiles files under `test.dir` (default `"tests"`, matching `*_test.bf`) against the bundle's `pub` APIs and executes all top-level `fn test_*()` and `effect fn test_*()` functions. Pure tests run with `<>` empty capabilities; effectful tests run under `test.effects`. Normal test assertions return `[#Ok(()) | #Fail(Str)]` (composable with `?`), and `bf test` isolates execution in worker subprocesses so a process-wide panic (`101`) or policy abort (`102`) in one test never prevents remaining tests from running—tests asserting expected aborts (e.g., `AliasedHandleError`, `AlreadyJoinedError`, `DeadlockError`, or `"on_violation": "panic"`) use `std::testing::expect_exit(code, effect fn() { ... })` with zero attribute syntax required.
- **Binding `$caller` & Overriding Dependency Policies in Tests:** Generic `lib` bundles bind their own `$caller` slots via `test.bind_caller`, and `app` integration tests may override imported dependencies' policies via `test.dependencies_allow_effects` (when running `bf test --profile <P>`, the named profile overlays the base manifest first, and `test.dependencies_allow_effects` overlays test-specific dependency overrides on top).
- **Zero Production Leakage:** The `"test"` block, `tests/` files, and `dev_dependencies` are **completely stripped** from `bf build`, `bf run`, and `bf pack`, and a library's `"test"` block is always ignored when downstream consumers run `bf audit`.

### 7.3 CLI Commands

| Command | Behavior |
| :--- | :--- |
| `bf run [path\|.bfz] [--profile P] [-- args...]` | Resolves graph → audits policies → compiles (reusing cache) → links (loading FFI `cdylib` if needed) → executes via **Cranelift JIT** |
| `bf build [path] [--profile P] [--staticlib] [--release] [--locked] [-o out]` | Resolves graph → audits policies → AOT compiles via `cranelift-object` + links `libbf_rt`, `mimalloc`, FFI `staticlib`, and `.rodata` `POLICY_TABLE` into a standalone executable (or Rust/C-linkable `.a`/`.lib` exporting `bf_rt_init` with `--staticlib`) |
| `bf test [path] [--profile P] [--filter pat] [--locked]` | Audits & compiles `test.dir` using `test.effects`, `test.bind_caller`, `test.dependencies_allow_effects`, and `dev_dependencies`, executing tests with subprocess panic/exit isolation |
| `bf audit [path] [--profile P \| --all-profiles] [--locked] [--json]` | Resolves graph, infers whole-bundle effects, verifies `$caller` bindings, strict-match & additive `conc` ceilings, and flags `ffi`/`proc` OS-boundary bundles without executing code |
| `bf lock [path]` | Resolves Blowfish + Cargo FFI dependencies and writes/updates deterministic `bundle.lock` |
| `bf pack [path] [-o out.bfz]` | Validates manifest & source tree (stripping `tests/`), produces a reproducible `.bfz` archive and prints its SHA-256 hash |

### 7.4 Content-Addressed Build Cache
Compiled Cranelift object artifacts, synthesized FFI bridges, and inferred effect summaries are cached locally (`~/.blowfish/cache/`) keyed by:
`SHA256(compiler_version || target_triple || bundle_source_hash || policy_hash || monomorphized_dep_hashes)`.
Pure functions within a bundle are cached independent of `policy_hash` so diamond `$caller` instances share pure machine code.

---

## 8. Low-Level Runtime ABI, Startup Lifecycle & `POLICY_TABLE` Layout

### 8.1 Process Startup Lifecycle (Before `bf_main`)
Every AOT executable and JIT session executes a deterministic 4-step runtime bootstrap (`bf_rt_init`):
1. **Capture Startup CWD:** Resolves and freezes `STARTUP_CWD` once at startup (subsequent CWD changes cannot shift relative `fs` policy roots).
2. **Pre-Open `fs` Capability Root Handles:** Validates and opens directory handles for every configured `fs.rules` entry across all `BundleId`s in immutable `.rodata` `POLICY_TABLE`, populating the once-initialized runtime table `FS_ROOT_HANDLES[rule_index]` (`{ dir_fd, rel_suffix, is_present }`) for TOCTOU-safe `openat`/`O_NOFOLLOW` on Unix and handle-verified canonical checks on Windows. Single-file rules (`target_kind == File`) anchor on the parent directory handle plus exact leaf `rel_suffix`. If a directory rule root does not exist yet and its `ops` permit `"mkdir"` or `"create"`, startup anchors on the nearest existing parent handle + pending `rel_suffix`; if `"optional": true` is set on a missing read-only rule, startup marks `is_present = false` (returning `#NotFound` at runtime) instead of aborting. Unreadable `STARTUP_CWD` or missing non-optional read-only roots abort with exit code `103`.
3. **Initialize Allocator, Hash Seed & Thread Counters:** Initializes `mimalloc`, seeds the per-process SipHash-1-3 random key (for intra-process pure `hash`), and zero-initializes the per-`BundleId` atomic array `ACTIVE_THREADS: [AtomicUsize; N]`.
4. **Enter `bf_main`:** Invokes the compiled Blowfish entry point (`BundleId = 0`).

### 8.2 `.rodata` `POLICY_TABLE` Binary Layout (`repr(C)`)
All audited bundle policies are emitted as strictly compile-time static, read-only C-ABI structures in `.rodata` (referenced by `libbf_rt`; runtime-opened OS directory handles live in `FS_ROOT_HANDLES`, never mutating `.rodata`):

```rust
#[repr(u8)]
pub enum BfViolationMode { Error = 0, Panic = 1 }

#[repr(u8)]
pub enum BfFsKind { Dir = 0, File = 1 }

#[repr(C)]
pub struct BfSlice<T> { pub ptr: *const T, pub len: usize }

#[repr(C)]
pub struct BfFsRule {
    pub path: BfSlice<u8>,       // UTF-8 normalized root path (POSIX `/`)
    pub ops_mask: u32,           // bitmask: READ|WRITE|APPEND|CREATE|DELETE|LIST|MKDIR|STAT
    pub rule_index: u32,         // Compile-time dense O(1) index into runtime FS_ROOT_HANDLES
    pub target_kind: BfFsKind,   // Dir (subtree) or File (exact single-file rule)
    pub is_absolute: u8,
    pub is_optional: u8,         // 1 = missing read-only target yields #NotFound instead of startup exit 103
}

#[repr(u8)]
pub enum BfNetRuleKind { ExactHost = 0, WildcardSubdomain = 1, CidrV4 = 2, CidrV6 = 3 }

#[repr(C)]
pub struct BfNetRule {
    pub kind: BfNetRuleKind,
    pub host: BfSlice<u8>,       // used when ExactHost / WildcardSubdomain
    pub ip_bytes: [u8; 16],      // pre-parsed IPv4 (first 4B) or IPv6 network bytes
    pub prefix_len: u8,          // CIDR prefix length (0..=32 for v4, 0..=128 for v6)
    pub ports: BfSlice<u16>,
    pub proto_mask: u8,          // bit0=TCP, bit1=UDP
    pub deny_private_ips: u8,    // 1 = block loopback/unspecified/RFC1918/ULA/CGNAT/NAT64/link-local/multicast
}

#[repr(C)]
pub struct BfProcRule {
    pub cmd: BfSlice<u8>,
    pub stdin_mode: u8,          // 0=null, 1=pipe, 2=inherit
    pub stdout_mode: u8,
    pub stderr_mode: u8,
}

#[repr(C)]
pub struct BfBundlePolicy {
    pub bundle_id: u32,
    pub bundle_name: BfSlice<u8>,
    pub violation_mode: BfViolationMode,
    pub flags: u32,              // bitmask: STDIN|STDOUT|STDERR|EXIT|TIME|RAND|FFI
    pub env_allow: BfSlice<BfSlice<u8>>,
    pub fs_rules: BfSlice<BfFsRule>,
    pub net_dns: BfSlice<BfSlice<u8>>,
    pub net_connect: BfSlice<BfNetRule>,
    pub net_bind: BfSlice<BfNetRule>,
    pub proc_allow: BfSlice<BfProcRule>,
    pub max_threads: u32,
    pub max_mailbox_len: u32,
}

#[repr(C)]
pub struct BfPolicyTable {
    pub abi_version: u32,        // Currently 1
    pub bundles: BfSlice<BfBundlePolicy>,
}
```

### 8.3 Core Runtime Guard C-ABI Hooks (`libbf_rt`)
Stage 4 (Perceus IR) lowers effectful stdlib operations directly to these `extern "C"` runtime entry points, passing the lexically enclosing constant `bundle_id: u32`:

| Runtime Symbol | Purpose |
| :--- | :--- |
| `bf_rt_io_env_get(bundle_id, key)` | Checks `POLICY_TABLE[bundle_id].env_allow`; returns `[#Ok(Str?) | #PermissionDenied(PolicyError)]` |
| `bf_rt_fs_open(bundle_id, path, op)` | Traverses startup-opened `FS_ROOT_HANDLES[rule_index]` (`O_NOFOLLOW`/single-file leaf/handle check); checks `ops_mask` |
| `bf_rt_net_resolve(bundle_id, host)` | Checks `net_dns` allowlist; performs single OS DNS lookup |
| `bf_rt_net_connect(bundle_id, host, port, proto)` | Checks `net_dns` (if hostname) + single-resolve + IPv4-mapped IPv6 normalize + `deny_private_ips` + `net_connect` check |
| `bf_rt_net_bind(bundle_id, addr, port, proto)` | Checks `net_bind` rule (including `ports: [0]` ephemeral) before binding socket |
| `bf_rt_proc_spawn(bundle_id, cmd, args, stdio, env)` | Checks `proc_allow` (excluding CWD from Windows `PATH`), clears env (`env_clear`), verifies forwarded env ⊆ `env_allow` |
| `bf_rt_conc_spawn(bundle_id, fn_ptr, env_ptr, mailbox_cap)` | Atomically increments `ACTIVE_THREADS[bundle_id]` vs `max_threads` (decrements on exit), checks `mailbox_cap <= max_mailbox_len`, and returns a Perceus-managed `Thread[Msg, Ret]` |
| `bf_rt_io_exit(bundle_id, code)` | Verifies `EXIT` bit in `flags` (also statically audited) and terminates the process with `code` (`0..=99`; values outside `0..=99` trap with `InvalidExitCode`, exit `101`) |
| `bf_rt_time_now(bundle_id)` / `bf_rt_rand_fill(bundle_id, buf)` | Verifies `TIME` / `RAND` bit in `flags` |
| `bf_alloc_str(ptr, len)` / `bf_alloc_bytes(ptr, len)` | Allocates fresh `header = 1` Perceus byte buffers for runtime & `blowfish-ffi` returns (exposed via `BfRtVtable` in JIT `cdylib` mode) |
| `bf_rt_side_dup(obj)` / `bf_rt_side_drop(obj, drop_fields_fn)` | Slow-path biased strong RC hooks for objects with an attached `SideTableEntry` (`header < 0 && (header & 1) == 1`); `bf_rt_side_drop` drops fields and calls `mi_free(obj)` immediately when `strong_rc` reaches `0`, clears `side->obj_ptr = 0x0`, and releases the object's `+1` implicit weak ref (freeing `SideTableEntry` if `weak_rc` hits `0`) |
| `bf_rt_weak_new(obj)` / `bf_rt_weak_dup(w)` / `bf_rt_weak_drop(w)` / `bf_rt_weak_upgrade(w)` | Separate Swift-style sidecar weak-pointer runtime hooks: lazily allocates/attaches `SideTableEntry` with `+1` implicit object weak ref (CAS loop if already shared-immutable; zero-alloc bit-0 tag for `.rodata`), maintains biased `weak_rc` (freeing `SideTableEntry` race-free when `weak_rc` reaches `0`), and atomically CAS-upgrades live shared referents |
| `bf_rt_policy_panic(bundle_id, effect, detail)` | Prints `PolicyViolationError` diagnostic and aborts process with exit code `102` |

### 8.4 Standard Process Exit Codes

| Exit Code | Meaning |
| :--- | :--- |
| `0` | Normal completion (or explicit `io.exit(0)`) |
| `1`–`99` | Application-returned exit code (`main() -> i32 | Int`, unmatched error variant in `main() -> [#Ok(()) | ..]` → `1`, or `io.exit(code)` when `io.exit: true` is statically granted—does not require `proc`) |
| `101` | Unrecoverable runtime panic (`panic(msg)`, `AliasedHandleError`, `AlreadyJoinedError`, `DeadlockError`, `InvalidExitCode`, Rust FFI panic via `catch_unwind`, bounds/overflow/div-by-zero trap) |
| `102` | Security policy abort (`PolicyViolationError` under `"on_violation": "panic"`) |
| `103` | Runtime bootstrap failure (unreadable CWD or unopenable startup `fs` root handle) |

---

## 9. Formal `bundle.json` Schema Summary

| Key | Applies To | Required | Type / Values |
| :--- | :--- | :--- | :--- |
| `schema_version` | `app`, `lib` | Yes | Integer (`1`) |
| `name` | `app`, `lib` | Yes | Scoped string `"<scope>/<name>"` (2–64 chars per segment, starting with lowercase ASCII letter, containing `a-z`, `0-9`, `-`; excludes Windows reserved device names `con`, `prn`, `aux`, `nul`, `com1`–`com9`, `lpt1`–`lpt9`) |
| `version` | `app`, `lib` | Yes | SemVer string (`"MAJOR.MINOR.PATCH"`) |
| `kind` | `app`, `lib` | Yes | `"app"` \| `"lib"` |
| `main` | `app` | Yes (`app`) | Relative path to entry `.bf` file (e.g., `"src/main.bf"`) |
| `root` | `lib` | No (`lib`) | Root library module path (default `"src/lib.bf"`) |
| `policy` | `app` | No | `{ "on_violation": "error" \| "panic" }` (default `"error"`) |
| `effects` | `app`, `lib` | Yes | Object over `{ io, fs, net, proc, conc, time, rand, ffi }` (`{}` = pure) |
| `dependencies` | `app`, `lib` | No | Map `"<scope>/<name>" -> { source, alias?, on_violation?, allow_effects }` |
| `registries` | `app`, `lib` | No | Map `"<name>" -> "<github-sparse-index-url>"` |
| `profiles` | `app` only | No | Map `"<profile>" -> { policy?, effects?, dependencies_allow_effects? }` |
| `test` | `app`, `lib` | No | `{ dir?, effects?, bind_caller?, dependencies_allow_effects?, dev_dependencies? }` |

---

## 10. End-to-End Example

**App (`acme/weather-cli/bundle.json`) importing generic `acme/http-client` (`$caller`) + pure `acme/json`:**
```json
{
  "schema_version": 1,
  "name": "acme/weather-cli",
  "version": "0.1.0",
  "kind": "app",
  "main": "src/main.bf",
  "policy": { "on_violation": "error" },
  "effects": {
    "io": { "stdin": false, "stdout": true, "stderr": true, "env": [] },
    "fs": { "rules": [{ "path": "./out", "ops": ["write", "create"] }] }
  },
  "dependencies": {
    "acme/weather-api": {
      "source": { "registry": "default", "version": "^1.0.0" },
      "allow_effects": {
        "net": {
          "dns": ["api.weather.test"],
          "connect": [{ "host": "api.weather.test", "ports": [443], "proto": ["tcp"] }],
          "bind": []
        },
        "time": true
      }
    }
  }
}
```
*(Here `acme/weather-api` internally depends on generic `acme/http-client` with `$caller` bound to `api.weather.test:443` and pure `acme/json`—verified under `weather-cli`'s transitive ceiling!)*

**`src/main.bf`:**
```blowfish
use std::io
use std::fs
use weather_api::fetch_forecast

effect fn main() {
    let forecast = match fetch_forecast("Warsaw") {
        #Ok(text)               => text
        #PermissionDenied(info) => {
            io.eprintln("Policy blocked {info.bundle}: {info.detail}")
            return ()
        }
        #Err(msg)               => {
            io.eprintln("Request failed: {msg}")
            return ()
        }
    }

    match fs.write_text("./out/forecast.txt", forecast) {
        #Ok(())                 => io.println("Saved forecast to ./out/forecast.txt")
        #PermissionDenied(info) => io.eprintln("FS policy blocked: {info.detail}")
        #IoError(err)           => io.eprintln("Write error: {err}")
    }
}
```

**`bf audit` output:**
```text
Auditing acme/weather-cli@0.1.0 (app)...
  [OK] #0 acme/weather-cli@0.1.0    inferred=<io, fs>   policy=<io(stdout,stderr), fs(./out: write,create)>
  [OK] #1 acme/weather-api@1.0.0    inferred=<> (via #2) ceiling=<net(api.weather.test:443/tcp), time>
  [OK] #2 acme/http-client@1.2.0    inferred=<net,time> bound($caller)=<net(api.weather.test:443/tcp), time>
  [OK] #3 acme/json@0.4.0           inferred=<> (pure)  policy=<>
Audit passed (4 bundle instances, 0 FFI bundles).
```

---

## Spec Iteration Tracker

- [x] **Round 1:** Bundle packaging (`app` vs `lib`, `bundle.json`, source-only `.bfz`), distribution channels (`path`, `.bfz`, GitHub sparse index, deterministic `bundle.lock`), 8-effect taxonomy (`io`, `fs`, `net`, `proc`, `time`, `rand`, `conc`, `ffi` deny-by-default), strict-match static audit, compiler-injected `BundleId` in-process capability guard, single-tool `bf` CLI.
- [x] **Rounds 2–5 (Hardening):** Caller-parameterized `$caller` capability slots + diamond dependency policy specialization, formal transitive ceiling rules & root FFI/proc visibility, configurable `"error"` vs `"panic"` violation semantics (with downward subtree propagation), lexical defining-bundle `BundleId`, named `app` policy `profiles`, `bf test` + `test.bind_caller` + subprocess isolation + `std::testing::expect_exit`, `bundle.json`-driven `blowfish-ffi` Cargo bridge + `ffi.rust_bridge` approval & `catch_unwind`, SemVer major-version coexistence, static `io.{stdin,stdout,stderr,exit}` checks + explicit `main(args: Vec[Str])`, TOCTOU-safe `fs` root-handle traversal + single-file anchoring + `"optional": true`, `net` single-resolve DNS + RFC-6125 wildcards + IPv4-mapped IPv6 + `deny_private_ips`, `proc` `env_clear` + Windows CWD exclusion, whole-bundle `DirectEffects` with pure effect-polymorphic HOFs, and standard exit codes.
- [x] **Round 6 (Major Simplification & Pass-3 Hardening):** Removed channels, stackless fibers (`max_fibers`, `max_fiber_frame_kb`, `ACTIVE_FIBERS`, `bf_rt_fiber_*`), `RawBuf`, affine types, and the Go-style deadlock monitor (`bf_rt_chan_*`). Separated strictly immutable `.rodata` `BfFsRule` (`rule_index`, `target_kind: BfFsKind`) from startup-populated runtime `FS_ROOT_HANDLES`, added explicit `fs.rules` `"kind": "dir" | "file"` + root-delete/rename protection + Windows reserved device-name & trailing dot/space checks, expanded `net` `deny_private_ips` SSRF ranges (`0.0.0.0/8`, `::/128`, `fc00::/7`, `100.64.0.0/10`, `64:ff9b::/96`, multicast/broadcast) + exact `bind` `/32`/`/128` + `host`-only static containment, forbade `$caller`-dependent effectful `impl`s in `$caller` bundles and simultaneous self+forwarded `conc.max_threads: "$caller"`, added Windows JIT `cdylib` `BfRtVtable` init + per-bundle `rust_bridge` namespacing + Cargo `build.rs` audit warning, added `"dev_bundles"` in `bundle.lock`, and synced `main` return types & `bf test --profile` overlay precedence with [LANGUAGE.md](./LANGUAGE.md).
- [x] **Round 7 (Bounded-Mailbox CoW Message Passing Sync):** Synced `conc` with [LANGUAGE.md](./LANGUAGE.md) Round 10—adding `conc.max_mailbox_len` (with `0` default when `max_threads == 0`, `max` containment, `#Mailbox` in `QuotaError`, and `BfBundlePolicy.max_mailbox_len`), updating `bf_rt_conc_spawn(bundle_id, fn_ptr, env_ptr, mailbox_cap)` to return `Thread[Msg, Ret]`, and updating runtime panics to `AliasedHandleError` / `AlreadyJoinedError` / self-`join` & self-`ask` `DeadlockError`.
- [x] **Round 8 (Swift-Style Sidecar Weak Pointers Sync):** Added `libbf_rt` C-ABI hooks (`bf_rt_side_dup`, `bf_rt_side_drop`, `bf_rt_weak_new`, `bf_rt_weak_dup`, `bf_rt_weak_drop`, `bf_rt_weak_upgrade`) matching [LANGUAGE.md](./LANGUAGE.md) Round 11's zero-fast-path-overhead signed biased RC + lazy 24-byte `SideTableEntry` layout.
