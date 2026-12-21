# Cranelift Codegen (`bf-codegen` — `lib.rs`)

## Executive Brief

`crates/bf-codegen/src/lib.rs` implements **Stage 5** of the Blowfish compiler: lowering verified Stage 4 Perceus SSA IR (`bf_ir::IrModule`) into Cranelift CLIF IR and native machine code. It drives three compilation outputs through one shared lowering pipeline ([`compile_module`](../../../crates/bf-codegen/src/lib.rs#L1200-L1553)):

1. **In-memory JIT (`cranelift-jit`):** [`compile_jit`](../../../crates/bf-codegen/src/lib.rs#L1107-L1109), [`compile_with_symbols`](../../../crates/bf-codegen/src/lib.rs#L1114-L1120), and [`compile_with_assembly`](../../../crates/bf-codegen/src/lib.rs#L1126-L1177) produce a runnable [`CompiledJit`](../../../crates/bf-codegen/src/lib.rs#L94-L169) handle for `bf run` and `bf test`.
2. **AOT Native Object (`cranelift-object`):** [`compile_object`](../../../crates/bf-codegen/src/lib.rs#L1050-L1097) emits a relocatable `.o`/`.obj` byte buffer plus serialized `TypeOps` metadata (`NativeObject`) for `bf build` and `--staticlib`.
3. **CLIF Inspection (`bf dump clif`):** [`inspect_clif`](../../../crates/bf-codegen/src/lib.rs#L1100-L1105) lowers and optimizes all functions into a `JITModule` and stops before relocation so snapshots never need to load foreign libraries.

### Upstream / Downstream Boundaries

- **Upstream:** Consumes `bf_ir::IrModule` and always runs `bf_ir::verify_module(ir)` inside [`host_isa`](../../../crates/bf-codegen/src/lib.rs#L931-L985) before touching Cranelift (including during [`object_target`](../../../crates/bf-codegen/src/lib.rs#L1038-L1049) cache-key queries so cached AOT builds cannot mask IR errors).
- **Downstream:** Emits calls into `libbf_rt` C-ABI hooks ([`layout-and-rt-abi.md`](./layout-and-rt-abi.md)), delegates `extern "C"` / `extern "rust"` thunks to [`foreign.rs`](../../../crates/bf-codegen/src/foreign.rs) ([`native-c-abi-foreign.md`](./native-c-abi-foreign.md)), and produces either executable JIT memory or a COFF/ELF/Mach-O object linked by `bf-cli`.

### Critical Invariants

> [!IMPORTANT]
> - **Internal vs. boundary calling conventions:** Every internal Blowfish function uses `CallConv::Fast` with flattened multi-value SSA parameters and multi-value returns (`[primary_ret..., mut_out_0..., mut_out_1...]`). External runtime hooks, entry trampolines (`bf_main_trampoline`, `bf_test_trampoline_*`, `bf_thunk_trampoline_*`), worker adapters, and `extern "C"` boundaries use the host C ABI (`isa.default_call_conv()`).
> - **Immortal `.rodata` sentinel:** All compile-time string literals, byte literals, top-level `const` boxes, and `FnValue` metadata structs are emitted into read-only data with `header = 0i64`. Both inline RC fast paths and runtime drop hooks treat `header == 0` as immortal no-ops.
> - **Lifetime of JIT descriptors & FFI libraries:** `CompiledJit` retains `Arc<bf_rt::WorkerLease>`, which owns the `TypeOpsArena` and the caller's FFI `guard: Box<dyn Send + Sync>`. Detached worker threads hold cloned leases so descriptors and dynamically loaded FFI symbols remain valid until all workers exit ([`compile_module`](../../../crates/bf-codegen/src/lib.rs#L1542)).
> - **Mandatory CLIF verification:** Every user function, C export wrapper, worker adapter, and entry trampoline is checked with `cranelift_codegen::verify_function` before code emission.

---

## Backend Architecture & ISA Configuration

```mermaid
flowchart TD
    IR["IrModule (Stage 4 Perceus SSA)"] --> VER["bf_ir::verify_module (in host_isa)"]
    VER --> ISA["host_isa (Cranelift TargetIsa + flags)"]
    ISA -->|"bf run / bf test"| JIT["JITModule (compile_with_assembly)"]
    ISA -->|"bf build / --staticlib"| AOT["ObjectModule (compile_object)"]
    ISA -->|"bf dump clif"| INSP["JITModule (inspect_clif, no finalize)"]

    JIT --> CM["compile_module (native=false)"]
    AOT --> CMA["compile_module (native=true)"]
    INSP --> CMI["compile_module (native=false, asm=false)"]

    CM --> FIN["module.finalize_definitions()"]
    FIN --> CJ["CompiledJit (main_ptr, test_ptrs, thunk_ptrs, WorkerLease)"]

    CMA --> META["Emit Export Data: bf_program_metadata"]
    META --> OBJ["NativeObject (object bytes, metadata JSON, ClifDump)"]

    CMI --> DUMP["ClifDump (pre_opt + post_opt CLIF)"]
```

### Target ISA Flags (`host_isa` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L931-L985))

| Cranelift Setting | Value | Rationale |
|---|---|---|
| `enable_probestack` | `"true"` (`x86_64` / `aarch64`) | Unrolled field visitors can produce multi-page stack frames; Windows requires touching guard pages sequentially to grow the stack. |
| `probestack_strategy` | `"inline"` (`x86_64` / `aarch64`) | Works in standalone/staticlib binaries without linking an external `__cranelift_probestack` helper. |
| `enable_multi_ret_implicit_sret` | `"true"` | Internal `Fast` calls return flattened composites and `mut` write-backs that exceed ISA return registers (even a 3-word `Bytes` view on x64). Cranelift injects a hidden return area transparently. |
| `enable_llvm_abi_extensions` | `"true"` | Required for `i128` and native ABI lowering extensions. |
| `opt_level` | `"speed"` if `release` else `"none"` | JIT (`compile_with_assembly` / `inspect_clif`) always passes `release = true`; AOT passes the CLI release flag. |
| `use_colocated_libcalls` | `"false"` | Libcalls (`memcpy`, etc.) may live in external archives or distant memory regions. |
| `is_pic` | `"true"` iff `aot && !cfg!(windows)` | Position-independent code for ELF/Mach-O AOT objects; disabled on Windows and JIT. |

> [!WARNING]
> **Windows ARM64 COFF relocation workaround ([`object_refs`](../../../crates/bf-codegen/src/lib.rs#L1185-L1198)):** Cranelift `0.138` cannot encode near page relocations in ARM64 COFF objects. Whenever `native && cfg!(all(windows, target_arch = "aarch64"))`, `object_refs` forces `colocated = false` on every `GlobalValueData::Symbol` and every `dfg.ext_funcs` entry before verification and definition so the Windows loader rebases full addresses.

### Compilation Pipeline (`compile_module` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L1200-L1553))

```python
# crates/bf-codegen/src/lib.rs#L1200-L1553 — compile_module
def compile_module(ir: IrModule, isa: TargetIsa, module: Module,
                   native: bool, assembly: bool, guard: Any) -> Built:
    disassembler = isa.to_capstone() if assembly else None

    # 1. Declare 21 core runtime symbols (u0:0..u0:20), then all user functions
    #    (u0:21.., CallConv::Fast, Linkage::Local), then remaining runtime hooks.
    rt, fn_ids = declare_runtime_funcs(module, ptr_ty, c_conv, declare_user_fns)

    # 2. Configure TypeOps descriptor strategy:
    #    - native=True  -> import `bf_native_descriptor(usize) -> *const TypeOps`
    #    - native=False -> direct JIT pointer constants from local TypeOpsArena
    type_ops = Descriptors(lookup=declare_bf_native_descriptor() if native else None)
    lease = Arc(WorkerLease.new())

    # 3. Emit immortal 8-byte-aligned .rodata blobs (header == 0i64):
    #    string_table, bytes_table, default "assertion failed", const_table
    string_data_ids = [define_rodata_buf(s) for s in ir.string_table]
    bytes_data_ids  = [define_rodata_buf(b) for b in ir.bytes_table]
    const_data_reprs = [define_rodata_const_entry(c.ty, c.val) for c in ir.const_table]

    # 4. Emit read-only dyn vtables: [meta_const_ptr, fn_ptr_0, fn_ptr_1, ...]
    vtables = emit_dyn_vtables(ir, const_data_reprs, fn_ids)

    # 5. Emit 24-byte BfClosureEnvHeader { 0, 0, name_str_ptr } for FnValue insts
    fn_name_meta_ids = emit_fn_name_metas(ir, string_data_ids)

    # 6. Emit C-ABI -> Fast worker entry adapters for each distinct Spawn closure type
    adapters = emit_worker_adapters(ir, c_conv)

    # 7. Lower, verify, optimize, define, and optionally disassemble each user fn
    for idx, f in enumerate(ir.functions):
        ctx.func.signature = build_fn_signature(f, ir.type_defs, ptr_ty, CallConv.Fast)
        if f.foreign and not f.foreign.export:
            foreign.import(module, ctx, f, ir, idx, rt, type_ops)
        else:
            lower_ir_function(f, ...)
        if native and f.foreign and f.foreign.export:
            foreign.export(module, f, ir, idx, fn_ids[idx], rt, type_ops)

        object_refs(ctx.func, native)
        verify_function(ctx.func, isa)
        pre_opt, pre_cnt = dump_and_count(ctx.func)
        ctx.optimize(isa)
        post_opt, post_cnt = dump_and_count(ctx.func)
        ctx.set_disasm(assembly)
        module.define_function(fn_ids[idx], ctx)
        asm, code_size = disassemble_with_capstone(ctx, disassembler)

    # 8. Emit exported C-ABI entry trampolines:
    #    bf_main_trampoline, bf_test_trampoline_{idx}_{name}, bf_thunk_trampoline_{tid}
    trampoline_id  = emit_main_trampoline_if_present(ir)
    test_func_ids  = emit_test_trampolines(ir)
    thunk_func_ids = emit_thunk_trampolines(ir)

    # 9. Bind arena + FFI guard into WorkerLease for detached thread safety
    lease.set((type_ops.arena, guard))
    return Built(...)
```

### AOT Metadata Export (`compile_object` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L1050-L1097))

When building an AOT `NativeObject`, `compile_object` serializes `(&ir.type_defs, &compiled.recipes)` as JSON into `NativeObject.metadata`. Whenever `ir.main_fn.is_some()` or any function is an `export`, it also defines an exported read-only data symbol **`bf_program_metadata`** laid out as:

```text
Offset 0..8      : metadata_len (u64, little-endian)
Offset 8..8+len  : UTF-8 JSON of (Vec<IrTypeDef>, Vec<Recipe>)
```

The prebuilt runtime archive (`bf-standalone` / `bf-staticlib`) reads `bf_program_metadata` directly at startup to reconstruct `TypeOps` descriptors without needing a generated Rust wrapper crate.

---

## Multi-Value SSA Lowering, Calling Conventions & Trampolines

### Internal `CallConv::Fast` Signatures (`build_fn_signature` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L1554-L1573))

Every Blowfish `ValueId` maps in `lower_ir_function` to a `Vec<Value>` whose length and Cranelift types match `layout::clif_types(ty, type_defs, ptr_ty)` (0 registers for `Unit`/`Never`, 1 for scalars/boxed pointers, 2 for `Dyn`/`Fn`, 3 for `Bytes`, `1 + qwords` for unboxed `Variant`, flattened fields for unboxed composites).

```python
# crates/bf-codegen/src/lib.rs#L1554-L1573 — build_fn_signature
def build_fn_signature(f: IrFunction, type_defs, ptr_ty, conv: CallConv) -> Signature:
    sig = Signature(conv)
    for p in f.params:
        sig.params.extend(clif_types(p.ty, type_defs, ptr_ty))
    sig.returns.extend(clif_types(f.ret_ty, type_defs, ptr_ty))
    for mut_idx in f.mut_param_indices:
        sig.returns.extend(clif_types(f.params[mut_idx].ty, type_defs, ptr_ty))
    return sig
```

At every `IrInst::Call` ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L5337-L5359)) and `IrTerminator::Return` ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L5495-L5504)), the primary return registers occupy the prefix `results[0..ret_cnt]`, and each in-out `mut` parameter's updated registers occupy consecutive slices immediately after. Block parameters (`Jump` / `BrIf`) flatten multi-register values in the same order.

### Entry Trampolines & Worker Adapters

| Symbol | C-ABI Signature | Behavior & Cleanup | Source |
|---|---|---|---|
| `bf_main_trampoline` | `extern "C" fn() -> i32` | If `main` takes `args`, calls `bf_rt_args()`; if `ParamMode::Borrowed`, drops `args` via `bf_rt_vec_drop` after `main` returns. For `Int(I32/I64)`, checks `0 <= code <= 99` via [`emit_exit_code_range_check`](../../../crates/bf-codegen/src/lib.rs#L1808-L1826) (trapping via `bf_rt_trap_invalid_exit` + user trap 1 otherwise). For `Variant`, `#Ok` drops RC value and returns `0`; any other arm formats via `ops_to_str`, prints to stderr (`is_err = 1`), drops message and variant, and returns `1`. | [`build_main_trampoline`](../../../crates/bf-codegen/src/lib.rs#L1583-L1677) |
| `bf_test_trampoline_{idx}_{name}` | `extern "C" fn(out_msg: *mut *mut BfBufHeader) -> u8` | Initializes `*out_msg = null`. Calls `test_*`. On `Variant` `#Ok`: drops RC value, returns `1`. On `#Fail(Str)`: extracts the `Str` payload (offset `payload_off` if boxed, `res[1]` if unboxed), bumps RC via `emit_rc_dup_ptr`, stores into `*out_msg`. On any other error arm: formats via `ops_to_str`. Always drops returned RC value before returning `0`/`1` so `--check-leaks` sees zero harness leaks. | [`build_test_trampoline`](../../../crates/bf-codegen/src/lib.rs#L1682-L1787) |
| `bf_thunk_trampoline_{tid}` | `extern "C" fn() -> i32` | Invokes lifted `testing.expect_exit` thunk, drops any RC return value via `ops_drop`, returns `0`. | [`build_thunk_trampoline`](../../../crates/bf-codegen/src/lib.rs#L1790-L1806) |
| Anonymous worker adapter | `extern "C" fn(fn_ptr, env_ptr, inbox_or_unused, out_packet)` | Bridges host thread entry to `CallConv::Fast` `call_indirect(fn_ptr, env_ptr[, inbox])`, then writes multi-value return into `out_packet` via `store_val_to_mem`. | [`compile_module`](../../../crates/bf-codegen/src/lib.rs#L1301-L1354) |

### JIT Execution Harness (`CompiledJit` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L94-L169))

- `run_main()` calls `bf_rt::bf_rt_init()` then invokes `bf_main_trampoline`.
- `run_test(name)` calls `bf_rt_init()`, takes `bf_rt_rc_raw_snapshot(&mut before)`, invokes the test trampoline, reads & drops any `*mut BfBufHeader` failure message, takes `after`, and computes `RcStatsReport` via `bf_rt_rc_stats_diff` (producing `allocs`, `frees`, `live_bytes`, `fbip_reuses`, `sidecars_alloc`, `sidecars_freed`).
- `run_thunk(thunk_id)` calls `bf_rt_init()` then invokes `bf_thunk_trampoline_{tid}`.
- Before building the JIT module, [`compile_with_assembly`](../../../crates/bf-codegen/src/lib.rs#L1133-L1147) verifies that every foreign import (`ext.source.is_some()` -> `__bf_import_{i}`, C import -> `ext.symbol`) is present in `symbols`, returning an error rather than crashing in Cranelift relocation.

---

## Immortal `.rodata` Constants, Vtables & `FnValue` Metadata

```python
# crates/bf-codegen/src/lib.rs#L214-L226 — RodataConstRepr
class RodataConstRepr(Enum):
    DirectPtr(data_id: DataId)             # Boxed heap object [header=0 | payload] or Str BfBufHeader
    Bytes(data_id: DataId, len: int)       # Bytes literal: BfBufHeader + (offset=0, len)
    UnboxedBytes(data_id: DataId)          # Raw aligned bytes loaded via load_val_from_mem
    ZeroSized                              # Unit, [T; 0], empty record/tuple
```

### Static Buffer & Metadata Layouts

1. **Immortal `BfBufHeader` ([`build_rodata_buf`](../../../crates/bf-codegen/src/lib.rs#L172-L179)):** Used for `string_table`, `bytes_table`, `"assertion failed"`, and `Str`/`Bytes` constants. 8-byte aligned:
   ```text
   0..8   : header = 0i64 (immortal sentinel)
   8..16  : cap    = bytes.len() as u64
   16..24 : len    = bytes.len() as u64
   24..   : raw UTF-8 / byte payload
   ```
2. **Immortal `FnValue` `BfClosureEnvHeader` ([`define_fn_name_meta`](../../../crates/bf-codegen/src/lib.rs#L196-L212)):** 24 bytes, 8-byte aligned, emitted once per distinct `StringId` referenced by `IrInst::FnValue`:
   ```text
   0..8   : header   = 0i64 (immortal)
   8..16  : env_ops  = 0u64 (no captures)
   16..24 : name_str = relocated DataId of "<fn name>" Str buffer
   ```
3. **Read-only `dyn` Vtables ([`compile_module`](../../../crates/bf-codegen/src/lib.rs#L1253-L1285)):** Emitted once per unique `(meta_const_id, Vec<fn_idx>)` key in `MakeClosure { vtable: Some(key), .. }`:
   ```text
   0..8           : relocated DataId of concrete type metadata constant (slot 0)
   8..(k+1)*8     : relocated FuncId addresses of adapter functions fn_ids[idx] (slots 1..=k)
   ```

### Constant Encoding Rules (`define_rodata_const_entry`, `define_boxed_rodata_const`, `encode_const_inline`, `encode_c_field` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L246-L917))

- **Boxed constants (`ty.is_boxed()`):** Allocate `alloc_sz` zero bytes from `ty.boxed_alloc_metrics(type_defs)`. Bytes `0..8` remain `0i64` (immortal). For boxed `Variant`/`Adt`, `tag_idx` is written at byte `HEAP_HEADER_BYTES` (offset `8`) and arm payloads at `payload_off + field_off`.
- **Nested relocations:** Whenever an inline field is `Str`, `Bytes`, or a nested boxed type, a child `.rodata` `DataId` is emitted and recorded in `relocs: Vec<(usize, DataId)>`; [`define_rodata_blob`](../../../crates/bf-codegen/src/lib.rs#L228-L244) attaches every relocation via `data_desc.write_data_addr(off, gv, 0)`.
- **`ArrayRepeat` optimization:** Encodes the repeated element once into a temporary buffer `one` with relative `one_relocs`, then stamps `one` across `0..n` shifting each relocation by `base + roff`.
- **`repr(C)` constant flattening ([`encode_c_field`](../../../crates/bf-codegen/src/lib.rs#L533-L606)):** C records cannot hold pointers to standalone boxed Blowfish arrays; `encode_c_field` recursively flattens nested `Array` and `Nominal::Record` fields inline at their C field offsets with zero standalone array box relocations.
- **`Nullable` constants:** `HirConstVal::Null` writes nothing (relying on zero-initialized buffer for both niche and tagged nullables); `Some(v)` or widened `v` writes either directly (null-niche) or tag byte `1` at `off` + inner value at `off + align_up(1, ial.max(1))`.

---

## `TypeOps` Descriptor Table Emission (`Descriptors` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L986-L1030))

Runtime routines (`ops_dup`, `ops_drop`, `ops_eq`, `ops_hash`, `ops_to_str`, `vec_*`, `map_*`, `box_drop`, `mark_shared`, `os_call`, `conc_spawn`) require `*const TypeOps` runtime type descriptors. `Descriptors` abstracts JIT vs. AOT emission:

```python
# crates/bf-codegen/src/lib.rs#L986-L1030 — Descriptors
@dataclass
class Descriptors:
    arena: TypeOpsArena              # Used directly in JIT mode
    lookup: Optional[FuncId]         # Some(bf_native_descriptor) in AOT mode
    current: Optional[FuncRef]       # Per-function FuncRef to bf_native_descriptor
    indices: dict[Recipe, int]       # Deduplication map for AOT recipe table
    recipes: list[Recipe]            # Serialized into bf_program_metadata

    def emit(self, fb, recipe: Recipe, defs, lease_ptr) -> Value:
        if self.current is not None:
            # AOT mode: deduplicate recipe index and call bf_native_descriptor(idx)
            idx = self.indices.setdefault(recipe, append_and_return_index(self.recipes, recipe))
            return fb.call(self.current, [iconst(I64, idx)])[0]
        else:
            # JIT mode: materialize raw pointer in TypeOpsArena and embed as immediate i64
            match recipe:
                case Recipe.Value(t):       ptr = self.arena.get_or_build(t, defs)
                case Recipe.Environment(ts): ptr = self.arena.build_closure_env_ops(ts, defs)
                case Recipe.Lease:          ptr = lease_ptr
            return iconst(I64, ptr)
```

---

## Perceus Biased RC, FBIP Reuse & `MarkShared` Lowering

### Inline Biased RC Fast Path (`emit_rc_dup_ptr` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L1830-L1859))

Blowfish heap headers encode ownership state in a signed 64-bit word (`header: i64`):
- `0` -> **immortal** `.rodata` (no-op)
- `1..i64::MAX` -> **thread-local biased RC** (fast-path non-atomic increment)
- `i64::MAX` -> **saturated** (must go to slow path)
- `< 0` -> **shared atomic** or **tagged sidecar** (`Weak` observer attached; must go to slow path)

```mermaid
flowchart TD
    START["emit_rc_dup_ptr(ptr)"] --> NULL{"ptr != 0?"}
    NULL -->|"false (null niche)"| DONE["done_bb"]
    NULL -->|"true"| LOAD["hdr = atomic_load.i64(ptr)"]
    LOAD --> BIASED["biased = hdr - 1"]
    BIASED --> RANGE{"biased <_u (i64::MAX - 1)?"}
    RANGE -->|"true (1 <= hdr < i64::MAX)"| FAST["store.i64(hdr + 1, ptr) [non-atomic]"]
    FAST --> DONE
    RANGE -->|"false (0, i64::MAX, or < 0)"| IMM{"hdr != 0?"}
    IMM -->|"false (immortal .rodata)"| DONE
    IMM -->|"true (shared / sidecar / saturated)"| SLOW["call bf_rt_rc_dup(ptr)"]
    SLOW --> DONE
```

> [!TIP]
> Notice the single-branch range trick: `biased = hdr.wrapping_sub(1); biased <u (i64::MAX - 1)`. Because `0 - 1 = u64::MAX` and negative headers have bit 63 set (`>= 2^63`), one unsigned comparison simultaneously filters out immortal `0`, saturated `i64::MAX`, shared negative counts, and sidecar-tagged pointers.

### `IsUnique`, `Dup`, `Drop`, `DropReuse`, `AllocReuse`, `MarkShared`, `Weak`

| IR Instruction | Lowering Strategy | Source |
|---|---|---|
| `IsUnique` | `ptr != 0` ? (`atomic_load.i64(ptr) == 1`) : `0`. Shared, sidecar, immortal, and aliased objects all evaluate to `false`. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L2325-L2346) |
| `Dup` (`emit_dup_value`) | Boxed types and `Str`/`Bytes`/`Vec`/`Map`/`RawVal` -> `emit_rc_dup_ptr(v[0])`. `Fn` -> `emit_rc_dup_ptr(v[1])` (`env_ptr`). Null-niche `Nullable(T)` -> recurse on `T` (`emit_rc_dup_ptr` guards `ptr != 0`). All other RC composites (`Record`, `Tuple`, `Array`, `Variant`, `Dyn`, tagged `Nullable`) -> spill to stack slot + `bf_rt_ops_dup(addr, ops)`. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L5511-L5546) |
| `Drop` (`emit_drop_value`) | Boxed -> `bf_rt_box_drop(v[0], ops)`. `Str`/`Bytes` -> `bf_rt_str_drop(v[0])`. `Vec(E)` -> `bf_rt_vec_drop(v[0], ops(E))`. `Map(K,V)` -> `bf_rt_map_drop(v[0], ops(K), ops(V))`. `RawVal(E)` -> `bf_rt_rawval_drop(v[0], ops(E))`. `Fn` -> `bf_rt_closure_drop(v[1])`. Null-niche `Nullable(T)` -> recurse (every drop hook treats `0x0` as no-op). Other RC composites -> stack slot + `bf_rt_ops_drop(addr, ops)`. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L5549-L5600) |
| `DropReuse` | `RawVal` -> `bf_rt_rawval_write_prepare` if `observer_write` else `bf_rt_rawval_drop_reuse`. Boxed `Record`/nominal `Record` -> `bf_rt_boxed_record_drop_reuse`. Boxed `Variant`/nominal `Adt` -> `bf_rt_boxed_variant_drop_reuse`. Returns a `ReuseToken` pointer (`0` if not reusable). | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L2347-L2395) |
| `AllocBox` / `AllocReuse` | Spills `elem_ty` to stack slot and calls `bf_rt_rawval_alloc` / `bf_rt_rawval_alloc_reuse(token, slot, e_ops)`. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L2396-L2419) |
| `AllocBoxedRecord` / `AllocReuseRecord` | Calls `bf_rt_alloc_box` or `bf_rt_box_alloc_reuse(token, alloc_sz, align)`, stores fields at `payload_off + foff`. RC fields inside `repr(C)` records route through `bf_rt_c_field(..., write=1)`. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L2653-L2698) |
| `AllocBoxedVariant` / `AllocReuseVariant` | Calls `bf_rt_alloc_box` or `bf_rt_box_alloc_reuse`, stores `tag_idx: i8` at offset `8` (`HEAP_HEADER_BYTES`), stores arm payloads at `payload_off + poff`. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L2516-L2577) |
| `MarkShared` | Spills value to stack slot and invokes `bf_rt_mark_shared(addr, ops)` to transition an object graph to atomic shared RC before cross-thread send/spawn. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L2250-L2257) |
| `WeakNew` / `WeakUpgrade` | Calls `bf_rt_weak_new` / `bf_rt_weak_upgrade` on `words[0]`. On `WeakUpgrade` of multi-word targets (`Bytes`, `Dyn`, `Fn`), zeros `words[1..]` via `select(live, word, 0)` so canonical `null` never carries stale slice or vtable metadata. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L2272-L2293) |
| `WeakIsAlive` / `WeakDup` / `WeakDrop` | Direct calls to `bf_rt_weak_is_alive`, `bf_rt_weak_dup`, `bf_rt_weak_drop` on `words[0]`. | [lib.rs](../../../crates/bf-codegen/src/lib.rs#L2294-L2307) |

### Peephole Move Optimization in `VariantPayload` ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L2612-L2643))

When lowering `IrInst::VariantPayload`, `lower_ir_function` peeks at the next instruction (`insts.peek()`). If:
1. `payload_ty.is_rc()`,
2. `!variant_ty.is_boxed()` (inline unboxed variant),
3. the matched arm has **exactly 1 field** (so no sibling fields require dropping), and
4. the immediately following instruction is `IrInst::Drop { val: v, ty }` for the exact same variant value,

then codegen consumes the `Drop` (`insts.next()`) and **transfers ownership directly** without emitting either a `dup` on the payload or a `drop` on the variant wrapper.

---

## Inline Fast Paths & Notable Instruction Lowerings

### Inline Bounds-Checked `Vec` & `Bytes` Indexing ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L1974-L2017), [L4537-L4730](../../../crates/bf-codegen/src/lib.rs#L4537-L4730))

- **`direct_vec_element(ty)`:** True for non-RC, non-boxed, non-zero-sized inline `Int`, `Float`, `Char`, `Bool`, `Record`, `Tuple`, and `Nominal` elements.
- **`checked_access(fb, idx, len, unique)`:** Branches to `fast` if `idx <_u len` (and `unique` when writing) and marks `slow` with `fb.set_cold_block(slow)`. Never speculates a payload load before the bounds check.
- **`Vec` `IndexRead` (direct element):** Loads `len` from `BfBufHeader.len`, checks `idx <_u len`, computes `base + idx * size + align_up(24, align)` (`vec_slot`), and loads directly; cold path traps via `bf_rt_vec_index` + user trap 1.
- **`Vec` `IndexWrite` (direct element):** Loads `len` and `hdr = atomic_load.i64(buf)`. Fast path triggers only when `idx <_u len && hdr == 1` (unique thread-local buffer), writing in-place; shared/sidecar/OOB falls through to cold `bf_rt_vec_set` (which handles CoW cloning or OOB trap).
- **`Bytes` `IndexRead`:** Checks `idx <_u recv[2]` (`len`), loads byte directly at `recv[0] + recv[1] + idx + 24`; cold path calls `bf_rt_bytes_index` + trap 1.
- **`BytesSlice` ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L3796-L3879)):** Completely inline! Validates inclusive end (`end <_u len`) *before* `end + 1` so `usize::MAX` cannot wrap into a valid empty slice, validates `lo <= hi`, selects zeroed payload on failure, and conditionally retains `buf` via `emit_rc_dup_ptr` (which is a no-op when `buf == 0`).
- **`BytesTryToArray` ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L3880-L3918)):** Checks `recv[2] == len`, copies bytes inline via `fb.emit_small_memory_copy` into either a zeroed stack slot (`<= 32B`) or fresh `alloc_box` (`> 32B`), and packs `[#Ok([u8; N]) | #LengthMismatch]`.
- **`MapGet` specialized fast path ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L4028-L4045)):** `Map<Bytes, i64|u64|isize|usize>` calls specialized `bf_rt_map_get_bytes_word(map, k_ptr, out_ptr)` instead of generic `bf_rt_map_get`.
- **`Float.parse` lazy import ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L3672-L3677)):** Calls `rt_abi::declare_float_parse(module)` on demand so programs without `Float.parse` keep unchanged symbol numbering.

### Closures & Dynamic Dispatch (`MakeClosure`, `FnValue`, `CallIndirect` — [lib.rs](../../../crates/bf-codegen/src/lib.rs#L3045-L3207))

- **Zero-capture closure:** `[fn_ptr, 0]` (`env_ptr = 0`).
- **Capturing closure:** Allocates box via `bf_rt_alloc_box(alloc_size, max_align.max(8))` using `bf_ir::compute_closure_env_layout(&cap_tys)`, stores `Recipe::Environment(cap_tys)` at offset 8 (`env_ops`), `0` at offset 16 (`name_str`), and captured values at computed offsets.
  - Plain closure -> `[fn_ptr, env_ptr]`.
  - Dynamic interface object (`vtable = Some(key)`) -> `[env_ptr, vtable_ptr]`.
- **`CallIndirect`:**
  - `slot = None` (`Fn`): calls `callee[0]` passing hidden first arg `callee[1]` (`env_ptr`).
  - `slot = Some(0)` (`dyn` metadata query): loads `*(callee[1] + 0)` and returns it directly without calling!
  - `slot = Some(i)` (`dyn` method dispatch): loads function pointer `*(callee[1] + i * 8)` and calls it passing `callee[0]` (`env_ptr`) as hidden arg 0.
- **`CallIndirect` `mut_out`:** Supports single `mut` receiver write-back by appending `clif_types(mut_ty)` to the indirect signature's return list.

### Checked vs. Wrapping Arithmetic & Casts ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L5601-L5926))

```python
# crates/bf-codegen/src/lib.rs#L5601-L5693 — emit_int_binop (for <= 64-bit ints)
def emit_int_binop(fb, k: IntKind, op: IrBinOp, a, b, checked: bool):
    match op:
        case Add | Sub:
            if checked:
                res, ov = (sadd_overflow / uadd_overflow / ssub_overflow / usub_overflow)(a, b)
                emit_trap_if(fb, ov, trap_overflow)   # calls bf_rt_trap_overflow + trap(user 1)
                return res
            return iadd(a, b) / isub(a, b)
        case Mul:
            if checked and k.bit_width() < 64:
                # Widen to i64, multiply, range-check against [min_signed, max_unsigned], ireduce
                prod64 = imul(ext64(a), ext64(b))
                ov = out_of_range(prod64, k)
                emit_trap_if(fb, ov, trap_overflow)
                return ireduce(int_clif_type(k), prod64)
            elif checked: # 64-bit
                res, ov = (smul_overflow / umul_overflow)(a, b)
                emit_trap_if(fb, ov, trap_overflow)
                return res
            return imul(a, b)
        case Div | Rem:
            # ALWAYS checked, even in wrapping mode!
            emit_trap_if(fb, b == 0, trap_div_zero)
            if k.is_signed():
                emit_trap_if(fb, (a == k.min_signed()) & (b == -1), trap_overflow)
            return (sdiv / udiv / srem / urem)(a, b)
```

- **128-bit integers (`i128` / `u128`):** Split via `fb.ins().isplit(v)` into `(lo, hi)` `i64` pairs and routed through `bf_rt_int128_binop` (`op_code`: `0=Add, 1=Sub, 2=Mul, 3=Div, 4=Rem`, `out_lo_ptr`/`out_hi_ptr` in a 16-byte stack slot, reassembled via `iconcat`). Unary negation calls `int128_binop(Sub, 0, v)`.
- **Unary `Neg` (`<= 64-bit`):** When `checked`, traps if `v == k.min_signed()` before `ineg(v)`.
- **Float `Rem`:** Lowered inline as `a - trunc(a / b) * b` ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L5102-L5107)).
- **Casts:**
  - `Widen` (`emit_widen`): `sextend`/`uextend`, `fpromote`, or `fcvt_from_sint`/`fcvt_from_uint` (widening `< 32`-bit ints to `I32` first because Cranelift `fcvt_from_*` expects `>= I32`).
  - `TruncCast` (`emit_trunc_cast`): `ireduce`/`sextend`/`uextend`, `fdemote`/`fpromote`, saturating `fcvt_to_sint_sat`/`fcvt_to_uint_sat` (widening target `< 32`-bit ints through `I32` then `ireduce`), and runtime helpers `bf_rt_f64_to_int128`, `bf_rt_int128_to_f64`, `bf_rt_int128_to_f32`.
  - `TryCast` (`emit_try_cast`): Widens integer inputs to `I128`, splits `(src_lo, src_hi)`, calls `bf_rt_try_int_to_int` or `bf_rt_try_f64_to_int`, and returns `[is_ok: I8, payload]` (`IrType::CheckedOverflow`).
