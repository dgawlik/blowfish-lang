# Blowfish Implementation Plan (`SPRINTS.md`)

> **Specs Covered:** [LANGUAGE.md](./LANGUAGE.md) (Round 12) & [RUNTIME.md](./RUNTIME.md) (Round 10)
> **Toolchain:** Rust (`rustc 1.100.1` / `cargo 1.100.1`), Cranelift (`cranelift-jit`, `cranelift-object`), `mimalloc`
> **Methodology:** Concentric vertical sprints ([AGENTS.md](./AGENTS.md)) — Sprint 1 executes real Blowfish code on Cranelift JIT; every sprint ends with documented unit/integration/stress tests and a summary checkpoint.

---

## Architecture & Cargo Workspace Layout

```text
blowfish/
├── Cargo.toml                  # Workspace root
├── crates/
│   ├── bf-diagnostics/         # Source file table, spans, structured error/warning codes
│   ├── bf-syntax/              # UTF-8 Lexer (mode-stack interp, nestable comments, line-cont) + RD/Pratt Parser + AST
│   ├── bf-types/               # HM Type & Effect Inference, Row Unification, Nominal/Opaque/Alias, Coherence, Smart-Casts
│   ├── bf-hir/                 # Stage 3 Monomorphizer, Const-Generic Eval, Specificity Dispatch, In-Out `mut` Lowering
│   ├── bf-ir/                  # Stage 4 SSA Block-Parameter Perceus IR, Verifier, Pretty-Printer, Borrow Inference, Biased RC, FBIP, `Weak`, `mark_shared`
│   ├── bf-codegen/             # Stage 5 Cranelift Backend (JIT + AOT Object), CLIF/ASM Dump, `.rodata` `Meta` emission, C-ABI Linker
│   ├── bf-rt/                  # `libbf_rt` (`mimalloc`, biased RC + 24B SideTable, RC/Leak stats hook, Str/Bytes/Vec/Map/RawVal/Weak, Threads, OS stdlib)
│   ├── bf-bundle/              # `bundle.json`/`bundle.lock`, Resolver (`path`/`.bfz`/GitHub sparse), `bf audit` JSON Reporter, `blowfish-ffi`
│   └── bf-cli/                 # Single `bf` binary (`run`, `build`, `test`, `dump`, `audit`, `lock`, `pack`) + build cache
├── std/                        # Standard library `.bf` interfaces & wrappers (`std::testing`, `std::io`, ...)
└── tests/                      # End-to-end `.bf` integration, IR golden snapshots, `// @error` compile-fail & stress test suites
```

```mermaid
flowchart LR
    Src[".bf + bundle.json"] --> Syntax["bf-syntax (Lexer/Parser)"]
    Syntax --> Types["bf-types (HM + Effects)"]
    Types --> Audit["bf-bundle (bf audit JSON)"]
    Audit --> Hir["bf-hir (Monomorphizer)"]
    Hir --> Ir["bf-ir (Perceus SSA IR)"]
    Ir --> Codegen["bf-codegen (Cranelift JIT/AOT)"]
    Codegen --> Rt["bf-rt (libbf_rt + mimalloc)"]
```

---

## Sprint Progress Tracker

- [x] **Sprint 1:** Core Vertical Slice (Scalars, Control Flow, Cranelift JIT & `bf dump` IR Tooling)
- [x] **Sprint 2:** Biased Perceus RC, Strings, Bytes, Collections, CoW `mut` & `std::testing` / Leak Checks
- [x] **Sprint 3:** Nullability (`T?`), Nominal Types, Row Records & `#Tag` Open Variants
- [x] **Sprint 4:** Const Generics `[T; N]`, Heap-Backed Large Arrays, Modules & Closures
- [x] **Sprint 5:** Interfaces, Ordered Coherence, Specificity Dispatch, `dyn` & `std::meta`
- [x] **Sprint 6:** Swift-Style Sidecar Weak Pointers (`Weak[T]`)
- [x] **Sprint 7:** CoW Message-Passing Concurrency (`spawn`, `Thread`, `Inbox`, `Reply`, `mark_shared`)
- [x] **Sprint 8:** Bundles, OS Stdlib & `bf audit` JSON Capability Reporting (`RUNTIME.md`)
- [ ] **Sprint 9:** Rust FFI (`extern "C"`, `repr(C)`, `blowfish-ffi`) & AOT Compilation
- [ ] **Sprint 10:** Full `bf` CLI (`test`, `audit --check`, `lock`, `pack`), Build Cache & End-to-End Verification

