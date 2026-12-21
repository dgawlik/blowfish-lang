# Blowfish Internals — Architecture & Codebase Map

> **Documented Commit:** `2cb102f` (Blowfish `0.4.0`)
> **In-Scope Coverage:** **84 / 84 source files** (`72,330` total lines: 67 Rust files across 13 crates, 11 `stdlib/*.bf` modules, 6 `vscode/src/*.ts` files; tests and build/generated artifacts excluded)
> **Audience:** Human compiler, runtime, and systems engineers onboarding to or auditing Blowfish

---

## 1. High-Level Architecture

Blowfish compiles `.bf` source files and versioned bundles through a five-stage pipeline into either in-memory JIT code (`cranelift-jit`) or Cargo-free standalone native executables and C ABI static libraries (`cranelift-object` + bundled `rust-lld` / `zig`), backed by a `mimalloc`-based biased Perceus reference-counting runtime (`bf-rt`).

```mermaid
flowchart TD
    SRC["Source (.bf) + bundle.json / .bfz"] --> BUNDLE["bf-bundle (resolve, stage, cache, audit)"]
    SRC --> STDLIB["bf-stdlib (11 embedded stdlib/*.bf)"]
    BUNDLE --> SYN["Stage 1: bf-syntax (lexer, ASI, parser -> AST)"]
    STDLIB --> SYN
    DIAG["bf-diagnostics (SourceDb, Span, DiagnosticBag)"] -.-> SYN
    DIAG -.-> TYPES
    SYN --> TYPES["Stage 2 & 3: bf-types (HM, rows, interfaces, meta/reflect, mono)"]
    TYPES --> HIR["bf-hir (Concrete Typed HIR + 32B Hybrid Layouts)"]
    HIR --> IR["Stage 4: bf-ir (SSA Lowering -> Borrow -> Perceus RC -> FBIP -> Verifier)"]
    IR --> CG["Stage 5: bf-codegen (Cranelift JIT / AOT + Direct Native C ABI)"]
    CG --> RT["bf-rt (mimalloc, Biased RC, Weak Sidecars, CoW Collections, Mailboxes, TLS)"]
    RT --> STANDALONE["bf-standalone (libbf_standalone.a)"]
    RT --> STATICLIB["bf-staticlib (bf_staticlib.lib / .a)"]
    CG --> CLI["bf-cli (run, build, test, dump, lock, pack, audit, bridge)"]
    TYPES --> ANALYZER["bf-analyzer (JSON-lines IDE worker)"]
    ANALYZER <--> VSCODE["vscode/src (LSP Server + Workspace/Archive Indexer)"]
```

### Five-Stage Compilation Pipeline

| Stage | Crate(s) | Input → Output | Key Responsibilities |
| --- | --- | --- | --- |
| **Stage 1** | `bf-diagnostics`, `bf-syntax`, `bf-stdlib` | UTF-8 bytes → `ast::Program` | Mode-stack interpolation lexing, §2.2 ASI filtering, `.spawn` contextual re-lexing, 7-level expression parser, LL(2) record/generic disambiguation, transitive `std::*` module loading |
| **Stage 2** | `bf-types` (Passes 0–3, 5) | `ModuleInput[]` → Typed AST (`TypedBlock[]`) | Fixed-point `use`/`pub use`, `impl` desugaring & RFC-2451 coherence, Tarjan call SCCs, HM + Rémy row/lacks + effect unification, lossless widening & smart-casts, Maranget exhaustiveness, `std::meta` validation, root-`LocalId` `mut` aliasing |
| **Stage 3** | `bf-types::mono`, `bf-hir` | Typed AST → `HirProgram` | Worklist monomorphization, tie-the-knot recursive nominal interning, `std::meta` structural reflection expansion, most-specific interface & `dyn` vtable dispatch, post-mono effect closure, deterministic `FnId` remapping, 32B inline vs Perceus-boxed layout finalization |
| **Stage 4** | `bf-ir` | `HirProgram` → Verified `IrModule` | HIR-to-SSA lowering (`PreRc`), Koka/Lean borrow inference (`PostBorrow`), liveness-guided Perceus `dup`/`drop`/`Weak*`/`MarkShared` insertion (`PostRc`), FBIP `Drop`+`Alloc` fusion & `RawVal` observer writes (`PostFbip`), SSA/RC/token/handle verifier |
| **Stage 5** | `bf-codegen`, `bf-rt`, `bf-cli` | `IrModule` → Native Code | Cranelift `Fast` multi-return lowering, biased RC inline fast paths, immortal `.rodata`, `TypeOpsArena`/`bf_program_metadata`, direct native C ABI (`foreign.rs`), Cargo-free `rust-lld`/`zig` linking (`native.rs`), optional `extern "rust"` Cargo shim (`bridge.rs`) |

