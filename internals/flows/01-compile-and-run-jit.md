# Flow 01: Compile and Run via JIT (`bf run` & `bf test`)

## Executive Brief

This document traces the complete cross-crate lifecycle of compiling and executing Blowfish programs in memory via Cranelift JIT:

1. **`bf run <file.bf | bundle> [--locked] [--emit=...] [--checked-overflow | --no-checked-overflow] [-- <args>...]`** — Compiles a single `.bf` file, a source bundle directory (`bundle.json`), or a `.bfz` archive through all five compiler stages, resolves any `extern "C"` / `extern "rust"` symbols, JIT-compiles machine code via `cranelift-jit`, and executes `bf_main_trampoline`.
2. **`bf test [path] [--filter <pat>] [--check-leaks] [--json] [--nocapture] [--locked]`** — Discovers `*_test.bf` suites and isolates every test function inside a fresh `bf __run-test` child process, plus a second level of isolation (`bf __run-thunk`) whenever a test asserts a fatal exit or panic via `testing.expect_exit`.

- **Crates Traversed:** `bf-cli` → `bf-bundle` → `bf-diagnostics` → `bf-syntax` → `bf-stdlib` → `bf-types` → `bf-hir` → `bf-ir` → `bf-codegen` → `bf-rt`.
- **Component Deep Dives:** [bf-cli](../components/tooling/bf-cli.md), [bf-bundle](../components/tooling/bf-bundle.md), [bf-syntax](../components/frontend/bf-syntax.md), [bf-stdlib](../components/frontend/bf-stdlib.md), [typechecker-core](../components/types/typechecker-core.md), [monomorphizer](../components/types/monomorphizer.md), [hir-to-ir-lowering](../components/perceus-ir/hir-to-ir-lowering.md), [borrow-rc-fbip-passes](../components/perceus-ir/borrow-rc-fbip-passes.md), [ir-representation-and-verifier](../components/perceus-ir/ir-representation-and-verifier.md), [cranelift-codegen](../components/codegen/cranelift-codegen.md), [layout-and-rt-abi](../components/codegen/layout-and-rt-abi.md), [memory-rc-weak-and-typeops](../components/runtime/memory-rc-weak-and-typeops.md).