---

## Concentric Sprint Roadmap

### Sprint 1 — Core Vertical Slice (Scalars, Control Flow, Cranelift JIT & `bf dump` IR Tooling)
**Goal:** Compile and execute a pure/effectful Blowfish `.bf` program end-to-end via `bf run` on Cranelift JIT, with immediate Perceus IR & Cranelift IR inspection and automated compiler test harnesses.
- **Tasks:**
  1. Initialize Cargo workspace (`bf-diagnostics`, `bf-syntax`, `bf-types`, `bf-hir`, `bf-ir`, `bf-codegen`, `bf-rt`, `bf-cli`).
  2. `bf-syntax`: UTF-8 validation/BOM stripping, `Ident` / `PascalIdent` / `#PascalIdent` lexing, `//` and nestable `/* */` comments, §2.2 line-continuation token filter, recursive-descent + Pratt parser for `fn` / `effect fn`, `let` / `mut`, assignments, blocks, flat 7-level operators (forbidding mixed `and`/`or` without parens, non-assoc comparisons), `if`/`else`, `while`, `loop`/`break`/`continue`, `return`.
  3. `bf-types`: HM inference for numeric/core scalars (`Int`, `Float`, `i8..i128`, `u8..u128`, `isize`, `usize`, `f32`, `f64`, `Bool`, `Char`, `Unit`, `Never`), site-local lossless numeric widening + integer-first join, checked (`try_to_*`) & truncating (`trunc_to_*`) downcasts, pure `fn` vs `effect fn` enforcement (`io` tag).
  4. `bf-hir` & `bf-ir`: Minimal Typed HIR → SSA block-parameter Perceus IR (CFG control flow, scalar ops, left-to-right eval order), canonical Perceus IR pretty-printer, and **Perceus IR Verifier** (SSA dominance, block-param arity/types).
  5. `bf-codegen`, `bf-rt` & `bf-cli`: `cranelift-jit` backend (`Fast` calling convention, `verify_function`), `bf_rt_init`, `io.println` / `io.eprintln`, checked overflow/div-by-zero traps (exit `101`), `main` entry point (`Unit` / `i32` / `Int`), `bf run <file.bf>`, and **`bf dump <ast|hir|perceus|clif> [--fn glob] [--pass pre-opt|post-opt] [--json]`** + `--emit=...`.
  6. Test harness (`tests/`): Golden `.perceus` / `.clif` IR snapshot runner + `// @error` compile-fail directive runner.
- **Verification:** Lexer/parser unit tests (line-continuation, ASI before `(`/`[`, precedence traps), HM widening/purity `// @error` tests, golden Perceus IR & CLIF dump tests, JIT execution tests (arithmetic, recursion, `loop`/`break` value, `Never` divergence, exit `101` on overflow/div-by-zero).

---