---

## 2. Suggested Reading Order

- **New to the codebase (Big Picture):** Start with [01 — Compile & Run (JIT)](flows/01-compile-and-run-jit.md), then [03 — Typecheck & Monomorphization](flows/03-typecheck-and-mono.md), then [04 — Perceus RC & CoW](flows/04-perceus-rc-and-cow.md).
- **Frontend & Type System Engineers:** [bf-syntax](components/frontend/bf-syntax.md) → [typechecker-core](components/types/typechecker-core.md) → [interfaces](components/types/interfaces.md) → [patterns](components/types/patterns.md) → [meta-and-reflection](components/types/meta-and-reflection.md) → [monomorphizer](components/types/monomorphizer.md) → [bf-hir](components/types/bf-hir.md).
- **Mid-End, Memory & Codegen Engineers:** [ir-representation-and-verifier](components/perceus-ir/ir-representation-and-verifier.md) → [borrow-rc-fbip-passes](components/perceus-ir/borrow-rc-fbip-passes.md) → [cranelift-codegen](components/codegen/cranelift-codegen.md) → [memory-rc-weak-and-typeops](components/runtime/memory-rc-weak-and-typeops.md) → [collections-and-buffers](components/runtime/collections-and-buffers.md).
- **Concurrency, FFI & Systems Engineers:** [05 — Concurrency & Mailboxes](flows/05-concurrency-mailbox.md) → [06 — FFI C ABI & Rust Bridge](flows/06-ffi-c-abi-and-rust.md) → [native-c-abi-foreign](components/codegen/native-c-abi-foreign.md) → [concurrency-os-tls-and-archives](components/runtime/concurrency-os-tls-and-archives.md).
- **Tooling, Packages, Stdlib & IDE Engineers:** [07 — Packages & Audit](flows/07-packages-and-audit.md) → [08 — IDE Analyzer Flow](flows/08-ide-analyzer-flow.md) → [bf-bundle](components/tooling/bf-bundle.md) → [bf-cli](components/tooling/bf-cli.md) → [text-http-and-json](components/stdlib/text-http-and-json.md) → [extension-and-lsp](components/vscode/extension-and-lsp.md).

---

## 3. Engineering Glossary

