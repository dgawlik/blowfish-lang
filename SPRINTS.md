# Blowfish Implementation Plan (`SPRINTS.md`)

> **Specs Covered:** [LANGUAGE.md](./LANGUAGE.md) (Round 11) & [RUNTIME.md](./RUNTIME.md) (Round 8)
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
│   ├── bf-ir/                  # Stage 4 SSA Block-Parameter Perceus IR, Borrow Inference, Biased RC, FBIP, `Weak`, `mark_shared`
│   ├── bf-codegen/             # Stage 5 Cranelift Backend (JIT + AOT Object), `.rodata` `POLICY_TABLE` & `Meta`, C-ABI Linker
│   ├── bf-rt/                  # `libbf_rt` (`mimalloc`, biased RC + 24B SideTable, Str/Bytes/Vec/Map/RawVal/Weak, Threads, Guards)
│   ├── bf-bundle/              # `bundle.json`/`bundle.lock`, Resolver (`path`/`.bfz`/GitHub sparse), 3-Phase Auditor, `blowfish-ffi`
│   └── bf-cli/                 # Single `bf` binary (`run`, `build`, `test`, `audit`, `lock`, `pack`) + build cache
├── std/                        # Standard library `.bf` interfaces & wrappers
└── tests/                      # End-to-end `.bf` integration & adversarial security/stress test suites
```

```mermaid
flowchart LR
    Src[".bf + bundle.json"] --> Syntax["bf-syntax (Lexer/Parser)"]
    Syntax --> Types["bf-types (HM + Effects)"]
    Types --> Audit["bf-bundle (3-Phase Audit)"]
    Audit --> Hir["bf-hir (Monomorphizer)"]
    Hir --> Ir["bf-ir (Perceus SSA IR)"]
    Ir --> Codegen["bf-codegen (Cranelift JIT/AOT)"]
    Codegen --> Rt["bf-rt (libbf_rt + mimalloc)"]
```

---

## Sprint Progress Tracker

- [ ] **Sprint 1:** Core Vertical Slice (Scalars, Control Flow & Cranelift JIT)
- [ ] **Sprint 2:** Biased Perceus RC, Strings, Bytes, Collections & CoW `mut`
- [ ] **Sprint 3:** Nullability (`T?`), Nominal Types, Row Records & `#Tag` Open Variants
- [ ] **Sprint 4:** Const Generics `[T; N]`, Heap-Backed Large Arrays, Modules & Closures
- [ ] **Sprint 5:** Interfaces, Ordered Coherence, Specificity Dispatch, `dyn` & `std::meta`
- [ ] **Sprint 6:** Swift-Style Sidecar Weak Pointers (`Weak[T]`)
- [ ] **Sprint 7:** CoW Message-Passing Concurrency (`spawn`, `Thread`, `Inbox`, `Reply`, `mark_shared`)
- [ ] **Sprint 8:** Bundles, 3-Phase Static Auditor & Capability Sandbox (`RUNTIME.md`)
- [ ] **Sprint 9:** Rust FFI (`extern "C"`, `repr(C)`, `blowfish-ffi`) & AOT Compilation
- [ ] **Sprint 10:** Full `bf` CLI (`test`, `audit`, `lock`, `pack`), Profiles, Build Cache & End-to-End Verification

---

## Concentric Sprint Roadmap