### Sprint 2 — Biased Perceus RC, Strings, Bytes, Collections, CoW `mut` & `std::testing` / Leak Checks
**Goal:** Introduce heap memory management (`mimalloc`), core runtime data types, FBIP reuse, value-semantic `mut`, pass-by-pass Perceus IR inspection, and Blowfish's `std::testing` / RC-stats test runner.
- **Tasks:**
  1. `bf-syntax`: Mode-stack string interpolation (`"{expr}"`, `\r\n` → `\n` normalization, `\{`, `\u{...}` scalar validation), `b"..."` literals, `///`/`//!` doc comment attachment, `for` loops & first-class ranges (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`).
  2. `bf-rt`: `mimalloc` allocator integration, 8-byte signed biased header (`header: i64`: `> 0` thread-local non-atomic, `== 0` immortal `.rodata`), `bf_rt_rc_stats_snapshot` debug/test counter hook (`allocs`, `frees`, `live_bytes`, `fbip_reuses`, `sidecars_*`), `Str` (UTF-8, `.len()` bytes), `Bytes` (24B view, $O(1)$ slicing, endian readers, CoW mutation with in-place `truncate`/`clear`), `Vec[T]` (1.5x growth, `push`/`pop`/`get`/`try_get`/`shrink_to_fit`), `Map[K, V]` (SipHash-1-3 seeded at `bf_rt_init`, Float `-0.0`/`NaN` canonicalization), `RawVal[T]`.
  3. `bf-ir`: Borrow inference pass (`owned` vs `borrowed`), Perceus `dup`/`drop` insertion, `is_unique`, FBIP `drop_reuse`/`alloc_reuse`, RC-balance & token-pairing rules in **Perceus IR Verifier**, **`bf dump perceus --pass=pre-rc|post-borrow|post-rc|post-fbip --json`** (emitting per-fn `dup`/`drop`/`fbip_reuse` counts), in-out `mut` multi-value Cranelift returns, disjoint-place & sibling-mutation aliasing checks, CoW snapshot iteration.
  4. Built-in structural `hash`, `==`/`!=`, and universal `to_str` (every type printable + string interpolation).
  5. Testing framework (`std::testing` + `bf test` core): `testing.assert`, `assert_eq`, `assert_ne`, `fail`, `expect_exit`, `rc_stats`, `assert_no_leaks`, and `bf test [path] [--filter pat] [--check-leaks] [--json] [--nocapture]` with worker subprocess isolation.
- **Verification:** `bf dump perceus` pass-by-pass golden IR tests (`pre-rc` → `post-fbip`), `bf test --check-leaks` RC balance & FBIP zero-alloc tests (`testing.rc_stats`), CoW mutation-during-iteration tests, `Bytes` sub-slice CoW isolation tests, interpolation nesting & UTF-8 tests.

---

### Sprint 3 — Nullability (`T?`), Nominal Types, Row Records & `#Tag` Open Variants
**Goal:** Complete Blowfish's core type system: null safety, nominal vs structural records, algebraic variants, pattern matching, and `?` errors.
- **Tasks:**
  1. `bf-types` & `bf-hir`: Flat nullability (`T?? == T?`), `0x0` null-pointer niche vs scalar `{ tag, val }`, bare `null` (`?T?`) inference, `??`, short-circuiting `?.` (fields & methods), flow-sensitive smart-casts (`if x != null`, `and`, early `return`) with `mut` write invalidation.
  2. Nominal `type`, `opaque type` (module boundary visibility), transparent `alias`, `Name { ... }` / `Name(...)` construction, `.inner()`, functional updates (`Name { ..old, f: v }`).
  3. Row-polymorphic records with explicit lacks constraints (`r \ {f}`), optional fields (`field?: T`, redundancy error on syntactic `field?: T?`, generic flattening), non-opaque nominal row reads/updates.
  4. Sigil `#Tag` open structural variants + nominal ADTs, full `match` patterns (literals, negative numbers, `const`, `null`, records, tuples, arrays, or-patterns, guards), exhaustiveness checker, open-variant row narrowing, postfix `?` propagation with structural tag-payload unification.
  5. Stage 3 Monomorphizer: concrete record/variant layout lowering with hybrid `<= 32`B unboxed vs `> 32`B Perceus-boxed representation.
- **Verification:** Row-lacks & optional-field unification tests, smart-cast invalidation tests, `?` propagation & conflicting-tag rejection tests, exhaustiveness & row narrowing tests, `opaque type` encapsulation negative tests.

---

### Sprint 4 — Const Generics `[T; N]`, Heap-Backed Large Arrays, Modules & Closures
**Goal:** Add full polymorphism, fixed-size arrays (stack & Perceus heap), multi-file modules, and closures.
- **Tasks:**
  1. `bf-types` & `bf-hir`: Full HM generalization + explicit `[T, const N: usize]` generics, polymorphic recursion rejection, checked `ConstExpr` evaluator (`E_CONST_EVAL`), immortal `.rodata` `const` items.
  2. Fixed arrays `[T; N]` & `[val; N]` repeat literals: `<= 32`B stack-inline vs `> 32`B Perceus RC heap (`[ header: i64 | data: T[N] ]`) with $O(1)$ pass-by-value, in-place/CoW mutation, and bounds checks.
  3. File = Module loader (`src/**/*.bf`), `use` / `pub use` / `as`, flat associated functions (`fn Type.func`), cross-module UFCS overload merging.
  4. Closures (`fn(...)` / `effect fn(...)`) with immutable CoW value-capture (rejecting outer `mut` writes), higher-order effect polymorphism (`map`/`filter`/`fold`), `Iterable`/`Iterator` (`[#Next(T) | #Done]`).
- **Verification:** Const-generic `[T; N + 1]` / `[T; 0]` / underflow tests, `[u8; 4096]` heap RC & CoW tests, multi-file module visibility & `pub use` tests, closure snapshot & higher-order effect polymorphism tests.

---

### Sprint 5 — Interfaces, Ordered Coherence, Specificity Dispatch, `dyn` & `std::meta`
**Goal:** Implement static & dynamic interface dispatch, nested path-copy CoW, and lightweight `.rodata` runtime metadata.
- **Tasks:**
  1. `interface` & `impl` declarations (super-interfaces, associated types, default methods, pure vs `effect fn` methods).
  2. RFC-2451 Ordered Orphan Rule, row-polymorphic `impl`s, associated-type invariance on specialized impls, `opaque type` exclusion from row impls.
  3. Strict subsumption partial order over `(SelfType, A, ...)` with compile-time ambiguity errors; Stage 2 lexical UFCS vs Stage 3 monomorphized `interface` dispatch + Stage 2 effect-polymorphism for open-row `effect fn` calls.
  4. Standard interfaces: `From` (`.to[T]()`), `Eq`, `Ord`, `Hashable`, `Display`, `Index` / `IndexMut` (`index_modify`) + Stage 4 root-to-leaf nested `Place` path-copy CoW (`state.grid[i].push(5)`).
  5. `dyn Interface` fat pointers (`{ data_ptr, vtable_ptr }`) with closed effect ceilings.
  6. `std::meta` (Option A): lazy immortal `.rodata` `Meta` (`{ name, module, type_name, kind, doc }`), `meta.type_name`/`name`/`doc`/`info`/`field_info`/`module_info`, concrete `dyn Interface` vtable lookup, `--strip-docs` flag.
- **Verification:** Ordered orphan-rule & ambiguity error suite, specialized `effect fn` purity-soundness tests, `grid[i].push(5)` zero-extra-clone test, `dyn Interface` + `std::meta` & `--strip-docs` tests.

**Implementation notes**
- Interface names must be unique across the loaded modules and standard prelude. Duplicate names are diagnosed before dispatch.
- The compilation unit is the local bundle until Sprint 8. Standard interfaces are foreign. Interface implementations are checked across all loaded modules, including specializations declared outside the caller's lexical module.
- Dynamic values use one reference-counted capture environment and a read-only table of concrete metadata and method adapters. The environment owns the concrete drop operation. A mutable method returns its result together with a new object so earlier snapshots remain valid. Cross-thread sharing belongs to Sprint 7.
- Nested vector mutation moves a slot out of the unique parent and restores it after the update. The preallocated grid regression test checks for exactly two allocations, one for each vector.
- Run `cargo test --test sprint5_harness` for the diagnostic, declaration-order, JIT, metadata and leak checks. Run `bf test tests/sprint5 --check-leaks` for the runtime fixtures alone.

---

### Sprint 6 — Swift-Style Sidecar Weak Pointers (`Weak[T]`)
**Goal:** Add zero-fast-path-overhead sidecar weak pointers with separate Perceus IR ops.
- **Tasks:**
  1. Upgrade `header: i64` encoding to bit-63/bit-0 tagging (`> 0` inline non-atomic `+1`/`-1`, `== 0` immortal, `< 0 & even` shared atomic `-2, -4, ...`, `< 0 & odd` tagged `SideTableEntry*`).
  2. `bf-rt`: 24-byte `SideTableEntry { obj_ptr, strong_rc, weak_rc }` with `+1` implicit object weak ref (lock-free deallocation), `bf_rt_side_dup`, `bf_rt_side_drop` (immediate object payload `mi_free`), `bf_rt_weak_new` (CAS install if shared; zero-alloc `(obj_ptr | 1)` for `.rodata`), `bf_rt_weak_dup`, `bf_rt_weak_drop`, `bf_rt_weak_upgrade`.
  3. `bf-types` & `bf-ir`: `std::mem::Weak[T]` target validation (non-null guaranteed heap types only; rejects OS handles/`RawPtr`), 8B `Weak[T]` / 24B `Weak[Bytes]` / 16B `Weak[dyn I]` layouts, `RawVal.write` in-place observer check (`strong_rc == +1`), separate `weak_new`/`weak_dup`/`weak_drop`/`weak_upgrade` IR ops.
- **Verification:** Immediate payload deallocation (no zombie memory), `RawVal` observer update vs CoW on alias, `.rodata` weak refs, `Weak[Bytes]` sub-slice upgrade, `Weak[dyn Interface]` upgrade, `==`/`hash`/`to_str` identity tests.

**Implementation notes**
- The first weak handle installs a single sidecar. Its implicit weak count protects the sidecar while the last strong owner destroys the payload. Shared headers use compare-and-swap for inline updates and installation so neither can overwrite a concurrent tag.
- Perceus releases strong owners after their last use. Keep a strong owner live through any upgrade that must succeed. Only an explicit `RawVal.write` can preserve the identity of an observed unique cell. Ordinary allocation reuse never transfers an observer.
- The runtime supports already-shared headers. Language-level thread handles and graph promotion remain in Sprint 7.
- Run `cargo test --test sprint6_harness` for layouts, diagnostics, Perceus dumps and leak checks. Run `cargo test -p bf-rt --test weak` for concurrent installation, final release and payload accounting.

---

### Sprint 7 — CoW Message-Passing Concurrency (`spawn`, `Thread`, `Inbox`, `Reply`, `mark_shared`)
**Goal:** Implement biased-RC atomic slow paths and typed bounded-mailbox OS-thread concurrency.
- **Tasks:**
  1. `bf-ir` & `bf-codegen`: Biased atomic `dup`/`drop` slow paths (`Relaxed`/`AcqRel`), monomorphized `mark_shared %x, TypeId` (unique `header == 1` fast path, $O(1)$ amortized broadcast, sidecar/`Weak[T]` dual-counter promotion, unique-only OS-handle `internal_hits == rc` check → `AliasedHandleError` exit `101`).
  2. `bf-types` & `bf-rt`: `spawn` / `try_spawn` (fork-join `spawn { ... }` & mailbox `spawn(inbox, cap: N) { ... }`), `Thread[Msg, Ret]` (`send`, `try_send`, `ask`, `ask_timeout`, `close`, `join`, `try_join`), compile-time thread-confined `Inbox[Msg]` (`recv`, `try_recv`, `recv_timeout`, drain on exit), one-shot `Reply[R]` (`#NoReply` on drop), self-join/self-ask `DeadlockError` (`101`), `AlreadyJoinedError` (`101`).
- **Verification:** Multi-thread stress tests (concurrent shared-immutable broadcast + lazy CoW mutation, cross-thread `Weak[T]` CAS upgrade races, bounded mailbox backpressure, `ask_timeout`/`#NoReply`, `Inbox` confinement compile errors, OS handle `AliasedHandleError` test).

**Implementation notes**
- The RC pass marks captures, messages and replies after inserting ownership operations. The worker marks its result after releasing its capture environment and before returning it to the joining thread.
- Run `cargo test -p bf-cli --test sprint7_harness` for language tests, leak checks, IR inspection and subprocess diagnostics. Run `cargo test -p bf-rt --test transfer` for promotion and exclusive transfer tests. These use a real file in a native fixture until the Sprint 8 OS library exposes file handles to Blowfish.

---

### Sprint 8 — Bundles, OS Stdlib & `bf audit` JSON Capability Reporting (`RUNTIME.md`)
**Goal:** Build the bundle resolver, OS standard library (`io`/`fs`/`net`/`proc`/`time`/`rand`), and source-verified `bf audit` JSON capability reporter.
- **Tasks:**
  1. `bf-bundle`: Minimal `bundle.json` parser & validator (Windows reserved names, `app`/`lib`, `dependencies`, `alias`, `ffi`, `test`), `bundle.lock` (with `inferred_effects`, `dev_bundles`, `ffi_lock`), resolver (`path`, `.bfz` ZIP, GitHub sparse index + SHA-256, SemVer major-version coexistence, `E_DEP_CYCLE`).
  2. Whole-bundle `bf audit` analyzer: infer `direct_effects` (including uncalled functions, closures inside pure functions, first-class stdlib refs, excluding pure effect-polymorphic HOFs and pure `pub extern "C" fn`), `transitive_effects`, per-effect stdlib `ops`, statically-known literal targets (or `"<dynamic>"`), call sites (`file:line`, `fn`), and `ffi` (`extern_c`, `rust_bridge` SHA-256, `rust_crates`, `c_libs`, `build.rs` surface) / `proc` summary flags.
  3. Deterministic JSON report emitter (`bf audit [-o audit.json]`) + optional baseline drift check (`bf audit --check baseline.json`, ignoring line-number shifts in `sites`).
  4. `bf-rt` & `std` OS wrappers: `std::io` (`stdin`/`stdout`/`stderr`, `env_get`, `exit(0..=99)` + `InvalidExitCode`, `main(args: Vec[Str])`), `std::fs`, `std::net` (DNS, TCP/UDP), `std::proc`, `std::time`, `std::rand` returning clean Blowfish variant errors (`#IoError`, `#NotFound`, `#Timeout`, etc.).
- **Verification:** Resolver & SemVer diamond/major-coexistence/cycle tests, `bf audit` JSON determinism & hidden-closure detection tests, `bf audit --check` drift-detection tests (pure dep gaining `net`/`ffi`), and `io`/`fs`/`net`/`proc`/`time`/`rand` runtime integration tests.

**Implementation notes**
- `bf-bundle` resolves source packages and prepares a distinct module namespace per resolved identity. The CLI accepts bundle directories and archives, generates reproducible archives, and supports `lock`, `audit`, `audit --check` and locked verification. Configure a registry base under `registries` for online resolution.
- OS calls share a descriptor-based ABI. Files, TCP/UDP resources and processes participate in exclusive transfer checks. See `RUNTIME.md` §7.3 for call signatures.
- Run `cargo test -p bf-bundle --test resolver`, `cargo test -p bf-cli --test sprint8_harness` and `bf test tests/sprint8 --check-leaks`. The fixtures use local sparse indexes, temporary directories and loopback sockets. Sprint 9 adds native linking and foreign calls.

---

### Sprint 9 — Rust FFI (`extern "C"`, `repr(C)`, `blowfish-ffi`) & AOT Compilation
**Goal:** Enable C/Rust interoperability and standalone AOT native binaries / staticlibs.
- **Tasks:**
  1. `bf-types` & `bf-codegen`: `repr(C)` layout (inline nested `[T; N]`, `payload_ptr = ptr + 8`), `extern "C"` by-value / `ref` / `mut` C-ABI lowering (`WindowsFastcall` / `SystemV` / `AAPCS64`), `Bool` normalization, `RawPtr[T]`/`RawPtr[T]?`, `pub extern "C" fn` exports + `--staticlib` `bf_rt_init()`.
  2. `bf-bundle` (`blowfish-ffi`): Synthesize Cargo shim crate from `ffi.rust_crates` + namespaced `rust_bridge` (`extern "rust" from "bridge"`), `catch_unwind` → `bf_rt_panic`, `BfStr`/`BfBytes`/`BfResult` marshaling, `ffi_lock` pinning, Windows/cross-platform JIT `cdylib` `BfRtVtable` (`__bf_ffi_init`) and AOT `staticlib`.
  3. `bf-codegen`: `cranelift-object` AOT object emission + native linker driver (`bf build`, `--release`, `--staticlib`, `--checked-overflow`, `--strip-docs`).
- **Verification:** C-ABI struct pass/mutate/return tests, Rust crate + `rust_bridge` JIT & AOT interop tests, Rust panic-across-FFI `catch_unwind` exit `101` test, Rust host linking a `--staticlib` Blowfish library.

**Implementation notes**
- The JIT and object emitter share Cranelift lowering. AOT programs recreate type descriptors from embedded metadata at startup on first use. Both paths use the host Rust compiler for C ABI classification.
- See [the bridge example](tests/sprint9/bridge) and [the Rust host](tests/sprint9/host.rs). Run `cargo test -p bf-cli --test sprint9_harness` and repeat with `--release`. Tests exercise both directions of the ABI, isolated dependencies, lock drift, inline layout, leak checks, panic exits and checked arithmetic.

---

### Sprint 10 — Full `bf` CLI (`test`, `dump asm`, `audit --check`, `lock`, `pack`), Build Cache & End-to-End Verification
**Goal:** Complete the developer toolchain and verify both reference programs end-to-end.
- **Tasks:**
  1. `bf test` bundle integration: `dev_dependencies`, `--locked`, `tests/*_test.bf` `pub`-only enforcement across multi-bundle graphs.
  2. `bf dump asm` (Cranelift native disassembly output), `bf lock`, `bf pack` (reproducible `.bfz` stripping `tests/`), `--locked` lockfile enforcement on `build` / `audit` / `test`.
  3. Content-addressed build cache (`~/.blowfish/cache/`).
  4. Compile, inspect (`bf dump perceus` / `clif`), audit (`bf audit --check`), test (`bf test --check-leaks --json`), pack, and run the complete [LANGUAGE.md §10](./LANGUAGE.md) and [RUNTIME.md §9](./RUNTIME.md) reference examples + final stress-test sweep.
- **Verification:** Full `cargo test --workspace`, `bf test --check-leaks --locked`, `bf dump perceus --json` regression assertions, `bf audit --check`, `bf pack` + `.bfz` run, and standalone AOT binary execution tests on Windows.

**Implementation notes**
- `bf dump` supports individual sources, bundle directories and archives. Native assembly comes from Cranelift's machine code buffer. Inspection stops before linking foreign code.
- Package tests use their own module namespace and import public APIs. Production archives omit test configuration, fixtures and development pins. The build cache is documented in [RUNTIME.md §6.4](RUNTIME.md#64-content-addressed-build-cache).
- The [Sprint 10 fixtures](tests/sprint10) exercise both reference programs. Run `cargo test --workspace --locked` and `cargo test --release --locked -p bf-cli --test sprint10_harness`. The harness includes a local registry, loopback HTTP, concurrent cache writers, truncated entries and lock drift.