- **Biased Signed RC (`header: i64`):** 8-byte header prepended to every heap-boxed Blowfish value. `header > 0` is thread-local non-atomic RC (`1, 2, ...`); `header == 0` is immortal `.rodata`; `header < 0 && (header & 1) == 0` is cross-thread shared-immutable atomic RC (`-2, -4, ...`); `header < 0 && (header & 1) == 1` is a tagged pointer to a lazily allocated 24-byte `SideTableEntry`.
- **Sidecar (`SideTableEntry`):** 24-byte `{ obj_ptr, strong_rc, weak_rc }` table lazily attached on first `Weak.new(x)` (never uninstalled). Frees `obj_ptr` immediately on `strong_rc == 0` (zero zombie memory) and frees itself when `weak_rc == 0`.
- **FBIP (Functional But In-Place):** Stage 4 optimization (`fbip.rs`) pairing a `Drop` with a subsequent compatible `Alloc*` into `DropReuse` + `AllocReuse*`, reusing unique (`header == 1`) allocations with zero allocator calls.
- **`RawVal` Observer Write:** Special FBIP path (`observer_unique`) allowing `RawVal.write` to mutate in place even when a sidecar is attached as long as thread-local `strong_rc == +1`, so single-thread `Weak[RawVal[T]]` observers see updated values without permitting reference cycles.
- **`mark_shared` (`transfer.rs`):** Two-phase cross-thread graph walker that keeps unique pure graphs thread-local (`header == 1`), promotes aliased pure subgraphs to shared-immutable atomic (`-(2 * rc)`), flips attached sidecars atomic, and enforces exclusive ownership (`internal_hits == rc`) on OS handles or traps with `AliasedHandleError` (exit `101`).
- **`TypeOps` / `TypeOpsArena` / `NativeDescriptors`:** Runtime type descriptor vtables (`drop`, `eq`, `hash`, `to_str`, `mark_shared`, `size`, `align`) used by generic containers (`Vec`, `Map`), boxed records/variants, and `dyn` dispatch. Built directly in-memory under JIT (`TypeOpsArena`), or deserialized lazily on first access from exported `bf_program_metadata` JSON under AOT/staticlib (`NativeDescriptors::load`).
- **32-Byte Inline Threshold (`UNBOXED_MAX_BYTES`):** Records, tuples, non-recursive variants, and fixed arrays `<= 32` bytes live unboxed on the stack/registers; larger aggregates (`> 32`B) and recursive nominals are Perceus-boxed on the heap (except inline `repr(C)` fields).
- **Row Lacks Constraint (`r \ {f}`):** Rémy-style negative constraint on an open record row variable ensuring row extension `{ ..r, f: v }` cannot introduce duplicate fields.
- **Monomorphized Structural Reflection (`meta.dispatch`, `map_fields`, etc.):** Zero-RTTI reflection expanded in Stage 3 (`mono/reflect.rs`) directly into ordinary HIR calls to local module visitors once `T` is concrete.
- **Bundle Staging (`bf_bundle_<i>`):** Namespace isolation pass (`stage.rs`) rewriting cross-bundle `use` imports in reverse byte-offset order so multiple packages can share module filenames without colliding in `bf-types`.
- **`BfRtVtable` (`ffi_api.rs`):** Function-pointer table passed from `bf-cli` into JIT-loaded `extern "rust"` `cdylib` shims via `__bf_ffi_init(&bf_rt::FFI_API)` so foreign Rust code allocates `BfStr`/`BfBytes` and panics through the host Blowfish runtime across DLL boundaries.
- **`WorkerLease` (`bf-codegen`):** Global lease preventing `CompiledJit` from unmapping JIT executable memory while detached `spawn` OS threads are still running inside JITted code.

---

## 4. End-to-End Flows (`internals/flows/`)

| # | Flow Document | Scope |
| --- | --- | --- |
| 01 | [01-compile-and-run-jit.md](flows/01-compile-and-run-jit.md) | `bf run` & `bf test` (`__run-test` / `__run-thunk`): CLI 16 MiB stack → parse → typecheck → Perceus IR → Cranelift JIT → exit & leak check |
| 02 | [02-aot-and-staticlib.md](flows/02-aot-and-staticlib.md) | `bf build` & `--staticlib`: Cargo-free `rust-lld`/`zig` standalone linking, `bf_program_metadata` + `NativeDescriptors`, Cargo fallback |
| 03 | [03-typecheck-and-mono.md](flows/03-typecheck-and-mono.md) | Stage 2 HM/rows/interfaces/Maranget + Stage 3 worklist mono, `std::meta` reflection (`json.decode[User]` trace), and HIR layout finalization |
| 04 | [04-perceus-rc-and-cow.md](flows/04-perceus-rc-and-cow.md) | Full heap lifecycle: SSA lowering, borrow fixpoint, Perceus RC, FBIP fusion, verifier, Cranelift inline fast path, `SideTableEntry`, CoW, `rc_stats` |
| 05 | [05-concurrency-mailbox.md](flows/05-concurrency-mailbox.md) | `spawn`/`try_spawn`, inferred mailbox rows, `ask_timeout`/`Reply`, `WorkerLease`, `mark_shared` graph walk, OS handle exclusivity & TLS |
| 06 | [06-ffi-c-abi-and-rust.md](flows/06-ffi-c-abi-and-rust.md) | Direct Cranelift native C ABI (`foreign.rs`: SystemV/WindowsFastcall/AAPCS64) & automated `extern "rust"` Cargo shim (`bridge.rs`/`abi.rs`/`BfRtVtable`) |
| 07 | [07-packages-and-audit.md](flows/07-packages-and-audit.md) | `bf lock` fixed-point resolver, `.bfz` packing & sparse registries, `bf_bundle_<i>` staging, `BF_COMPILER_ID` cache, `bf audit` capability scanning & drift diff |
| 08 | [08-ide-analyzer-flow.md](flows/08-ide-analyzer-flow.md) | Keystroke → VS Code/Antigravity LSP (`server.ts`/`workspace.ts`/`indexer.ts`/`features.ts`/`analyzer.ts`) ↔ `bf-analyzer` JSON-lines → UTF-16 diagnostics/hover/completions |