### Sprint 1 — Core Vertical Slice (Scalars, Control Flow & Cranelift JIT)
**Goal:** Compile and execute a pure/effectful Blowfish `.bf` program end-to-end via `bf run` on Cranelift JIT.
- **Tasks:**
  1. Initialize Cargo workspace (`bf-diagnostics`, `bf-syntax`, `bf-types`, `bf-hir`, `bf-ir`, `bf-codegen`, `bf-rt`, `bf-cli`).
  2. `bf-syntax`: UTF-8 validation/BOM stripping, `Ident` / `PascalIdent` / `#PascalIdent` lexing, `//` and nestable `/* */` comments, §2.2 line-continuation token filter, recursive-descent + Pratt parser for `fn` / `effect fn`, `let` / `mut`, assignments, blocks, flat 7-level operators (forbidding mixed `and`/`or` without parens, non-assoc comparisons), `if`/`else`, `while`, `loop`/`break`/`continue`, `return`.
  3. `bf-types`: HM inference for numeric/core scalars (`Int`, `Float`, `i8..i128`, `u8..u128`, `isize`, `usize`, `f32`, `f64`, `Bool`, `Char`, `Unit`, `Never`), site-local lossless numeric widening + integer-first join, checked (`try_to_*`) & truncating (`trunc_to_*`) downcasts, pure `fn` vs `effect fn` enforcement (`io` tag).
  4. `bf-hir` & `bf-ir`: Minimal Typed HIR → SSA block-parameter Perceus IR (CFG control flow, scalar ops, left-to-right eval order).
  5. `bf-codegen` & `bf-rt`: `cranelift-jit` backend (`Fast` calling convention), `bf_rt_init`, `io.println` / `io.eprintln`, checked overflow/div-by-zero traps (exit `101`), `main` entry point (`Unit` / `i32` / `Int`), `bf run <file.bf>`.
- **Verification:** Lexer/parser unit tests (line-continuation, ASI before `(`/`[`, precedence traps), HM widening/purity tests, JIT execution tests (arithmetic, recursion, `loop`/`break` value, `Never` divergence, exit `101` on overflow/div-by-zero).

---

