# Blowfish Runtime Specification

> **Status:** v1.0 Draft — Round 2
> **Related:** [LANGUAGE.md](./LANGUAGE.md)
> **Implementation Language:** Rust
> **Backend:** Custom Perceus IR → Cranelift (JIT & AOT)

---

## 1. Runtime Philosophy & Architecture Overview

The Blowfish Runtime is a single integrated toolchain and execution environment (`bf`) that **resolves, audits, compiles, links, and runs** Blowfish **bundles**. It extends Blowfish's compile-time inferred effect system ([LANGUAGE.md §5](./LANGUAGE.md)) into a **capability-enforced security model**:

1. **Everything Is a Bundle:** Applications (`app`) and libraries (`lib`) share one uniform package unit described by `bundle.json` and distributed as auditable source bundles. `bundle.json` is the **sole source of truth** for permissions—there are no runtime CLI `--allow-*` privilege escalation flags.
2. **Two-Layer Effect Enforcement:**
   - **Compile-Time Static Audit (Strict Match + Transitive Ceiling):** Compiler-inferred effect rows (`<io, fs, net, proc, time, rand, conc, ffi>`) are matched against each bundle's `bundle.json` and its downstream consumers' **strict-match** `allow_effects` declarations (covering both direct and transitive subtrees) before any code executes.
   - **In-Process Per-Bundle Capability Guard (Fine-Grained):** The compiler injects a static `BundleId` (identifying a specific `(Bundle, BoundPolicy)` instance) at every effectful standard-library call site. At runtime, Blowfish stdlib validates dynamic arguments (paths, DNS/hosts/ports, thread/fiber quotas, spawned processes) against an immutable `.rodata` policy table indexed by `BundleId`.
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
- **`app` bundle:** An executable bundle with an explicit `main` entry file (containing `fn main()` or `effect fn main()`). An `app` cannot be imported as a library dependency by another bundle, and **cannot contain unbound `"$caller"` capability slots**.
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
      "max_fibers": 256,
      "fiber_stack_kb": 64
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

### 3.1 Local Folder (`path`)
Used for monorepos and local development:
```json
"source": { "path": "../shared/auth" }
```
Paths resolve relative to the directory containing the importing `bundle.json`.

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
- **Pre-Download Effect Preview:** `declared_effects` lets `bf audit` warn about unexpected effect tags before downloading archives; after download, the compiler **always re-verifies** against actual inferred source effects.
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
Running `bf build --locked` or `bf audit --locked` fails if `bundle.lock` is stale or any archive hash or inferred effect set differs.

---

## 4. Effect Catalog & Restriction Policy Schema

The runtime aligns 1:1 with Blowfish's 8 built-in effect tags ([LANGUAGE.md §5.2](./LANGUAGE.md#L717-L731)):

| Effect Tag | Scope | `$caller` Supported? | Default if Omitted |
| :--- | :--- | :--- | :--- |
| `io` | Process stdio (`stdin`, `stdout`, `stderr`) & environment variables | `env` | Denied |
| `fs` | Filesystem directories and file operations | `rules` | Denied |
| `net` | DNS resolution, outbound connections (`connect`), inbound sockets (`bind`) | `dns`, `connect`, `bind` | Denied |
| `proc` | Spawning child OS processes and configuring `stdin`/`stdout`/`stderr` | `allow` | Denied |
| `conc` | OS threads (`spawn`), stackful `Fiber`s, stack sizing | `max_threads`, `max_fibers`, `fiber_stack_kb` | Denied |
| `time` | Wall-clock time, monotonic clocks, sleep/timers | No (boolean) | Denied |
| `rand` | OS cryptographic/non-deterministic entropy | No (boolean) | Denied |
| `ffi` | `extern "C"` and `extern "rust"` foreign calls | No (must be concrete & explicit) | **Denied (explicit opt-in required)** |

### 4.1 `io` — Standard I/O & Environment Variables
```json
"io": {
  "stdin": false,
  "stdout": true,
  "stderr": true,
  "env": ["APP_ENV", "PORT"]
}
```
- `stdin`, `stdout`, `stderr`: booleans (default `false`).
- `env`: explicit allowlist of readable environment variable names (`[]` by default, or `"$caller"` in a `lib`).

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
- **Path Resolution:**
  - Relative paths (e.g., `./data`, `config/app.json`) resolve **relative to the process current working directory (CWD)** captured at runtime startup.
  - Absolute paths (e.g., `/etc/ssl/certs`, `C:/ProgramData/acme`) are permitted when explicitly listed.
- **Canonicalization & Traversal Protection:** Before matching a runtime path against `rules`, the runtime lexically normalizes and canonicalizes the target (resolving `..` and symlinks on the existing parent prefix). Any path escaping outside an allowed rule root is denied.
- **Operations (`ops`):** `"read"`, `"write"`, `"append"`, `"create"`, `"delete"`, `"list"`, `"mkdir"`, `"stat"`.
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
- **`dns` (Explicit Allowlist):** Only hostnames explicitly listed in `dns` (or bound via `"$caller"`) may be resolved via OS DNS. Wildcards, if used, are restricted to explicit subdomain prefixes (e.g., `*.example.com`).
- **`connect` vs `bind` Separation:** Outbound client connections (`connect`) and inbound listening sockets (`bind`) are strictly separated so a client library cannot silently open a listening server port, and a server cannot phone home.
- **DNS Rebinding Guard:** When connecting by hostname, the runtime verifies the hostname against `dns` and `connect` rules and validates the resolved socket address against any CIDR restrictions.