- **Trap codes:** `TrapCode::unwrap_user(1)` immediately follows non-returning runtime trap calls (`trap_overflow`, `trap_div_zero`, `trap_invalid_exit`, `array_oob_trap`, `bytes_index`, `vec_index`); `TrapCode::unwrap_user(2)` implements `IrTerminator::Unreachable`.

---

## CLIF Verification, Optimization & Disassembly (`bf dump clif` / `--emit`)

For every user function in `compile_module` ([lib.rs](../../../crates/bf-codegen/src/lib.rs#L1397-L1437)):

1. `object_refs(&mut ctx.func, native)` patches ARM64 COFF relocations if needed.
2. `verify_function(&ctx.func, &*isa)` runs on the unoptimized CLIF.
3. `pre_opt = ctx.func.display().to_string()` and `pre_opt_inst_count = count_clif_insts(&ctx.func)` are captured.
4. `ctx.optimize(&*isa, &mut ControlPlane::default())` runs Cranelift's e-graph mid-end optimizer.
5. `post_opt` and `post_opt_inst_count` are captured.
6. `ctx.set_disasm(assembly)` + `module.define_function(fn_ids[idx], &mut ctx)` compiles to machine code.
7. When `assembly == true` (`compile_object` or `compile_with_assembly(..., true)`), `ctx.compiled_code().disassemble(Some(&ctx.func.params), cs)` uses Capstone to retain an annotated native disassembly listing alongside `code_size` in [`ClifFnDump`](../../../crates/bf-codegen/src/lib.rs#L45-L53).

---

## Key Flow Call-Stacks

### Flow A: JIT Compile & Execute `main`

```text
bf_codegen::compile_jit(ir)                                    [lib.rs#L1107]
 └─ bf_codegen::compile_with_symbols(ir, &[], guard)           [lib.rs#L1114]
     └─ bf_codegen::compile_with_assembly(ir, &[], guard, false) [lib.rs#L1126]
         ├─ bf_codegen::host_isa(ir, aot=false, release=true)  [lib.rs#L931]
         │   └─ bf_ir::verify_module(ir)                       (Stage 4 IR check)
         ├─ rt_abi::register_runtime_symbols(&mut jit_builder) [rt_abi.rs#L172]
         ├─ bf_codegen::compile_module(ir, isa, JITModule, native=false, ...) [lib.rs#L1200]
         │   ├─ rt_abi::declare_runtime_funcs(...)             [rt_abi.rs#L361]
         │   ├─ define_rodata_buf / define_rodata_const_entry  [lib.rs#L181, L246]
         │   ├─ for each fn: lower_ir_function(...)            [lib.rs#L2019]
         │   │   ├─ Descriptors::emit (direct TypeOpsArena ptr)[lib.rs#L1002]
         │   │   └─ emit_rc_dup_ptr / emit_dup_value / emit_drop_value
         │   ├─ verify_function + ctx.optimize + define_function
         │   ├─ build_main_trampoline(...)                     [lib.rs#L1583]
         │   └─ lease.set(Box::new((type_ops.arena, guard)))   [lib.rs#L1542]
         └─ module.finalize_definitions()                      [lib.rs#L1159]
CompiledJit::run_main(&self)                                   [lib.rs#L106]
 ├─ bf_rt::bf_rt_init()
 └─ extern "C" bf_main_trampoline() -> i32
     └─ CallConv::Fast bf_fn_{main}_main([args])
```

### Flow B: AOT Object Emission (`bf build` / `--staticlib`)

```text
bf_codegen::compile_object(ir, release)                        [lib.rs#L1050]
 ├─ bf_codegen::host_isa(ir, aot=true, release)                [lib.rs#L931]
 ├─ bf_codegen::compile_module(ir, isa, ObjectModule, native=true, assembly=true, ...)
 │   ├─ declare_function("bf_native_descriptor", Import)       [lib.rs#L1227]
 │   ├─ for each fn:
 │   │   ├─ lower_ir_function -> Descriptors::emit emits call bf_native_descriptor(idx)
 │   │   ├─ if export: foreign::export(...)                    [foreign.rs#L1122]
 │   │   ├─ object_refs(&mut ctx.func, native=true)            [lib.rs#L1185]
 │   │   └─ define_function + Capstone disassemble             [lib.rs#L1424]
 │   └─ build_main_trampoline (if ir.main_fn.is_some())        [lib.rs#L1448]
 ├─ serde_json::to_vec(&(&ir.type_defs, &compiled.recipes))    [lib.rs#L1069]
 ├─ declare_data("bf_program_metadata", Export) + define_data  [lib.rs#L1079]
 └─ module.finish().emit() -> Vec<u8> (.o / .obj bytes)        [lib.rs#L1089]
```