> [!IMPORTANT]
> **Critical End-to-End Invariants:**
> 1. **16 MiB compiler stack:** `bf-cli::main` immediately hops onto a 16 MiB worker thread so deep recursive AST parsing and HM unification never overflow Windows' 1 MiB default main-thread stack ([main.rs](../../crates/bf-cli/src/main.rs#L35-L43)).
> 2. **Deterministic module ordering:** `bf-types::check_modules` always receives `[...std_modules (topo), ...local_deps (post-order), root_module]` so every dependency is registered before dependents and the last slice element is `root_module_id` ([main.rs](../../crates/bf-cli/src/main.rs#L276-L287)).
> 3. **Double IR verification:** Stage 4 verifies `IrModule` immediately after `lower_program_to_pass` ([main.rs](../../crates/bf-cli/src/main.rs#L294-L301)), and `bf-codegen::host_isa` re-runs `bf_ir::verify_module` before touching Cranelift ([lib.rs](../../crates/bf-codegen/src/lib.rs#L931-L934)).
> 4. **Detached-thread safety (`WorkerLease`):** `CompiledJit` owns an `Arc<bf_rt::WorkerLease>` pinning both the JIT `TypeOpsArena` and all `libloading::Library` / `TempDir` FFI handles; spawned Blowfish threads clone this lease so descriptors and foreign code outlive detached workers ([lib.rs](../../crates/bf-codegen/src/lib.rs#L96-L103), [lib.rs](../../crates/bf-codegen/src/lib.rs#L1542)).
> 5. **Exit-code partitioning:** Valid user exit codes from `main` or `io.exit` are strictly `0..=99`; invalid codes, panics, overflow/div-zero traps, and runtime contract violations all terminate fail-fast with exit code `101` ([lib.rs](../../crates/bf-rt/src/lib.rs#L67-L113)).

---

## 1. End-to-End JIT Compilation & Execution Pipeline

```mermaid
flowchart TD
    CLI["OS Process: bf run / bf test\n(main spawns 16 MiB stack thread)"] --> STRIP["run_cli: strip --strip-docs\n(set BF_STRIP_DOCS=1)"]
    STRIP --> PREP["bundles::prepare\n(bf-bundle Graph::resolve + stage)"]
    PREP -->|"entry .bf path"| MODS["File=Module Loader\n(parse_source + load_local_modules_recursive)"]
    MODS -->|"Vec of user Program"| STDL["bf_stdlib::load_std_modules\n(DFS post-order over stdlib/*.bf)"]
    STDL -->|"std -> local -> root"| S2["Stage 2: bf_types::check_modules\n(HM inference, rows, interfaces, effects)"]
    S2 --> S3["Stage 3: Monomorphizer::run + aliasing\n(concrete HirProgram)"]
    S3 --> S4["Stage 4: bf_ir::lower_program_to_pass\n(PreRc -> Borrow -> Perceus RC -> FBIP)"]
    S4 --> VER["bf_ir::verify_module_at_pass\n(CFG, dom, RC balance, linear ReuseToken)"]
    VER -->|"verified IrModule"| FFI["bridge::jit\n(extern rust cdylib + FFI_API; extern C dylib)"]
    FFI -->|"symbols + FFI guard"| S5["Stage 5: bf_codegen::compile_with_assembly\n(TypeOpsArena, .rodata, register_runtime_symbols)"]
    S5 -->|"finalize_definitions()"| JIT["CompiledJit\n(main_ptr, test_ptrs, thunk_ptrs, WorkerLease)"]
    JIT -->|"bf run"| EXEC["CompiledJit::run_main\n(bf_rt_init -> bf_main_trampoline)"]
    JIT -->|"bf __run-test"| TEXEC["CompiledJit::run_test\n(RC snapshot -> bf_test_trampoline -> diff)"]
    JIT -->|"bf __run-thunk"| KEXEC["CompiledJit::run_thunk\n(bf_rt_init -> bf_thunk_trampoline)"]
```

---

## 2. Phase-by-Phase Cross-Crate Data Transformations

### Phase 0: Process Bootstrap, 16 MiB Stack & Global Flags (`bf-cli`)

Before touching any source file, `bf-cli` establishes the execution environment:

1. **16 MiB Stack Handoff (`main`, [main.rs](../../crates/bf-cli/src/main.rs#L35-L43)):** Spawns `run_cli` via `std::thread::Builder::new().stack_size(16 * 1024 * 1024)` and joins it, unifying stack headroom across Windows (1 MiB default), macOS (8 MiB), and Linux.
2. **Global `--strip-docs` Propagation (`run_cli`, [main.rs](../../crates/bf-cli/src/main.rs#L45-L58)):** Scans only arguments *before* `--`, removes `--strip-docs`, and sets `BF_STRIP_DOCS=1` in the process environment prior to spawning any threads or child processes so isolated `__run-test` and `__run-thunk` workers inherit the exact same doc-stripping behavior.
3. **Program Args & Subprocess Handoff (`cmd_run`, [main.rs](../../crates/bf-cli/src/main.rs#L387-L390)):**
   - Slices everything after `--` and installs it into `bf-rt`'s `OnceLock<Vec<String>>` via `bf_rt::set_args`.
   - Calls `set_runtime_env(&file_path)` ([main.rs](../../crates/bf-cli/src/main.rs#L99-L108)), setting `BF_CURRENT_SOURCE_FILE` (canonicalized entry `.bf`) and `BF_EXE_PATH` (`std::env::current_exe()`) so runtime `testing.expect_exit` calls know which binary and source path to re-invoke.

### Phase 1: Bundle Staging, Local Module Loading & Transitive `bf-stdlib` Injection

**Data crossing boundary:** `Path` (`.bf` file, bundle dir, or `.bfz` archive) → `(SourceDb, DiagnosticBag, Vec<ModuleInput>)`.

```python
# Cross-crate orchestration: bundles::prepare -> compile_file_at_pass
# Sources:
#   crates/bf-cli/src/bundles.rs#L82-L118
#   crates/bf-cli/src/main.rs#L112-L304
#   crates/bf-syntax/src/lexer.rs#L8-L20, crates/bf-syntax/src/parser.rs#L13-L22
#   crates/bf-stdlib/src/lib.rs#L232-L275

def prepare_and_parse(input_path: Path, is_test: bool, locked: bool) -> tuple[SourceDb, DiagnosticBag, list[ModuleInput]]:
    # 1. Bundle detection & staging (bf-bundle)
    stage = bundles.prepare(input_path, tests=is_test, locked=locked)
    #    - If bundle.json or .bfz/.zip: Graph::resolve -> enforces kind == "app" (unless tests)
    #      -> saves bundle.lock (if !locked && dir) -> Graph::stage(tests) into ephemeral TempDir
    #      with import-rewritten sources and per-package bindings/ directories.
    entry_path = stage.entry if stage is not None else input_path

    db, diags = SourceDb(), DiagnosticBag()
    root_id = db.add_bytes(entry_path, read_bytes(entry_path))
    root_ast = parse_source_with_doc_filter(db, root_id, diags)
    if diags.has_errors():
        raise CompileError(diags.render_all(db))

    # 2. File = Module local dependency walk (DFS post-order)
    #    Walks ancestors for `src/` to determine (mod_root, canonical::mod_name).
    mod_root, root_mod_name = determine_module_root_and_name(entry_path)
    visited = {root_mod_name}
    dep_modules: list[tuple[str, Program]] = []
    load_local_modules_recursive(mod_root, root_ast, db, diags, visited, dep_modules)

    # 3. Demand-driven transitive stdlib loading (bf-stdlib)
    #    Scans all local & root ASTs for `use std::<m>` and `std::<m>::...` expressions,
    #    consulting EMBEDDED_MODULES allowlist (with optional BF_STDLIB_DIR disk override),
    #    parsing each std module under synthetic `<std::m>` path in post-order DFS.
    all_user_progs = [p for _, p in dep_modules] + [root_ast]
    std_modules = bf_stdlib.load_std_modules(all_user_progs, db, diags)

    # Ordering invariant: std modules -> local deps (post-order) -> root module
    inputs = [ModuleInput(name, prog) for name, prog in (*std_modules, *dep_modules)]
    inputs.append(ModuleInput(root_mod_name, root_ast))
    return db, diags, inputs

def parse_source_with_doc_filter(db: SourceDb, file_id: SourceId, diags: DiagnosticBag) -> Program:
    # Stage 1: bf-syntax
    raw = bf_syntax.lexer.lex_raw(db, file_id, diags)    # Unicode XID, interp brace stack, after_dot tuple guard
    tokens = bf_syntax.lexer.filter_newlines(raw)        # §2.2 ASI suppression inside ()/[]/interp, around ops/.
    # Post-ASI contextual rewrite: `.spawn` and `::spawn` become Ident("spawn")
    rewrite_contextual_spawn(tokens)
    if "BF_STRIP_DOCS" in os.environ:
        tokens = [t for t in tokens if t.kind not in (DocComment, ModuleDoc)]
    return bf_syntax.parser.parse(tokens, file_id, diags)  # 7-level flat expr parser + in_header_expr guard
```

> [!NOTE]
> **Notice the Stage 1 token filter placement:** `bf-cli::parse_source` ([main.rs](../../crates/bf-cli/src/main.rs#L220-L227)) calls `bf_syntax::lexer::lex` and `bf_syntax::parser::parse` separately rather than `bf_syntax::parse_source` specifically so it can strip `DocComment` and `ModuleDoc` tokens when `BF_STRIP_DOCS` is set. Stdlib modules parsed inside `bf-stdlib::load_one` call `bf_syntax::parse_source` directly ([lib.rs](../../crates/bf-stdlib/src/lib.rs#L262)).

### Phase 2 & 3: Stage 2 Typechecking & Stage 3 Monomorphization (`bf-types` → `bf-hir`)

**Data crossing boundary:** `Vec<ModuleInput>` (ASTs) → `bf_hir::HirProgram` (fully concrete, monomorphized, layout-finalized HIR).

1. **Dispatch ([main.rs](../../crates/bf-cli/src/main.rs#L273-L291)):** Single-file programs with no `std_modules` or `dep_modules` call `bf_types::check_program(&ast, &mut diags)` ([lib.rs](../../crates/bf-types/src/lib.rs#L2189-L2197)); multi-module programs call `bf_types::check_modules(&inputs, &mut diags)` ([lib.rs](../../crates/bf-types/src/lib.rs#L2201-L2203)). Both enter `check_inputs` ([lib.rs](../../crates/bf-types/src/lib.rs#L2237-L2263)), which supports speculative two-pass collection-shape retrying for deferred inbox `.map`/`.filter`/`.fold` receivers.
2. **Stage 2 Internal Passes (`TypeChecker::run_modules`, [lib.rs](../../crates/bf-types/src/lib.rs#L2476-L3188)):**
   - `interfaces::expand_implementations` materializes interface impl blocks and default methods as AST functions before checking.
   - **Pass 0 & 0.5:** Seeds 6 built-in nominal iterators, collects all nominal/interface/alias/const/fn stubs, and runs fixed-point `resolve_all_uses` (`pub use` chains + pre-seeded `io`/`testing` namespaces).
   - **Pass 1:** Eagerly checks alias cycles, resolves nominal bodies and `repr(C)` rules, evaluates `const` items in dependency order, resolves function signatures and overload collisions, and validates `impl` contracts.
   - **Pass 2:** Computes Tarjan SCCs (`compute_call_sccs`) and checks bodies callee-first, unifying HM types, record/variant rows (`lacks`), smart-casts, closures (immutable snapshots), and `std::meta` reflection, then generalizes into `FnScheme`s. Foreign imports (`!export`) receive a synthetic `Panic("unlinked foreign function")` body tagged with `EffectTag::Ffi`.
   - **Pass 3:** Fixed-point inter-procedural effect propagation over `call_graph`, checking pure functions and explicit `effect<...>` ceilings.
3. **Stage 3 Monomorphization & Pass 5 Aliasing (`mono::Monomorphizer::run`, [mono.rs](../../crates/bf-types/src/mono.rs#L125-L391)):**
   - Appends lifted closures, drains the specialization worklist (bounded by `MAX_MONO_DEPTH = 64`, `MAX_TYPE_NODES = 1024`, `MAX_TYPE_DEPTH = 256` against `E_POLY_RECURSION`), interns recursive nominal types via tie-the-knot placeholders, and synthesizes `FnValue` and `dyn` vtable adapters.
   - Runs post-monomorphization effect closure over specialized call edges, deterministically remaps all `FnId`s, materializes `testing.expect_exit` thunks into `HirProgram.expect_exit_thunks`, validates `main` (`()` or `(args: Vec[Str])` returning `Unit | Never | i32 | i64 | Variant(#Ok(()))`), and finalizes exact memory layouts via `bf_hir::finalize_program_layouts`.
   - Runs `aliasing::check_program_aliasing` (Pass 5) rejecting disjoint-place `mut` aliasing (`E_MUT_ALIAS`).

### Phase 4: Stage 4 Perceus SSA IR & Verifier (`bf-ir`)

**Data crossing boundary:** `&bf_hir::HirProgram` + `LowerOptions { checked_overflow }` → verified `bf_ir::IrModule`.

`bf_ir::lower_program_to_pass(&hir, opts, PerceusPass::PostFbip)` ([lib.rs](../../crates/bf-ir/src/lib.rs#L24-L41)) executes four sequential passes:

1. **`lower::lower_program_pre_rc` ([lower.rs](../../crates/bf-ir/src/lower.rs#L29-L101)):** Lowers `type_defs`, `.rodata` `const_table`, all functions, and `expect_exit_thunks` into zero-PHI block-parameter SSA (`PerceusPass::PreRc`). Threads mutated outer locals through sorted block parameters, lowers `for` loops with overflow-safe inclusive stepping and CoW collection snapshots, initializes all RC params to `ParamMode::Owned`, and prunes unreachable blocks (`prune_and_renumber_blocks`).
2. **`borrow::infer_borrows` ([borrow.rs](../../crates/bf-ir/src/borrow.rs#L14-L131)):** Inter-procedural two-point lattice (`Borrowed < Owned`) fixpoint. Pins closure/adapter RC params and `mut` params to `Owned`, applies the Reinking et al. reuse-owned heuristic (parameters matching a type allocated inside the function stay `Owned` to enable FBIP), and promotes any borrowed parameter reaching an `Owned` operand use, return, or block-parameter edge.
3. **`rc::insert_rc` ([rc.rs](../../crates/bf-ir/src/rc.rs#L16-L29)):** Skips pure-scalar functions untouched. Splits critical or RC-arg `br_if` edges into trampoline blocks, runs backward RC liveness, and inserts exact `Dup`, `Drop`, `WeakDup`, `WeakDrop`, and cross-thread `MarkShared` instructions at last-use points.
4. **`fbip::optimize_fbip` ([fbip.rs](../../crates/bf-ir/src/fbip.rs#L17-L21)):** Lowers `RawValWrite` to observer-preserving `DropReuse` + `AllocReuse`, then fuses barrier-free intra-block `Drop` + `Alloc*` pairs of identical boxed types into linear `ReuseToken(T)` handoffs.
5. **Hard Verification Gate (`verify_module_at_pass`, [verify.rs](../../crates/bf-ir/src/verify.rs#L42-L56)):** Checks CFG integrity, operand types, Cooper–Harvey–Kennedy dominance, exact Perceus RC balance along every path, and single-use same-block linearity of every `ReuseToken`. Any error aborts compilation before Stage 5.

### Phase 5: Foreign Symbol Resolution & Cranelift JIT Compilation (`bf-cli::bridge` → `bf-codegen`)

**Data crossing boundary:** `&bf_ir::IrModule` + `Vec<(String, *const u8)>` + `guard: Box<dyn Send + Sync>` → `bf_codegen::CompiledJit`.

```python
# Cross-crate orchestration: bridge::jit -> bf_codegen::compile_with_assembly -> compile_module
# Sources:
#   crates/bf-cli/src/bridge.rs#L408-L496
#   crates/bf-codegen/src/lib.rs#L1069-L1150, #L1177-L1553
#   crates/bf-codegen/src/rt_abi.rs#L172-L334

def jit_compile_with_ffi(entry_path: Path, ir: IrModule, emit_asm: bool) -> CompiledJit:
    symbols: list[tuple[str, ptr_u8]] = []
    rust_libs = []
    c_libs_guard = []

    # 1. `extern "rust"` packages: compile cached cdylib shim & bind host BfRtVtable
    for pkg_dir, fn_indices in bridge.groups_filtered(entry_path, ir, rust=True):
        # Emits `abi::Emitter::import` slot-array shims + `__bf_ffi_init` vtable setter
        product = bridge.compile(pkg_dir, ir, fn_indices, aot=False, release=False)
        lib = dlopen(product.path)
        # Wire host mimalloc & fail-fast panic into the loaded Rust DLL
        lib.symbol(product.init)(addr_of(bf_rt.FFI_API))
        for idx in fn_indices:
            symbols.append((f"__bf_import_{idx}", lib.symbol(f"__bf_import_{idx}")))
        rust_libs.append((lib, product))

    # 2. `extern "C"` packages: dynamic libs & system libs first, then Cargo-free static C dylib
    if (c_groups := bridge.groups_filtered(entry_path, ir, rust=False)):
        needed = {ir.functions[i].foreign.symbol for idxs in c_groups.values() for i in idxs}
        local_files, sys_libs = bridge.resolve_c_libs(entry_path, ir)
        dyn_files, static_files = partition(is_dynamic_lib, local_files)

        resolved = resolve_from_dynamic_and_system_libs(dyn_files, sys_libs, needed, symbols, c_libs_guard)
        unresolved = needed - resolved
        if unresolved and static_files:
            # Cargo-free: Windows `rust-lld.exe /dll /noentry /alternatename:_fltused=__ImageBase /def:...`,
            # macOS `zig build-lib -dynamic`; Linux static musl returns explicit error.
            # Dev fallback (if bundled linker absent): Cargo cdylib with `__bf_cjit_keep` XOR anchor.
            lib, tmp = native.link_c_jit_dylib(static_files, sys_libs, unresolved) \
                       or bridge.compile_c_static_for_jit_cargo(static_files, sys_libs, unresolved)
            for sym in unresolved:
                symbols.append((sym, lib.symbol(sym)))
            c_libs_guard.append((lib, tmp))

    # Guard keeps every dlopen'd Library and TempDir alive inside CompiledJit's WorkerLease
    guard = Box((rust_libs, c_libs_guard))
    return bf_codegen.compile_with_assembly(ir, symbols, guard, assembly=emit_asm)

def compile_with_assembly(ir: IrModule, symbols, guard, assembly: bool) -> CompiledJit:
    # Upfront check: fail cleanly if any foreign import symbol is missing before relocation
    verify_all_foreign_symbols_present(ir, symbols)

    # Re-runs bf_ir::verify_module(ir); configures opt_level="speed", inline probestack,
    # enable_multi_ret_implicit_sret=true, enable_llvm_abi_extensions=true, is_pic=false
    isa = host_isa(ir, aot=False, release=True)
    jit_builder = JITBuilder.with_isa(isa, default_libcall_names())

    # Registers all bf_rt::* C-ABI hooks (plus memcpy/memmove/memset/memcmp on static Linux musl)
    rt_abi.register_runtime_symbols(jit_builder)
    for name, ptr in symbols:
        jit_builder.symbol(name, ptr)

    module = JITModule(jit_builder)
    # compile_module(..., native=False):
    #   - 3-phase declare_runtime_funcs: u0:0..20 core, u0:21.. user CallConv::Fast fns, remaining hooks
    #   - Descriptors(lookup=None): builds TypeOpsArena directly and embeds raw i64 pointers
    #   - Immortal .rodata (header=0i64): string_table, bytes_table, const_table, dyn vtables, FnValue metas
    #   - Worker adapters + lower_ir_function / foreign::import -> verify_function -> optimize -> define
    #   - Exported C-ABI trampolines: bf_main_trampoline, bf_test_trampoline_*, bf_thunk_trampoline_*
    #   - Pins (type_ops.arena, guard) inside Arc<bf_rt::WorkerLease>
    built = compile_module(ir, isa, module, native=False, assembly=assembly, guard=guard)
    built.module.finalize_definitions()

    return CompiledJit(
        _module=built.module,
        _lease=built.lease,
        main_ptr=finalize_opt(built.trampoline_id),
        test_ptrs={name: finalize(fid) for name, fid in built.test_func_ids},
        thunk_ptrs=[finalize(fid) for fid in built.thunk_func_ids],
        clif=ClifDump(built.clif_dumps),
    )
```

> [!TIP]
> For pure Blowfish programs (no `extern`), `bf_codegen::compile_jit(ir)` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L1069-L1071)) is a thin convenience entry point calling `compile_with_symbols(ir, &[], Box::new(()))` → `compile_with_assembly(ir, &[], Box::new(()), false)`. `bf-cli` always routes through `bridge::jit` so FFI discovery and `emit_asm` handling stay unified.

### Phase 6: Execution, Runtime Bootstrap & Exit-Code Checking (`CompiledJit::run_main`)

Once `finalize_definitions()` maps executable JIT pages and resolves all relocations, `cmd_run` optionally writes any `--emit=ast,hir,perceus,clif,asm` files ([main.rs](../../crates/bf-cli/src/main.rs#L415-L435)) and invokes `jit.run_main()` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L106-L113)):

1. **`bf_rt::bf_rt_init()` ([lib.rs](../../crates/bf-rt/src/lib.rs#L56-L60)):** Guarded by `std::sync::Once`; initializes the per-process random 128-bit SipHash-1-3 seed (`hash::init_hash_seed`).
2. **C-ABI → `CallConv::Fast` Trampoline (`bf_main_trampoline`, [lib.rs](../../crates/bf-codegen/src/lib.rs#L1583-L1677)):**
   - **CLI arguments:** If `main` accepts `args: Vec[Str]`, calls `bf_rt_args()` to allocate a fresh `Vec[Str]` from `bf_rt::ARGS`. If borrow inference marked `main`'s parameter `ParamMode::Borrowed`, the trampoline drops `args` via `bf_rt_vec_drop` immediately after `main` returns (if `Owned`, `main` already dropped it).
   - **Return-type normalization:**
     - `Unit` / `Never`: returns `0`.
     - `Int(I32 | I64)`: validates `0 <= code <= 99` via `emit_exit_code_range_check` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L1808-L1826)); out-of-range codes call `bf_rt_trap_invalid_exit(code)` (prints error to stderr and exits `101`) followed by `TrapCode::unwrap_user(1)`.
     - `Variant` (e.g., `[#Ok(()) | #Err(E)]`): if active tag is `#Ok`, drops the RC variant value (if RC) and returns `0`; for any error arm, formats it via `bf_rt_ops_to_str`, prints to stderr (`bf_rt_print_bf_str(is_err=1, msg)`), drops both the formatted string and the variant, and returns `1`.
3. **Process Exit:** `cmd_run` converts the returned `i32` into `ExitCode::from(code as u8)` ([main.rs](../../crates/bf-cli/src/main.rs#L438)). Any panic or trap inside user or runtime code bypasses the trampoline return via fail-fast `std::process::exit(101)` (`bf_rt::panic_str`, [lib.rs](../../crates/bf-rt/src/lib.rs#L67-L85)).

---

## 3. Isolated Subprocess Test & Thunk Flow (`bf test`, `__run-test`, `__run-thunk`)

Because Blowfish tests can deliberately panic, call `io.exit`, trigger overflow/aliasing traps, or assert exact zero-leak `RcStats` counters (`--check-leaks`), `bf test` isolates every single test case in its own OS process — and `testing.expect_exit` spawns a second-level grandchild worker without relying on POSIX `fork()`.

```mermaid
sequenceDiagram
    participant Parent as "bf test (Parent Process)"
    participant Stage as "bf-bundle Stage TempDir"
    participant Worker as "bf __run-test (Child Process)"
    participant Thunk as "bf __run-thunk (Grandchild Process)"

    Parent->>Stage: "bundles::prepare(root, tests=true, locked)"
    Parent->>Parent: "discover_test_files(*_test.bf)"
    Parent->>Parent: "compile_file(file, checked=true) -> list test_* fns"
    loop Each matching test fn (params.is_empty())
        Parent->>Worker: "spawn: bf __run-test <file> <fn_name> --result-file <tmp.json>"
        Worker->>Worker: "set_runtime_env(BF_CURRENT_SOURCE_FILE, BF_EXE_PATH)"
        Worker->>Worker: "compile_file() -> bridge::jit() -> jit.run_test(fn_name)"
        Worker->>Worker: "bf_rt_init() + bf_rt_rc_raw_snapshot(&mut before)"
        Worker->>Worker: "call bf_test_trampoline_{idx}_{name}(&mut out_msg)"
        opt Test calls testing.expect_exit(expected_code, thunk)
            Worker->>Thunk: "bf_rt_testing_expect_exit spawns: bf __run-thunk <file> <thunk_id>"
            Thunk->>Thunk: "compile_file() -> bridge::jit() -> jit.run_thunk(thunk_id)"
            Thunk->>Thunk: "bf_rt_init() -> bf_thunk_trampoline_{tid}() -> exit/trap code"
            Thunk-->>Worker: "Child exit status compared to expected_code"
        end
        Worker->>Worker: "copy & bf_rt_str_drop(out_msg) BEFORE after snapshot"
        Worker->>Worker: "bf_rt_rc_raw_snapshot(&mut after) -> bf_rt_rc_stats_diff"
        Worker->>Parent: "write TestRunResult JSON to <tmp.json> & exit(0|1)"
        Parent->>Parent: "read & delete <tmp.json>; enforce --check-leaks; report crash if missing"
    end
    Parent->>Parent: "print human summary or TestSuiteReport JSON"
```

### Exact Leak Accounting & Failure Cleanup (`CompiledJit::run_test`)

`CompiledJit::run_test` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L121-L157)) and `build_test_trampoline` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L1682-L1787)) uphold a strict zero-harness-leak invariant so `--check-leaks` reflects only user code:

```python
# crates/bf-codegen/src/lib.rs#L121-L157 + crates/bf-cli/src/main.rs#L948-L975
def run_test_isolated(jit: CompiledJit, fn_name: str, check_leaks: bool) -> TestCaseReport:
    bf_rt.bf_rt_init()
    before = bf_rt.bf_rt_rc_raw_snapshot()

    # Trampoline sets *out_msg = null, calls test_*, and:
    # - on #Ok: drops returned RC value, returns 1
    # - on #Fail(Str): dups inner Str into *out_msg, drops variant, returns 0
    # - on other error arm: formats via ops_to_str into *out_msg, drops variant, returns 0
    out_msg = NULL
    passed = bf_test_trampoline(fn_name, addr_of(out_msg)) != 0

    # CRITICAL: Copy message to Rust String and drop the Blowfish Str BEFORE taking `after`!
    message = None
    if out_msg != NULL:
        message = bf_rt.str_as_rust(out_msg).to_string()
        bf_rt.bf_rt_str_drop(out_msg)

    after = bf_rt.bf_rt_rc_raw_snapshot()
    rc_stats = bf_rt.bf_rt_rc_stats_diff(before, after)

    # Parent enforces --check-leaks on passing tests after reading TestRunResult JSON:
    if passed and check_leaks:
        leaked = (
            rc_stats.allocs != rc_stats.frees
            or rc_stats.sidecars_alloc != rc_stats.sidecars_freed
            or rc_stats.live_bytes != 0
        )
        if leaked:
            passed = False
            message = f"memory leak detected (--check-leaks): {rc_stats}"
    return TestCaseReport(passed=passed, message=message, rc_stats=rc_stats)
```

If the `__run-test` worker crashes or calls `io.exit` without writing `--result-file`, `cmd_test` ([main.rs](../../crates/bf-cli/src/main.rs#L990-L1012)) synthesizes a failed `TestCaseReport` capturing the process exit code and trimmed `stderr`.

---

## 4. Complete Indented Cross-Crate Call-Stacks

### Call-Stack A: `bf run app.bf` (or `bf run ./my-bundle -- arg1`)

```text
bf_cli::main() -> ExitCode                                                     [crates/bf-cli/src/main.rs#L35-L43]
└─ std::thread::Builder::new().stack_size(16 MiB).spawn(run_cli)
   └─ bf_cli::run_cli()                                                        [crates/bf-cli/src/main.rs#L45-L88]
      ├─ (optional) strip `--strip-docs` -> env::set_var("BF_STRIP_DOCS", "1") [crates/bf-cli/src/main.rs#L47-L58]
      └─ bf_cli::cmd_run(args)                                                 [crates/bf-cli/src/main.rs#L306-L444]
         ├─ bundles::prepare(&file_path, tests=false, locked) -> Option<Stage> [crates/bf-cli/src/bundles.rs#L82-L118]
         │  ├─ bf_bundle::Graph::resolve(path, false, locked)                  [crates/bf-bundle/src/resolve.rs#L11-L150]
         │  └─ bf_bundle::Graph::stage(false) -> Stage { entry, bindings, .. } [crates/bf-bundle/src/stage.rs#L12-L178]
         ├─ bf_rt::set_args(trailing_args_after_dash_dash)                     [crates/bf-rt/src/os.rs#L14-L16]
         ├─ bf_cli::set_runtime_env(&file_path) (BF_CURRENT_SOURCE_FILE, BF_EXE_PATH) [crates/bf-cli/src/main.rs#L99-L108]
         ├─ bf_cli::compile_file(&file_path, checked_overflow)                 [crates/bf-cli/src/main.rs#L299-L304]
         │  └─ bf_cli::compile_file_at_pass(path, checked, PostFbip)           [crates/bf-cli/src/main.rs#L229-L297]
         │     ├─ SourceDb::add_bytes(path, bytes) -> SourceId                 [crates/bf-diagnostics/src/lib.rs#L145-L155]
         │     ├─ bf_cli::parse_source(&db, file_id, &mut diags) -> Program    [crates/bf-cli/src/main.rs#L220-L227]
         │     │  ├─ bf_syntax::lexer::lex(&db, file_id, &mut diags)           [crates/bf-syntax/src/lexer.rs#L8-L20]
         │     │  │  ├─ lex_raw -> filter_newlines (ASI) -> .spawn/::spawn rewrite
         │     │  ├─ (if BF_STRIP_DOCS) retain(!DocComment && !ModuleDoc)
         │     │  └─ bf_syntax::parser::parse(tokens, file_id, &mut diags)     [crates/bf-syntax/src/parser.rs#L13-L22]
         │     ├─ determine_module_root_and_name + load_local_modules_recursive [crates/bf-cli/src/main.rs#L112-L218]
         │     ├─ bf_stdlib::load_std_modules(&all_user_progs, &mut db, &mut diags) [crates/bf-stdlib/src/lib.rs#L232-L275]
         │     ├─ bf_types::check_program / check_modules(&inputs, &mut diags) -> HirProgram [crates/bf-types/src/lib.rs#L2189-L2263]
         │     │  ├─ interfaces::expand_implementations
         │     │  ├─ TypeChecker::run_modules (Passes 0..3: uses, sigs, Tarjan SCC HM, effects) [crates/bf-types/src/lib.rs#L2476-L3188]
         │     │  ├─ mono::Monomorphizer::run -> HirProgram + finalize_program_layouts [crates/bf-types/src/mono.rs#L125-L391]
         │     │  └─ aliasing::check_program_aliasing(&program, diags)
         │     ├─ bf_ir::lower_program_to_pass(&hir, opts, PostFbip) -> IrModule [crates/bf-ir/src/lib.rs#L24-L41]
         │     │  ├─ lower::lower_program_pre_rc                               [crates/bf-ir/src/lower.rs#L29-L101]
         │     │  ├─ borrow::infer_borrows                                     [crates/bf-ir/src/borrow.rs#L14-L131]
         │     │  ├─ rc::insert_rc                                             [crates/bf-ir/src/rc.rs#L16-L29]
         │     │  └─ fbip::optimize_fbip                                       [crates/bf-ir/src/fbip.rs#L17-L21]
         │     └─ bf_ir::verify_module_at_pass(&ir, PostFbip)                  [crates/bf-ir/src/verify.rs#L42-L56]
         ├─ bridge::jit(&file_path, &compiled.ir, emit_asm) -> CompiledJit     [crates/bf-cli/src/bridge.rs#L408-L496]
         │  ├─ (if extern "rust") bridge::compile(aot=false) -> dlopen -> __bf_ffi_init(&bf_rt::FFI_API)
         │  ├─ (if extern "C") dlopen dyn/sys libs -> fallback native::link_c_jit_dylib [crates/bf-cli/src/native.rs#L218-L351]
         │  └─ bf_codegen::compile_with_assembly(&ir, &symbols, guard, emit_asm) [crates/bf-codegen/src/lib.rs#L1088-L1149]
         │     ├─ bf_codegen::host_isa(ir, aot=false, release=true) -> bf_ir::verify_module [crates/bf-codegen/src/lib.rs#L931-L985]
         │     ├─ rt_abi::register_runtime_symbols(&mut jit_builder)           [crates/bf-codegen/src/rt_abi.rs#L172-L334]
         │     ├─ bf_codegen::compile_module(ir, isa, JITModule, native=false, ...) [crates/bf-codegen/src/lib.rs#L1177-L1553]
         │     │  ├─ rt_abi::declare_runtime_funcs (u0:0..20, u0:21.. user fns, remaining)
         │     │  ├─ .rodata buffers (header=0) + dyn vtables + FnValue metas + worker adapters
         │     │  ├─ lower_ir_function / foreign::import -> verify_function -> optimize -> define
         │     │  ├─ build_main_trampoline + build_test_trampoline + build_thunk_trampoline
         │     │  └─ lease.set(Box::new((type_ops.arena, guard)))
         │     └─ module.finalize_definitions()
         └─ jit.run_main() -> Result<i32, String>                              [crates/bf-codegen/src/lib.rs#L106-L113]
            ├─ bf_rt::bf_rt_init() -> hash::init_hash_seed()                   [crates/bf-rt/src/lib.rs#L56-L60]
            └─ extern "C" bf_main_trampoline() -> i32                          [crates/bf-codegen/src/lib.rs#L1583-L1677]
               ├─ (optional) bf_rt_args() -> Vec[Str]
               ├─ CallConv::Fast bf_fn_{main}_main([args])
               └─ exit code 0..=99 check (or #Ok / stderr print) -> return i32
```

### Call-Stack B: `bf test --check-leaks` with `testing.expect_exit`

```text
Parent: bf_cli::cmd_test(args)                                                 [crates/bf-cli/src/main.rs#L802-L1094]
├─ bundles::prepare(&root, tests=true, locked)                                 [crates/bf-cli/src/bundles.rs#L82-L84]
├─ discover_test_files(&root) -> Vec<PathBuf>
├─ compile_file(file, checked_overflow=true) -> filter (f.is_test && f.params.is_empty())
└─ Command::new(exe).args(["__run-test", file, fn_name, "--result-file", tmp]).output()
     │
     ▼ (Child OS Process)
Child: bf_cli::cmd_internal_run_test(args)                                     [crates/bf-cli/src/main.rs#L1097-L1141]
├─ set_runtime_env(&file_path)
├─ compile_file(&file_path, true) -> bridge::jit(&file_path, &compiled.ir, false)
├─ jit.run_test(fn_name) -> TestRunResult                                      [crates/bf-codegen/src/lib.rs#L121-L157]
│  ├─ bf_rt::bf_rt_init() + bf_rt_rc_raw_snapshot(&mut before)
│  ├─ bf_test_trampoline_{idx}_{name}(&mut out_msg)                            [crates/bf-codegen/src/lib.rs#L1682-L1787]
│  │  └─ (if test calls expect_exit) bf_rt_testing_expect_exit(expected, tid, out) [crates/bf-rt/src/testing_rt.rs#L78-L124]
│  │       └─ Command::new(BF_EXE_PATH).args(["__run-thunk", BF_CURRENT_SOURCE_FILE, tid])
│  │            │
│  │            ▼ (Grandchild OS Process)
│  │       Grandchild: bf_cli::cmd_internal_run_thunk(args)                    [crates/bf-cli/src/main.rs#L1144-L1178]
│  │       └─ compile_file -> bridge::jit -> jit.run_thunk(tid)                [crates/bf-codegen/src/lib.rs#L160-L168]
│  │            └─ bf_rt_init() -> bf_thunk_trampoline_{tid}() -> exit/trap code
│  ├─ (if out_msg != null) copy to String + bf_rt_str_drop(out_msg)
│  └─ bf_rt_rc_raw_snapshot(&mut after) -> bf_rt_rc_stats_diff
└─ fs::write(&result_file, serde_json::to_string(&res)) -> ExitCode(0 | 1)
     │
     ▼ (Back in Parent)
Parent: parse TestRunResult JSON -> delete tmp -> verify allocs==frees && sidecars_alloc==sidecars_freed && live_bytes==0
```

---

## 5. Platform Workarounds & Invariants Summary

| Mechanism / Workaround | Where Enforced | Why It Exists |
|---|---|---|
| **16 MiB compiler stack thread** | `bf-cli::main` ([main.rs](../../crates/bf-cli/src/main.rs#L35-L43)) | Windows defaults to a 1 MiB main thread stack; deep recursive parsing and HM unification overflow without an explicit 16 MiB stack. |
| **`BF_STRIP_DOCS` env handoff** | `run_cli` & `parse_source` ([main.rs](../../crates/bf-cli/src/main.rs#L47-L58), [L220-L227](../../crates/bf-cli/src/main.rs#L220-L227)) | Stripping `--strip-docs` before `--` and exporting `BF_STRIP_DOCS=1` guarantees `__run-test` and `__run-thunk` child workers match the parent's token stream. |
| **Static Linux musl bulk-memory JIT symbols** | `rt_abi::register_runtime_symbols` ([rt_abi.rs](../../crates/bf-codegen/src/rt_abi.rs#L173-L189)) | Statically linked musl `bf` binaries have no `dlsym` table for Cranelift libcalls, so `memcpy`, `memmove`, `memset`, and `memcmp` are bound explicitly into `JITBuilder`. |
| **Static Linux musl `dlopen` restriction** | `native::link_c_jit_dylib` ([native.rs](../../crates/bf-cli/src/native.rs#L349-L350)) | A statically linked musl executable cannot `dlopen` shared libraries for static C archives; fails fast directing the user to `bf build`. |
| **Windows JIT C DLL `/alternatename:_fltused=__ImageBase`** | `native::link_c_jit_dylib` ([native.rs](../../crates/bf-cli/src/native.rs#L244-L253)) | MSVC-compiled C objects using floating point reference `_fltused`; aliasing it to `__ImageBase` lets `/dll /noentry` link cleanly without a full CRT. |
| **Inline `probestack` on `x86_64`/`aarch64`** | `bf_codegen::host_isa` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L943-L951)) | Prevents stack-guard skipping on large unrolled visitor frames without linking an external `__cranelift_probestack` symbol. |
| **`WorkerLease` arena + FFI guard pinning** | `compile_module` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L1542)) | Keeps `TypeOpsArena` pointers and `dlopen`'d FFI libraries valid even if a spawned Blowfish thread outlives the calling scope. |
| **Pre-snapshot failure message drop** | `CompiledJit::run_test` ([lib.rs](../../crates/bf-codegen/src/lib.rs#L139-L148)) | Failure `Str` allocated by the test trampoline is copied and dropped *before* capturing `after`, so `--check-leaks` never blames the harness. |