### Sprint 2 — Biased Perceus RC, Strings, Bytes, Collections & CoW `mut`
**Goal:** Introduce heap memory management (`mimalloc`), core runtime data types, FBIP reuse, and value-semantic `mut`.
- **Tasks:**
  1. `bf-syntax`: Mode-stack string interpolation (`"{expr}"`, `\r\n` → `\n` normalization, `\{`, `\u{...}` scalar validation), `b"..."` literals, `///`/`//!` doc comment attachment, `for` loops & first-class ranges (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`).
  2. `bf-rt`: `mimalloc` allocator integration, 8-byte signed biased header (`header: i64`: `> 0` thread-local non-atomic, `== 0` immortal `.rodata`), `Str` (UTF-8, `.len()` bytes), `Bytes` (24B view, $O(1)$ slicing, endian readers, CoW mutation with in-place `truncate`/`clear`), `Vec[T]` (1.5x growth, `push`/`pop`/`get`/`try_get`/`shrink_to_fit`), `Map[K, V]` (SipHash-1-3 seeded at `bf_rt_init`, Float `-0.0`/`NaN` canonicalization), `RawVal[T]`.
  3. `bf-ir`: Borrow inference pass (`owned` vs `borrowed`), Perceus `dup`/`drop` insertion, `is_unique`, FBIP `drop_reuse`/`alloc_reuse`, in-out `mut` multi-value Cranelift returns, disjoint-place & sibling-mutation aliasing checks, CoW snapshot iteration.
  4. Built-in structural `hash`, `==`/`!=`, and universal `to_str` (every type printable + string interpolation).
- **Verification:** RC balance/zero-leak debug allocator tests, FBIP reuse zero-allocation checks, CoW mutation-during-iteration tests, `Bytes` sub-slice CoW isolation tests, interpolation nesting & UTF-8 tests.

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

---

### Sprint 6 — Swift-Style Sidecar Weak Pointers (`Weak[T]`)
**Goal:** Add zero-fast-path-overhead sidecar weak pointers with separate Perceus IR ops.
- **Tasks:**
  1. Upgrade `header: i64` encoding to bit-63/bit-0 tagging (`> 0` inline non-atomic `+1`/`-1`, `== 0` immortal, `< 0 & even` shared atomic `-2, -4, ...`, `< 0 & odd` tagged `SideTableEntry*`).
  2. `bf-rt`: 24-byte `SideTableEntry { obj_ptr, strong_rc, weak_rc }` with `+1` implicit object weak ref (lock-free deallocation), `bf_rt_side_dup`, `bf_rt_side_drop` (immediate object payload `mi_free`), `bf_rt_weak_new` (CAS install if shared; zero-alloc `(obj_ptr | 1)` for `.rodata`), `bf_rt_weak_dup`, `bf_rt_weak_drop`, `bf_rt_weak_upgrade`.
  3. `bf-types` & `bf-ir`: `std::mem::Weak[T]` target validation (non-null guaranteed heap types only; rejects OS handles/`RawPtr`), 8B `Weak[T]` / 24B `Weak[Bytes]` / 16B `Weak[dyn I]` layouts, `RawVal.write` in-place observer check (`strong_rc == +1`), separate `weak_new`/`weak_dup`/`weak_drop`/`weak_upgrade` IR ops.
- **Verification:** Immediate payload deallocation (no zombie memory), `RawVal` observer update vs CoW on alias, `.rodata` weak refs, `Weak[Bytes]` sub-slice upgrade, `Weak[dyn Interface]` upgrade, `==`/`hash`/`to_str` identity tests.

---

### Sprint 7 — CoW Message-Passing Concurrency (`spawn`, `Thread`, `Inbox`, `Reply`, `mark_shared`)
**Goal:** Implement biased-RC atomic slow paths and typed bounded-mailbox OS-thread concurrency.
- **Tasks:**
  1. `bf-ir` & `bf-codegen`: Biased atomic `dup`/`drop` slow paths (`Relaxed`/`AcqRel`), monomorphized `mark_shared %x, TypeId` (unique `header == 1` fast path, $O(1)$ amortized broadcast, sidecar/`Weak[T]` dual-counter promotion, unique-only OS-handle `internal_hits == rc` check → `AliasedHandleError` exit `101`).
  2. `bf-types` & `bf-rt`: `spawn` / `try_spawn` (fork-join `spawn { ... }` & mailbox `spawn(inbox, cap: N) { ... }`), `Thread[Msg, Ret]` (`send`, `try_send`, `ask`, `ask_timeout`, `close`, `join`, `try_join`), compile-time thread-confined `Inbox[Msg]` (`recv`, `try_recv`, `recv_timeout`, drain on exit), one-shot `Reply[R]` (`#NoReply` on drop), self-join/self-ask `DeadlockError` (`101`), `AlreadyJoinedError` (`101`).
- **Verification:** Multi-thread stress tests (concurrent shared-immutable broadcast + lazy CoW mutation, cross-thread `Weak[T]` CAS upgrade races, bounded mailbox backpressure, `ask_timeout`/`#NoReply`, `Inbox` confinement compile errors, OS handle `AliasedHandleError` test).

---

### Sprint 8 — Bundles, 3-Phase Static Auditor & Capability Sandbox (`RUNTIME.md`)
**Goal:** Build the bundle resolver, static effect auditor, `.rodata` `POLICY_TABLE`, and all runtime capability guards.
- **Tasks:**
  1. `bf-bundle`: `bundle.json` schema validation (Windows reserved names, `app`/`lib`, `effects`, `dependencies`, `alias`, `profiles`, `test`), `bundle.lock` (including `dev_bundles`), resolver (`path`, `.bfz` ZIP, GitHub sparse index + SHA-256, SemVer major-version coexistence, `E_DEP_CYCLE`).
  2. 3-Phase Static Effect Auditor: Phase 1 whole-bundle `DirectEffects` + static `io.{stdin,stdout,stderr,exit}`; Phase 2 `$caller` binding & diamond specialization (forbidding `$caller`-dependent effectful `impl`s); Phase 3 strict-match & transitive ceiling lattice (`io`, `fs`, `net`, `proc`, `conc` tree-additive `max_threads` + `max_mailbox_len`, `time`, `rand`, `ffi`).
  3. Stage 4/5: Lexical `BundleId` injection + immutable `.rodata` `POLICY_TABLE` (`BfPolicyTable`, `BfBundlePolicy`, `BfFsRule`, `BfNetRule`, `BfProcRule`) + `bf_rt_init` (`STARTUP_CWD`, `FS_ROOT_HANDLES`, `ACTIVE_THREADS`).
  4. `bf-rt` guards:
     - `io`: `env_get`, `exit(0..=99)` + `InvalidExitCode`, explicit `main(args: Vec[Str])`.
     - `fs`: `kind: dir|file`, TOCTOU-safe `openat`/`O_NOFOLLOW` (Unix) & `GetFinalPathNameByHandleW` (Windows), root-delete/rename guard, `"optional": true`, symlink/hardlink ban, Windows ADS/UNC/device-name/trailing-dot-space/`\` rejection.
     - `net`: RFC-6125 single-label wildcard DNS, single-resolve + IPv4-mapped IPv6 + full `deny_private_ips` SSRF ranges, `connect` vs `bind` separation, port `0`, UDP `send_to`.
     - `proc`: `PATH` excluding Windows CWD, `env_clear`, forwarded env allowlist, stdio modes.
     - `conc`/`time`/`rand`: `#PermissionDenied`/`#QuotaExceeded` vs `"on_violation": "panic"` (exit `102`, downward subtree propagation).
- **Verification:** Adversarial security test suite (path traversal, symlink escape, Windows `CON`/`NUL`/ADS, SSRF loopback/`0.0.0.0`/ULA/CGNAT/IPv4-mapped IPv6, diamond `$caller` isolation, transitive ceiling escalation rejection, `on_violation: "panic"` exit `102`, startup exit `103`).

---

### Sprint 9 — Rust FFI (`extern "C"`, `repr(C)`, `blowfish-ffi`) & AOT Compilation
**Goal:** Enable C/Rust interoperability and standalone AOT native binaries / staticlibs.
- **Tasks:**
  1. `bf-types` & `bf-codegen`: `repr(C)` layout (inline nested `[T; N]`, `payload_ptr = ptr + 8`), `extern "C"` by-value / `ref` / `mut` C-ABI lowering (`WindowsFastcall` / `SystemV` / `AAPCS64`), `Bool` normalization, `RawPtr[T]`/`RawPtr[T]?`, `pub extern "C" fn` exports + `--staticlib` `bf_rt_init()`.
  2. `bf-bundle` (`blowfish-ffi`): Synthesize Cargo shim crate from `ffi.rust_crates` + namespaced `rust_bridge` (`extern "rust" from "bridge"`), `catch_unwind` → `bf_rt_panic`, `BfStr`/`BfBytes`/`BfResult` marshaling, `ffi_lock` pinning, Windows/cross-platform JIT `cdylib` `BfRtVtable` (`__bf_ffi_init`) and AOT `staticlib`.
  3. `bf-codegen`: `cranelift-object` AOT object emission + native linker driver (`bf build`, `--release`, `--staticlib`, `--checked-overflow`, `--strip-docs`).
- **Verification:** C-ABI struct pass/mutate/return tests, Rust crate + `rust_bridge` JIT & AOT interop tests, Rust panic-across-FFI `catch_unwind` exit `101` test, Rust host linking a `--staticlib` Blowfish library.

---

### Sprint 10 — Full `bf` CLI (`test`, `audit`, `lock`, `pack`), Profiles, Build Cache & End-to-End Verification
**Goal:** Complete the developer toolchain and verify both reference programs end-to-end.
- **Tasks:**
  1. `bf test`: `tests/*_test.bf` discovery (`pub`-only visibility), `test.effects` / `test.bind_caller` / `test.dependencies_allow_effects` / `dev_dependencies`, `--profile` overlay precedence, subprocess isolation + `std::testing::expect_exit`.
  2. `bf audit [--profile P | --all-profiles] [--locked] [--json]` (with `ffi`/`proc`/`build.rs` warnings), `bf lock`, `bf pack` (reproducible `.bfz` stripping `tests/`).
  3. Content-addressed build cache (`~/.blowfish/cache/`, pure function deduplication across `policy_hash`).
  4. Compile, audit, test, pack, and run the complete [LANGUAGE.md §10](./LANGUAGE.md) and [RUNTIME.md §10](./RUNTIME.md) reference examples + final stress-test sweep.
- **Verification:** Full `cargo test --workspace`, `bf test --locked`, `bf audit --all-profiles`, `bf pack` + `.bfz` run, and standalone AOT binary execution tests on Windows.