### 4.4 `conc` — Multithreading & Fibers
```json
"conc": {
  "max_threads": 4,
  "max_fibers": 1024,
  "fiber_stack_kb": 64
}
```
- `max_threads`: maximum concurrent OS threads created via `spawn` attributed to this bundle instance (`0` forbids OS threads while permitting single-threaded `Fiber`s).
- `max_fibers`: maximum simultaneously live `Fiber[Y, R]` instances attributed to this bundle instance.
- `fiber_stack_kb`: upper bound on per-fiber stack reservation in KiB (default `64`).
- Libraries may use `"$caller"` for any of the three numeric fields so the root `app` budgets concurrency quotas across libraries.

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
- `cmd`: exact executable name (resolved via `PATH`) or explicit absolute path. Shell invocation (`sh -c`, `cmd /C`) is never implicitly enabled.
- `stdin` / `stdout` / `stderr`: each stream must be explicitly set to `"null"` (discarded / `/dev/null`), `"pipe"` (captured by parent Blowfish code), or `"inherit"` (attached to parent process stdio; requires matching `io` permission).

### 4.6 `time` and `rand`
```json
"time": true,
"rand": true
```
Boolean toggles (omitted = `false`).

### 4.7 `ffi` — Foreign Function Interface (Deny by Default)
Because native C/Rust code called through `extern "C"` or `extern "rust"` executes outside Blowfish's in-process capability guard and can issue arbitrary OS syscalls, **`ffi` is denied by default** and **never supports `$caller`**:
```json
"ffi": {
  "allow": true,
  "extern_c": false,
  "rust_crates": ["flate2"]
}
```
- Any bundle containing `extern "C"` or `extern "rust"` blocks **must** declare `"ffi": { "allow": true, ... }` in its own `bundle.json`.
- Every downstream bundle in the import chain up to the root `app` **must** explicitly approve the exact `extern_c` boolean and `rust_crates` list in its `allow_effects`.

---

## 5. Static Effect Audit, `$caller` Binding & Transitive Ceiling

Before compiling or executing a bundle graph, `bf audit` (automatically invoked by `bf run` and `bf build`) performs three mandatory static phases:

### 5.1 Phase 1 — Self-Consistency (Inferred Effects vs Own `bundle.json`)
For every bundle `B` in the dependency graph:
1. The type & effect checker computes `DirectEffects(B)` from all functions defined in `B` (excluding effects originating solely inside imported libraries' implementations).
2. Every tag in `DirectEffects(B)` **must** be enabled in `B`'s own `bundle.json` `"effects"` section.
   - Missing tag → **Compile/Audit Error** (`E_EFFECT_UNDECLARED`).
   - Unused declared effect → **Audit Warning** (encouraging least privilege).

### 5.2 Phase 2 — `$caller` Slot Binding & Diamond Specialization
Starting from the root `app` downward along every import edge `A -> B`:
- If `B` declares a `"$caller"` slot (e.g., `net.connect: "$caller"`), `A`'s `dependencies[B].allow_effects` provides the binding:
  - If `A` is an `app`, `A` **must** supply a concrete policy (e.g., `[{ "host": "api.stripe.com", "ports": [443], "proto": ["tcp"] }]`). Unbound `"$caller"` in the root `app` is a hard audit error (`E_UNBOUND_CALLER_SLOT`).
  - If `A` is itself a `lib`, `A` may either bind a concrete value OR forward `"$caller"` upward to `A`'s own importer.
  - For partially constrained slots (e.g., `B` declares `{ "path": "$caller", "ops": ["read"] }`), `B`'s bound policy uses the caller's paths intersected with `B`'s fixed `ops` (`["read"]`), and audit fails if `A` omits `"read"`.
- **Diamond Dependency Isolation:** If `LibA` imports `acme/http-client` binding `api.stripe.com` and `LibB` imports `acme/http-client` binding `api.github.com`, the auditor produces **two distinct policy instances** (`(acme/http-client, PolicyHash_1)` and `(acme/http-client, PolicyHash_2)`). Neither library can access the other's bound host!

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
- `fs`: every rule path in child must be lexically contained within an allowed parent path prefix with `ops(child) ⊆ ops(parent)`.
- `net`: `dns(child) ⊆ dns(parent)`; every `connect` / `bind` rule in child must be covered by an allowed parent host/CIDR, port subset, and protocol subset.
- `conc`: `child.max_threads <= parent.max_threads`, `child.max_fibers <= parent.max_fibers`, `child.fiber_stack_kb <= parent.fiber_stack_kb`.
- `proc`: every `cmd` in child must appear in parent with identical or stricter stdio modes (`null < pipe`, `null < inherit`; `pipe` and `inherit` are incomparable and must match explicitly).
- `time` / `rand`: booleans (`false <= true`).
- `ffi`: `child.allow <= parent.allow`, `child.extern_c <= parent.extern_c`, `child.rust_crates ⊆ parent.rust_crates`.

---

## 6. In-Process Capability Enforcement (`BundleId` Guard)

Dynamic arguments (runtime `Str` paths, runtime hostnames, live thread/fiber counts) are enforced inside the process via **Compiler-Injected Lexical `BundleId`s**.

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
- **Per-Bundle Concurrency Quotas:** The runtime maintains per-`BundleId` atomic counters (`active_threads[BundleId]`, `active_fibers[BundleId]`) checked on `spawn` and `Fiber.new` and decremented on thread exit / fiber completion.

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
  - Fallible stdlib operations (`fs.*`, `net.*`, `proc.spawn`, `io.env_get`, `conc.try_spawn`, `Fiber.try_new`) block the OS syscall and return an open structural variant carrying a nominal error type (`std::policy`):
    ```blowfish
    pub type PolicyError = { effect: Str, bundle: Str, detail: Str }
    pub type QuotaError  = { resource: [#Thread | #Fiber | #FiberStack], limit: usize, bundle: Str }

    // Returned on capability policy violation:
    #PermissionDenied(PolicyError)

    // Returned on conc thread/fiber/stack quota violation:
    #QuotaExceeded(QuotaError)
    ```
  - This integrates seamlessly with Blowfish's pure variant error model (`?` propagation), allowing services to reject untrusted user inputs (like path traversal) without crashing the server.
- **`"on_violation": "panic"` (Hardened / Per-Dependency Override):**
  - Can be enabled globally (`"policy": { "on_violation": "panic" }`) or selectively on a specific dependency (`dependencies.<dep>.on_violation: "panic"`).
  - Any runtime policy violation immediately prints a structured `PolicyViolationError` diagnostic and executes a non-unwinding fail-fast abort (consistent with [LANGUAGE.md §8.4](./LANGUAGE.md#L941-L944)).
- **Note on Convenience `spawn` / `Fiber.new`:** Infallible `spawn(...) { ... }` and `Fiber.new(...) { ... }` expressions abort on `#QuotaExceeded` (similar to OOM / `MoveAliasedError`), while `conc.try_spawn` and `Fiber.try_new` return `[#Ok(...) | #QuotaExceeded(...)]` when `"on_violation": "error"`.

---

## 7. Compilation, Linking, Caching & CLI (`bf`)

A single `bf` executable acts as package manager, auditor, compiler, linker, and runner. **`bundle.json` is the sole authority for effect permissions**—`bf` intentionally provides **no** `--allow-fs`, `--allow-net`, or `--allow-all` CLI flags, preventing drift between dev runs, CI audits, and production AOT binaries.

| Command | Behavior |
| :--- | :--- |
| `bf run [path\|.bfz] [-- args...]` | Resolves graph → audits policies → compiles (reusing cache) → links → executes via **Cranelift JIT** (or cached native binary) |
| `bf build [path] [--release] [--locked] [-o out]` | Resolves graph → audits policies → AOT compiles via `cranelift-object` + links Blowfish runtime (`mimalloc`, `POLICY_TABLE` in `.rodata`) into a standalone native executable |
| `bf audit [path] [--locked] [--json]` | Resolves graph, infers effects across all bundles, verifies `bundle.json`, `$caller` bindings, strict-match & transitive ceilings, and prints the capability tree without running code |
| `bf lock [path]` | Resolves dependencies and writes/updates deterministic `bundle.lock` |
| `bf pack [path] [-o out.bfz]` | Validates manifest & source tree, produces a reproducible `.bfz` archive and prints its SHA-256 hash |

### Content-Addressed Build Cache
Compiled Cranelift object artifacts and inferred effect summaries are cached locally (`~/.blowfish/cache/`) keyed by:
`SHA256(compiler_version || target_triple || bundle_source_hash || policy_hash || monomorphized_dep_hashes)`.
Pure functions within a bundle are cached independent of `policy_hash` so diamond `$caller` instances share pure machine code.

---

## 8. End-to-End Example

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
- [x] **Round 2:** Caller-parameterized `$caller` capability slots + diamond dependency policy specialization, formal transitive ceiling rules & root FFI opt-in, configurable runtime violation semantics (`#PermissionDenied`/`#QuotaExceeded` vs `"on_violation": "panic"`), lexical defining-bundle `BundleId` for cross-bundle callbacks, strict `bundle.json`-only authority (no CLI `--allow` overrides), and [LANGUAGE.md](./LANGUAGE.md) sync (`proc` effect + `bundle.json`).
- [ ] **Round 3 (Next):** Testing & dev profiles (`bf test`, mock/dev manifests without breaking sole-source-of-truth), FFI build & Cargo bridge integration (`extern "rust"` / `extern "C"` inside bundles), module/namespace collision rules across dependencies, and formal `bundle.json` / `POLICY_TABLE` binary ABI layout.