---

## 5. Component Deep Dives (`internals/components/`)

- **Frontend:** [bf-diagnostics](components/frontend/bf-diagnostics.md) · [bf-syntax](components/frontend/bf-syntax.md) · [bf-stdlib](components/frontend/bf-stdlib.md)
- **Type System & HIR:** [typechecker-core](components/types/typechecker-core.md) · [widening-smartcast-const](components/types/widening-smartcast-const.md) · [builtins](components/types/builtins.md) · [patterns](components/types/patterns.md) · [aliasing-and-overload](components/types/aliasing-and-overload.md) · [interfaces](components/types/interfaces.md) · [meta-and-reflection](components/types/meta-and-reflection.md) · [monomorphizer](components/types/monomorphizer.md) · [ffi-os-concurrency-types](components/types/ffi-os-concurrency-types.md) · [bf-hir](components/types/bf-hir.md)
- **Perceus IR:** [ir-representation-and-verifier](components/perceus-ir/ir-representation-and-verifier.md) · [hir-to-ir-lowering](components/perceus-ir/hir-to-ir-lowering.md) · [borrow-rc-fbip-passes](components/perceus-ir/borrow-rc-fbip-passes.md)
- **Codegen:** [cranelift-codegen](components/codegen/cranelift-codegen.md) · [layout-and-rt-abi](components/codegen/layout-and-rt-abi.md) · [native-c-abi-foreign](components/codegen/native-c-abi-foreign.md)
- **Runtime:** [memory-rc-weak-and-typeops](components/runtime/memory-rc-weak-and-typeops.md) · [collections-and-buffers](components/runtime/collections-and-buffers.md) · [concurrency-os-tls-and-archives](components/runtime/concurrency-os-tls-and-archives.md)
- **Tooling:** [bf-bundle](components/tooling/bf-bundle.md) · [bf-cli](components/tooling/bf-cli.md) · [bf-analyzer](components/tooling/bf-analyzer.md)
- **Standard Library:** [overview-and-os-modules](components/stdlib/overview-and-os-modules.md) · [text-http-and-json](components/stdlib/text-http-and-json.md)
- **IDE Extension:** [extension-and-lsp](components/vscode/extension-and-lsp.md)

---

## 6. Complete Source Coverage Table (84 / 84 Files)

Every in-scope file under `crates/*/src/`, `stdlib/`, and `vscode/src/` at commit `2cb102f` was read in full (excluding `#[cfg(test)]` blocks) and is accounted for below:

| Source File | Lines | Status & Documentation |
| --- | ---: | --- |
| [crates/bf-analyzer/src/main.rs](../crates/bf-analyzer/src/main.rs) | 282 | Documented → [bf-analyzer.md](components/tooling/bf-analyzer.md) |
| [crates/bf-bundle/src/audit.rs](../crates/bf-bundle/src/audit.rs) | 580 | Documented → [bf-bundle.md](components/tooling/bf-bundle.md) |
| [crates/bf-bundle/src/cache.rs](../crates/bf-bundle/src/cache.rs) | 68 | Documented → [bf-bundle.md](components/tooling/bf-bundle.md) |
| [crates/bf-bundle/src/cargo_lock.rs](../crates/bf-bundle/src/cargo_lock.rs) | 82 | Documented → [bf-bundle.md](components/tooling/bf-bundle.md) |
| [crates/bf-bundle/src/lib.rs](../crates/bf-bundle/src/lib.rs) | 366 | Documented → [bf-bundle.md](components/tooling/bf-bundle.md) |
| [crates/bf-bundle/src/resolve.rs](../crates/bf-bundle/src/resolve.rs) | 385 | Documented → [bf-bundle.md](components/tooling/bf-bundle.md) |
| [crates/bf-bundle/src/stage.rs](../crates/bf-bundle/src/stage.rs) | 179 | Documented → [bf-bundle.md](components/tooling/bf-bundle.md) |
| [crates/bf-cli/src/abi.rs](../crates/bf-cli/src/abi.rs) | 342 | Documented → [bf-cli.md](components/tooling/bf-cli.md) |
| [crates/bf-cli/src/bridge.rs](../crates/bf-cli/src/bridge.rs) | 571 | Documented → [bf-cli.md](components/tooling/bf-cli.md) |
| [crates/bf-cli/src/bundles.rs](../crates/bf-cli/src/bundles.rs) | 118 | Documented → [bf-cli.md](components/tooling/bf-cli.md) |
| [crates/bf-cli/src/main.rs](../crates/bf-cli/src/main.rs) | 1242 | Documented → [bf-cli.md](components/tooling/bf-cli.md) |
| [crates/bf-cli/src/native.rs](../crates/bf-cli/src/native.rs) | 579 | Documented → [bf-cli.md](components/tooling/bf-cli.md) |
| [crates/bf-codegen/src/foreign.rs](../crates/bf-codegen/src/foreign.rs) | 1205 | Documented → [native-c-abi-foreign.md](components/codegen/native-c-abi-foreign.md) |
| [crates/bf-codegen/src/layout.rs](../crates/bf-codegen/src/layout.rs) | 586 | Documented → [layout-and-rt-abi.md](components/codegen/layout-and-rt-abi.md) |
| [crates/bf-codegen/src/lib.rs](../crates/bf-codegen/src/lib.rs) | 5926 | Documented → [cranelift-codegen.md](components/codegen/cranelift-codegen.md) |
| [crates/bf-codegen/src/rt_abi.rs](../crates/bf-codegen/src/rt_abi.rs) | 680 | Documented → [layout-and-rt-abi.md](components/codegen/layout-and-rt-abi.md) |
| [crates/bf-diagnostics/src/lib.rs](../crates/bf-diagnostics/src/lib.rs) | 299 | Documented → [bf-diagnostics.md](components/frontend/bf-diagnostics.md) |
| [crates/bf-hir/src/layout.rs](../crates/bf-hir/src/layout.rs) | 642 | Documented → [bf-hir.md](components/types/bf-hir.md) |
| [crates/bf-hir/src/lib.rs](../crates/bf-hir/src/lib.rs) | 2494 | Documented → [bf-hir.md](components/types/bf-hir.md) |
| [crates/bf-ir/src/borrow.rs](../crates/bf-ir/src/borrow.rs) | 131 | Documented → [borrow-rc-fbip-passes.md](components/perceus-ir/borrow-rc-fbip-passes.md) |
| [crates/bf-ir/src/fbip.rs](../crates/bf-ir/src/fbip.rs) | 166 | Documented → [borrow-rc-fbip-passes.md](components/perceus-ir/borrow-rc-fbip-passes.md) |
| [crates/bf-ir/src/ir.rs](../crates/bf-ir/src/ir.rs) | 1757 | Documented → [ir-representation-and-verifier.md](components/perceus-ir/ir-representation-and-verifier.md) |
| [crates/bf-ir/src/lib.rs](../crates/bf-ir/src/lib.rs) | 405 | Documented → [ir-representation-and-verifier.md](components/perceus-ir/ir-representation-and-verifier.md) |
| [crates/bf-ir/src/lower.rs](../crates/bf-ir/src/lower.rs) | 5674 | Documented → [hir-to-ir-lowering.md](components/perceus-ir/hir-to-ir-lowering.md) |
| [crates/bf-ir/src/pretty.rs](../crates/bf-ir/src/pretty.rs) | 776 | Documented → [ir-representation-and-verifier.md](components/perceus-ir/ir-representation-and-verifier.md) |
| [crates/bf-ir/src/rc.rs](../crates/bf-ir/src/rc.rs) | 485 | Documented → [borrow-rc-fbip-passes.md](components/perceus-ir/borrow-rc-fbip-passes.md) |
| [crates/bf-ir/src/verify.rs](../crates/bf-ir/src/verify.rs) | 1008 | Documented → [ir-representation-and-verifier.md](components/perceus-ir/ir-representation-and-verifier.md) |
| [crates/bf-rt/src/arena.rs](../crates/bf-rt/src/arena.rs) | 758 | Documented → [memory-rc-weak-and-typeops.md](components/runtime/memory-rc-weak-and-typeops.md) |
| [crates/bf-rt/src/bytes_rt.rs](../crates/bf-rt/src/bytes_rt.rs) | 454 | Documented → [collections-and-buffers.md](components/runtime/collections-and-buffers.md) |
| [crates/bf-rt/src/concurrency.rs](../crates/bf-rt/src/concurrency.rs) | 533 | Documented → [concurrency-os-tls-and-archives.md](components/runtime/concurrency-os-tls-and-archives.md) |
| [crates/bf-rt/src/ffi_api.rs](../crates/bf-rt/src/ffi_api.rs) | 46 | Documented → [concurrency-os-tls-and-archives.md](components/runtime/concurrency-os-tls-and-archives.md) |
| [crates/bf-rt/src/hash.rs](../crates/bf-rt/src/hash.rs) | 231 | Documented → [memory-rc-weak-and-typeops.md](components/runtime/memory-rc-weak-and-typeops.md) |
| [crates/bf-rt/src/lib.rs](../crates/bf-rt/src/lib.rs) | 699 | Documented → [memory-rc-weak-and-typeops.md](components/runtime/memory-rc-weak-and-typeops.md) |
| [crates/bf-rt/src/map_rt.rs](../crates/bf-rt/src/map_rt.rs) | 554 | Documented → [collections-and-buffers.md](components/runtime/collections-and-buffers.md) |
| [crates/bf-rt/src/mem.rs](../crates/bf-rt/src/mem.rs) | 238 | Documented → [memory-rc-weak-and-typeops.md](components/runtime/memory-rc-weak-and-typeops.md) |
| [crates/bf-rt/src/os.rs](../crates/bf-rt/src/os.rs) | 425 | Documented → [concurrency-os-tls-and-archives.md](components/runtime/concurrency-os-tls-and-archives.md) |
| [crates/bf-rt/src/rawval_rt.rs](../crates/bf-rt/src/rawval_rt.rs) | 209 | Documented → [collections-and-buffers.md](components/runtime/collections-and-buffers.md) |
| [crates/bf-rt/src/str_rt.rs](../crates/bf-rt/src/str_rt.rs) | 417 | Documented → [collections-and-buffers.md](components/runtime/collections-and-buffers.md) |
| [crates/bf-rt/src/testing_rt.rs](../crates/bf-rt/src/testing_rt.rs) | 124 | Documented → [memory-rc-weak-and-typeops.md](components/runtime/memory-rc-weak-and-typeops.md) |
| [crates/bf-rt/src/tls.rs](../crates/bf-rt/src/tls.rs) | 134 | Documented → [concurrency-os-tls-and-archives.md](components/runtime/concurrency-os-tls-and-archives.md) |
| [crates/bf-rt/src/transfer.rs](../crates/bf-rt/src/transfer.rs) | 273 | Documented → [concurrency-os-tls-and-archives.md](components/runtime/concurrency-os-tls-and-archives.md) |
| [crates/bf-rt/src/type_ops.rs](../crates/bf-rt/src/type_ops.rs) | 1637 | Documented → [memory-rc-weak-and-typeops.md](components/runtime/memory-rc-weak-and-typeops.md) |
| [crates/bf-rt/src/vec_rt.rs](../crates/bf-rt/src/vec_rt.rs) | 461 | Documented → [collections-and-buffers.md](components/runtime/collections-and-buffers.md) |
| [crates/bf-rt/src/weak.rs](../crates/bf-rt/src/weak.rs) | 254 | Documented → [memory-rc-weak-and-typeops.md](components/runtime/memory-rc-weak-and-typeops.md) |
| [crates/bf-standalone/src/lib.rs](../crates/bf-standalone/src/lib.rs) | 51 | Documented → [concurrency-os-tls-and-archives.md](components/runtime/concurrency-os-tls-and-archives.md) |
| [crates/bf-staticlib/src/lib.rs](../crates/bf-staticlib/src/lib.rs) | 22 | Documented → [concurrency-os-tls-and-archives.md](components/runtime/concurrency-os-tls-and-archives.md) |
| [crates/bf-stdlib/src/lib.rs](../crates/bf-stdlib/src/lib.rs) | 275 | Documented → [bf-stdlib.md](components/frontend/bf-stdlib.md) |
| [crates/bf-syntax/src/ast.rs](../crates/bf-syntax/src/ast.rs) | 1638 | Documented → [bf-syntax.md](components/frontend/bf-syntax.md) |
| [crates/bf-syntax/src/lexer.rs](../crates/bf-syntax/src/lexer.rs) | 1043 | Documented → [bf-syntax.md](components/frontend/bf-syntax.md) |
| [crates/bf-syntax/src/lib.rs](../crates/bf-syntax/src/lib.rs) | 445 | Documented → [bf-syntax.md](components/frontend/bf-syntax.md) |
| [crates/bf-syntax/src/parser.rs](../crates/bf-syntax/src/parser.rs) | 3148 | Documented → [bf-syntax.md](components/frontend/bf-syntax.md) |
| [crates/bf-syntax/src/token.rs](../crates/bf-syntax/src/token.rs) | 247 | Documented → [bf-syntax.md](components/frontend/bf-syntax.md) |
| [crates/bf-types/src/aliasing.rs](../crates/bf-types/src/aliasing.rs) | 748 | Documented → [aliasing-and-overload.md](components/types/aliasing-and-overload.md) |
| [crates/bf-types/src/builtins.rs](../crates/bf-types/src/builtins.rs) | 3643 | Documented → [builtins.md](components/types/builtins.md) |
| [crates/bf-types/src/concurrency.rs](../crates/bf-types/src/concurrency.rs) | 283 | Documented → [ffi-os-concurrency-types.md](components/types/ffi-os-concurrency-types.md) |
| [crates/bf-types/src/const_eval.rs](../crates/bf-types/src/const_eval.rs) | 419 | Documented → [widening-smartcast-const.md](components/types/widening-smartcast-const.md) |
| [crates/bf-types/src/ffi.rs](../crates/bf-types/src/ffi.rs) | 122 | Documented → [ffi-os-concurrency-types.md](components/types/ffi-os-concurrency-types.md) |
| [crates/bf-types/src/interfaces.rs](../crates/bf-types/src/interfaces.rs) | 1307 | Documented → [interfaces.md](components/types/interfaces.md) |
| [crates/bf-types/src/lib.rs](../crates/bf-types/src/lib.rs) | 11436 | Documented → [typechecker-core.md](components/types/typechecker-core.md) |
| [crates/bf-types/src/meta.rs](../crates/bf-types/src/meta.rs) | 609 | Documented → [meta-and-reflection.md](components/types/meta-and-reflection.md) |
| [crates/bf-types/src/mono.rs](../crates/bf-types/src/mono.rs) | 3463 | Documented → [monomorphizer.md](components/types/monomorphizer.md) |
| [crates/bf-types/src/mono/reflect.rs](../crates/bf-types/src/mono/reflect.rs) | 833 | Documented → [meta-and-reflection.md](components/types/meta-and-reflection.md) |
| [crates/bf-types/src/os.rs](../crates/bf-types/src/os.rs) | 271 | Documented → [ffi-os-concurrency-types.md](components/types/ffi-os-concurrency-types.md) |
| [crates/bf-types/src/overload.rs](../crates/bf-types/src/overload.rs) | 677 | Documented → [aliasing-and-overload.md](components/types/aliasing-and-overload.md) |
| [crates/bf-types/src/patterns.rs](../crates/bf-types/src/patterns.rs) | 2182 | Documented → [patterns.md](components/types/patterns.md) |
| [crates/bf-types/src/smart_cast.rs](../crates/bf-types/src/smart_cast.rs) | 406 | Documented → [widening-smartcast-const.md](components/types/widening-smartcast-const.md) |
| [crates/bf-types/src/widening.rs](../crates/bf-types/src/widening.rs) | 91 | Documented → [widening-smartcast-const.md](components/types/widening-smartcast-const.md) |
| [stdlib/ascii.bf](../stdlib/ascii.bf) | 53 | Documented → [overview-and-os-modules.md](components/stdlib/overview-and-os-modules.md) |
| [stdlib/fs.bf](../stdlib/fs.bf) | 96 | Documented → [overview-and-os-modules.md](components/stdlib/overview-and-os-modules.md) |
| [stdlib/http.bf](../stdlib/http.bf) | 540 | Documented → [text-http-and-json.md](components/stdlib/text-http-and-json.md) |
| [stdlib/iter.bf](../stdlib/iter.bf) | 82 | Documented → [overview-and-os-modules.md](components/stdlib/overview-and-os-modules.md) |
| [stdlib/json.bf](../stdlib/json.bf) | 1015 | Documented → [text-http-and-json.md](components/stdlib/text-http-and-json.md) |
| [stdlib/math.bf](../stdlib/math.bf) | 126 | Documented → [overview-and-os-modules.md](components/stdlib/overview-and-os-modules.md) |
| [stdlib/net.bf](../stdlib/net.bf) | 104 | Documented → [overview-and-os-modules.md](components/stdlib/overview-and-os-modules.md) |
| [stdlib/path.bf](../stdlib/path.bf) | 150 | Documented → [overview-and-os-modules.md](components/stdlib/overview-and-os-modules.md) |
| [stdlib/rand.bf](../stdlib/rand.bf) | 30 | Documented → [overview-and-os-modules.md](components/stdlib/overview-and-os-modules.md) |
| [stdlib/str.bf](../stdlib/str.bf) | 389 | Documented → [text-http-and-json.md](components/stdlib/text-http-and-json.md) |
| [stdlib/time.bf](../stdlib/time.bf) | 40 | Documented → [overview-and-os-modules.md](components/stdlib/overview-and-os-modules.md) |
| [vscode/src/analyzer.ts](../vscode/src/analyzer.ts) | 347 | Documented → [extension-and-lsp.md](components/vscode/extension-and-lsp.md) |
| [vscode/src/extension.ts](../vscode/src/extension.ts) | 55 | Documented → [extension-and-lsp.md](components/vscode/extension-and-lsp.md) |
| [vscode/src/features.ts](../vscode/src/features.ts) | 511 | Documented → [extension-and-lsp.md](components/vscode/extension-and-lsp.md) |
| [vscode/src/indexer.ts](../vscode/src/indexer.ts) | 466 | Documented → [extension-and-lsp.md](components/vscode/extension-and-lsp.md) |
| [vscode/src/server.ts](../vscode/src/server.ts) | 91 | Documented → [extension-and-lsp.md](components/vscode/extension-and-lsp.md) |
| [vscode/src/workspace.ts](../vscode/src/workspace.ts) | 401 | Documented → [extension-and-lsp.md](components/vscode/extension-and-lsp.md) |
