# Value Layout & Runtime C-ABI (`bf-codegen` — `layout.rs` & `rt_abi.rs`)

## Executive Brief

`crates/bf-codegen/src/layout.rs` and `crates/bf-codegen/src/rt_abi.rs` form the representation and runtime-interface layer of `bf-codegen`:

- **`layout.rs`** defines the exact mapping between Stage 4 `bf_ir::IrType` values, multi-word Cranelift SSA registers (`clif_types`), and in-memory layouts (`store_val_to_mem` / `load_val_from_mem` / `alloc_slot_for_type`) used when crossing into `libbf_rt`'s generic `*const u8`/`*mut u8` C-ABI hooks or storing into Perceus heap boxes.
- **`rt_abi.rs`** declares the Cranelift `Signature` and `FuncId` for every `libbf_rt` runtime symbol ([`RuntimeFuncs`](../../../crates/bf-codegen/src/rt_abi.rs#L10-L170)) and registers all host function pointers into `cranelift_jit::JITBuilder` ([`register_runtime_symbols`](../../../crates/bf-codegen/src/rt_abi.rs#L172-L334)).

### Upstream / Downstream Boundaries

- **Upstream:** Re-exports single-source-of-truth memory layout calculators directly from the runtime crate: `pub use bf_rt::arena::{composite_field_offsets, mem_layout, variant_payload_layout}` ([`layout.rs`](../../../crates/bf-codegen/src/layout.rs#L7)). This guarantees that Cranelift stack slots, Perceus box layouts, and `TypeOps` runtime visitors agree byte-for-byte.
- **Downstream:** Consumed by `lib.rs` (for all instruction lowering, trampolines, and `.rodata` encoding) and `foreign.rs` (for C-ABI and slot-array FFI marshaling).

### Critical Invariants

> [!IMPORTANT]
> - **Boxed vs. Inline threshold (`> 32B`):** Any `IrType` where `ty.is_boxed()` is true collapses to a single `ptr_ty` SSA register pointing to `[header: i64 | payload]`. Unboxed composites (`<= 32B`) are flattened completely into scalar SSA registers.
> - **Null niche (`0x0`):** `Nullable(inner)` where `inner.uses_null_niche()` uses the exact same register sequence as `inner` with `0` in word 0 representing `null` (and trailing words zeroed on canonical `null`). Non-niche nullables prepend a `types::I8` presence tag.
> - **Deterministic `FuncId` numbering:** [`declare_runtime_funcs`](../../../crates/bf-codegen/src/rt_abi.rs#L361-L680) MUST declare the 21 Sprint 1 core symbols (`u0:0..u0:20`) *before* user functions (`u0:21..`) and all remaining runtime hooks *after*, and `bf_rt_float_parse` is declared lazily only on demand ([`declare_float_parse`](../../../crates/bf-codegen/src/rt_abi.rs#L337-L341)) so CLIF snapshots retain deterministic symbol indices.

---

## Cranelift SSA Register Representation (`clif_types`)

Every Blowfish `IrType` lowers to a deterministic sequence of Cranelift register `Type`s ([`clif_types`](../../../crates/bf-codegen/src/layout.rs#L52-L133), [`int_clif_type`](../../../crates/bf-codegen/src/layout.rs#L14-L22)):

| `IrType` | SSA Registers (`clif_types`) | In-Memory Layout (`store_val_to_mem` / `load_val_from_mem`) |
|---|---|---|
| Any `ty.is_boxed()` (`> 32B` composite, recursive ADT, etc.) | `[ptr_ty]` | Single 8-byte pointer at `offset + 0` pointing to `[header: i64 \| pad \| payload]` |
| `Unit`, `Never` | `[]` (0 regs) | No load/store (0 bytes) |
| `Int(I8/U8)`, `Int(I16/U16)`, `Int(I32/U32)` | `[I8]`, `[I16]`, `[I32]` | Scalar at `offset + 0` |
| `Int(I64/U64/Isize/Usize)` | `[I64]` | Scalar at `offset + 0` |
| `Int(I128/U128)` | `[I128]` | 16-byte scalar at `offset + 0` |
| `Float(F32)`, `Float(F64)` | `[F32]`, `[F64]` | Scalar at `offset + 0` |
| `Bool`, `Char` | `[I8]`, `[I32]` | 1 byte (`0`/`1`), 4-byte Unicode scalar |
| `Str`, `Vec(T)`, `Map(K,V)`, `Handle`, `RawVal(T)`, `ReuseToken(T)`, `RawPtr(T)`, `ClosureEnv` | `[ptr_ty]` | Single pointer at `offset + 0` |
| `Fn { .. }` | `[ptr_ty, ptr_ty]` | `offset+0`: `fn_ptr`, `offset+8`: `env_ptr` (`0` or `BfClosureEnvHeader*`) |
| `Dyn(..)` | `[ptr_ty, ptr_ty]` | `offset+0`: `env_ptr` (boxed value), `offset+8`: `vtable_ptr` |
| `Weak(target)` | `clif_types(target)` | Same layout as `target`; word 0 holds the weak/sidecar pointer, trailing words preserve slice/vtable metadata |
| `Bytes` | `[ptr_ty, ptr_ty, ptr_ty]` | `offset+0`: `buf_ptr` (`BfBufHeader*`), `offset+8`: `byte_offset`, `offset+16`: `byte_len` |
| `RcStats` | `[ptr_ty; 6]` | 6 contiguous 8-byte fields (`allocs`, `frees`, `live_bytes`, `fbip_reuses`, `sidecars_alloc`, `sidecars_freed`) |
| `RcRawSnapshot` | `[ptr_ty; 7]` | 7 contiguous 8-byte raw counter fields |
| `Nullable(inner)` (niche) | `clif_types(inner)` | Identical to `inner`; `0x0` in word 0 encodes `null` |
| `Nullable(inner)` (tagged) | `[I8, ...clif_types(inner)]` | `offset+0`: `has_val: I8` (`0`/`1`); `offset + align_up(1, align(inner).max(1))`: `inner` |
| `CheckedOverflow(inner)` | `[I8, ...clif_types(inner)]` | `offset+0`: `is_ok: I8`; `offset + align_up(1, align(inner).max(1))`: `inner` |
| `Range(Full, _)` | `[]` | 0 bytes |
| `Range(From \| To \| ToInclusive, E)` | `clif_types(E)` | Single bound at `offset + 0` |
| `Range(HalfOpen \| Inclusive, E)` | `[...E, ...E]` | `start` at `offset + 0`, `end` at `offset + mem_layout(E).0` |
| Unboxed `Variant(arms)` / nominal `Adt` | `[I8, I64 * ceil(max_payload / 8)]` | `offset+0`: `tag: I8`; `offset + align_up(1, p_align.max(8)) + i*8`: `qword[i]` |
| Unboxed `Record` / `Tuple` | Flattened fields/elements | Each field at `offset + composite_field_offsets(ftys)[i]` |
| Unboxed `Array(elem, len)` | `len` copies of `clif_types(elem)` | Element `i` at `offset + i * align_up(esz, eal.max(1))` |
| Unboxed `Nominal::Record` | Flattened fields | Field `i` at `offset + def.fields[i].offset` (respects `repr(C)`) |
| Unboxed `Nominal::Newtype(inner)` | `clif_types(inner)` | Transparently delegates to `inner` |

### Variant Payload Word Calculation (`layout.rs` — [L24-L49](../../../crates/bf-codegen/src/layout.rs#L24-L49))

```python
# crates/bf-codegen/src/layout.rs#L36-L49
def variant_arm_payload_offsets(arms: OrderedMap[str, list[IrType]], tag_idx: int) -> list[int]:
    payloads = arms.values()[tag_idx]
    offsets, _total_sz, _align = composite_field_offsets(payloads)
    return offsets

def variant_payload_qwords(arms: OrderedMap[str, list[IrType]]) -> int:
    max_payload_sz, _max_align = variant_payload_layout(arms)
    return ceil_div(max_payload_sz, 8)
```

> [!NOTE]
> Unboxed variants carry their union payload in Cranelift SSA as raw `I64` qwords (`variant_payload_qwords`). Constructing an unboxed variant (`MakeVariant`) or extracting a payload (`VariantPayload`) temporarily marshals through a zeroed aligned stack slot so arbitrary mixed scalar/float/composite arm layouts reinterpret cleanly without bitcast edge cases.

---

## Stack-Slot Allocation & Memory Marshaling

Because `libbf_rt` routines accept type-erased `*const u8` / `*mut u8` pointers alongside `*const TypeOps`, `bf-codegen` bridges between multi-value SSA registers and stack memory via three primitives in `layout.rs`:

```mermaid
flowchart LR
    SSA["Cranelift Multi-Value SSA\n(e.g. Bytes = [buf, off, len])"] -->|"store_val_to_mem"| SLOT["Explicit StackSlot\n(min 8B size, min 8B align)"]
    SLOT -->|"stack_addr -> *const u8 / *mut u8"| RT["libbf_rt C-ABI Call\n(with *const TypeOps)"]
    RT -->|"mutated / out slot"| SLOT2["StackSlot"]
    SLOT2 -->|"load_val_from_mem"| SSA2["Cranelift Multi-Value SSA"]
```

```python
# crates/bf-codegen/src/layout.rs#L136-L144 — alloc_slot_for_type
def alloc_slot_for_type(fb: FunctionBuilder, ty: IrType) -> StackSlot:
    sz, align = mem_layout(ty)
    eff_sz = max(sz, 8)                     # Always >= 8 bytes
    align_shift = ctz(max(align, 8))        # Always >= 8-byte aligned (shift >= 3)
    return fb.create_sized_stack_slot(ExplicitSlot, eff_sz, align_shift)
```

### Marshaling Algorithm (`store_val_to_mem` & `load_val_from_mem` — [layout.rs](../../../crates/bf-codegen/src/layout.rs#L147-L586))

`store_val_to_mem` and `load_val_from_mem` are exact structural duals:

```python
# crates/bf-codegen/src/layout.rs#L147-L370 — store_val_to_mem (load_val_from_mem is the dual)
def store_val_to_mem(fb, ty: IrType, vals: list[Value], base_ptr: Value, offset: int, defs):
    if ty.is_boxed():
        fb.store(vals[0], base_ptr, offset)
        return
    match ty:
        case Unit | Never:
            return
        case Int | Float | Bool | Char | Str | Vec | Map | Handle | RawVal | ReuseToken | RawPtr | ClosureEnv:
            fb.store(vals[0], base_ptr, offset)
        case Dyn | Fn:
            fb.store(vals[0], base_ptr, offset)
            fb.store(vals[1], base_ptr, offset + 8)
        case Weak(target):
            store_val_to_mem(fb, target, vals, base_ptr, offset, defs)
        case Bytes:
            fb.store(vals[0], base_ptr, offset)
            fb.store(vals[1], base_ptr, offset + 8)
            fb.store(vals[2], base_ptr, offset + 16)
        case RcStats | RcRawSnapshot:
            for i, v in enumerate(vals):
                fb.store(v, base_ptr, offset + i * 8)
        case Nullable(inner) if inner.uses_null_niche():
            store_val_to_mem(fb, inner, vals, base_ptr, offset, defs)
        case Nullable(inner) | CheckedOverflow(inner):
            val_off = align_up(1, max(mem_layout(inner).align, 1))
            fb.store(vals[0], base_ptr, offset)                         # tag / is_ok
            store_val_to_mem(fb, inner, vals[1:], base_ptr, offset + val_off, defs)
        case Variant(arms) | Nominal(Adt(arms)):
            _, p_align = variant_payload_layout(arms)
            payload_off = align_up(1, max(p_align, 8))                  # >= 8 bytes
            fb.store(vals[0], base_ptr, offset)                         # tag: I8
            for i, qword in enumerate(vals[1:]):
                fb.store(qword, base_ptr, offset + payload_off + i * 8)
        case Record(fields) | Tuple(elems):
            offsets, _, _ = composite_field_offsets(field_types)
            cursor = 0
            for ft, foff in zip(field_types, offsets):
                cnt = len(clif_types(ft, defs, ptr_ty))
                store_val_to_mem(fb, ft, vals[cursor:cursor+cnt], base_ptr, offset + foff, defs)
                cursor += cnt
        case Nominal(Record(fields)):
            cursor = 0
            for f in fields:                                            # Uses precomputed f.offset!
                cnt = len(clif_types(f.ty, defs, ptr_ty))
                store_val_to_mem(fb, f.ty, vals[cursor:cursor+cnt], base_ptr, offset + f.offset, defs)
                cursor += cnt
        case Array(elem, length):
            esz, eal = mem_layout(elem)
            stride = align_up(esz, max(eal, 1))
            cnt = len(clif_types(elem, defs, ptr_ty))
            for i in range(length):
                store_val_to_mem(fb, elem, vals[i*cnt:(i+1)*cnt], base_ptr, offset + i * stride, defs)
        case Range(HalfOpen | Inclusive, elem):
            esz, _ = mem_layout(elem)
            half = len(vals) // 2
            store_val_to_mem(fb, elem, vals[:half], base_ptr, offset, defs)
            store_val_to_mem(fb, elem, vals[half:], base_ptr, offset + esz, defs)
```

---

## Runtime C-ABI Symbol Table (`rt_abi.rs`)

### Declaration Ordering Invariant (`declare_runtime_funcs` — [rt_abi.rs](../../../crates/bf-codegen/src/rt_abi.rs#L361-L680))

`declare_runtime_funcs` enforces a strict three-phase declaration order on `cranelift_module::Module`:

1. **Phase 1 — Core Sprint 1 symbols (`u0:0..u0:20`, 21 symbols):** traps, panic, exit, primitive printers, `i128` binop, numeric try/trunc casts.
2. **Phase 2 — User functions (`u0:21..`):** invoked via the `declare_user_fns` closure parameter so user function IDs start deterministically at `u0:21`.
3. **Phase 3 — Sprint 2/3/4 hooks:** Perceus RC, `Weak`, `TypeOps`, OS, Concurrency, `Str`, `Bytes`, `Vec`, `Map`, `RawVal`, `std::testing`, boxed composites/arrays/closures, and `bf_rt_init`.
4. **On-demand — `bf_rt_float_parse` ([`declare_float_parse`](../../../crates/bf-codegen/src/rt_abi.rs#L337-L341)):** declared only when a module lowers `CtorOp::FloatParse`, avoiding symbol-number drift in CLIF snapshots for programs without `Float.parse`.

### Runtime Symbol Catalog ([`RuntimeFuncs`](../../../crates/bf-codegen/src/rt_abi.rs#L10-L170), [`declare_runtime_funcs`](../../../crates/bf-codegen/src/rt_abi.rs#L361-L680))

All symbols use `Linkage::Import` and `isa.default_call_conv()` (`p` denotes `ptr_ty`, i.e., `I64` on 64-bit targets).

| Subsystem | Runtime Symbols & Cranelift C-ABI Signatures |
|---|---|
| **Traps, Panic & Exit** (`u0:0..4`) | `bf_rt_trap_overflow()`, `bf_rt_trap_div_zero()`, `bf_rt_trap_invalid_exit(I64)`, `bf_rt_panic_bf_str(p)`, `bf_rt_io_exit(I64)` |
| **Primitive Print** (`u0:5..14`) | `bf_rt_print_bf_str(I8, p)`, `bf_rt_print_i64(I8, I64)`, `bf_rt_print_u64(I8, I64)`, `bf_rt_print_i128(I8, I64, I64)`, `bf_rt_print_u128(I8, I64, I64)`, `bf_rt_print_f32(I8, F32)`, `bf_rt_print_f64(I8, F64)`, `bf_rt_print_bool(I8, I8)`, `bf_rt_print_char(I8, I32)`, `bf_rt_print_unit(I8)` (`arg0 = is_err`) |
| **128-bit & Casts** (`u0:15..20`) | `bf_rt_int128_binop(I8, I8, I8, I64, I64, I64, I64, p, p)`, `bf_rt_try_f64_to_int(F64, I8, I8, p, p) -> I8`, `bf_rt_f64_to_int128(F64, I8, p, p)`, `bf_rt_int128_to_f64(I64, I64, I8) -> F64`, `bf_rt_int128_to_f32(I64, I64, I8) -> F32`, `bf_rt_try_int_to_int(I64, I64, I8, I8, I8, p, p) -> I8` |
| **Weak, Shared & RC** | `bf_rt_weak_new(p) -> p`, `bf_rt_weak_dup(p)`, `bf_rt_weak_drop(p)`, `bf_rt_weak_upgrade(p) -> p`, `bf_rt_weak_is_alive(p) -> I8`, `bf_rt_rawval_write_prepare(p, p) -> p`, `bf_rt_mark_shared(p, p)`, `bf_rt_rc_dup(p)`, `bf_rt_rc_raw_snapshot(p)`, `bf_rt_rc_stats_diff(p, p, p)` |
| **Generic `TypeOps`** | `bf_rt_ops_dup(p, p)`, `bf_rt_ops_drop(p, p)`, `bf_rt_ops_eq(p, p, p) -> I8`, `bf_rt_ops_hash(p, p) -> I64`, `bf_rt_ops_to_str(p, p) -> p` |
| **OS & Concurrency** | `bf_rt_os_call(p, p, p, p, p, p)`, `bf_rt_args() -> p`, `bf_rt_conc_spawn(p, p, p, p, p, p, p, p, I64)`, `bf_rt_reply_new(p, p) -> p`, `bf_rt_conc_call(I64, p, p, p, I64, p, p, p)`, `bf_rt_init()` |
| **`Str` & Parsing** | `bf_alloc_str(p, p) -> p`, `bf_rt_str_drop(p)`, `bf_rt_str_len(p) -> p`, `bf_rt_str_char_count(p) -> p`, `bf_rt_str_is_char_boundary(p, p) -> I8`, `bf_rt_char_is_whitespace(I32) -> I8`, `bf_rt_str_case(p, I8) -> p`, `bf_rt_str_get(p, p) -> I32`, `bf_rt_str_index(p, p) -> I32`, `bf_rt_str_decode(p, p) -> I32`, `bf_rt_char_utf8_len(I32) -> p`, `bf_rt_str_slice(p, p, p, I8, I8) -> p`, `bf_rt_str_concat(p, p) -> p`, `bf_rt_str_eq(p, p) -> I8`, `bf_rt_str_cmp(p, p) -> I32`, `bf_rt_str_hash(p) -> I64`, `bf_rt_str_from_utf8(p, p, p, p, p) -> I8`, `bf_rt_int_parse(p, p) -> I8`, lazy `bf_rt_float_parse(p, p) -> I8` |
| **`Bytes`** | `bf_rt_bytes_new(p)`, `bf_rt_bytes_with_capacity(p, p)`, `bf_rt_bytes_from_buf_owned(p, p)`, `bf_rt_bytes_from_raw(p, p, p)`, `bf_rt_bytes_compact(p, p)`, `bf_rt_bytes_get(p, p, p) -> I8`, `bf_rt_bytes_index(p, p) -> I8`, `bf_rt_bytes_set(p, p, I8)`, `bf_rt_bytes_push(p, I8)`, `bf_rt_bytes_append(p, p)`, `bf_rt_bytes_clear(p)`, `bf_rt_bytes_truncate(p, p)`, `bf_rt_bytes_read_{u16,u32,u64,f32,f64}_{be,le}(p, p, p) -> I8`, `bf_rt_bytes_write_{u16,u32,u64}_{be,le}(p, I16/I32/I64)`, `bf_rt_bytes_eq(p, p) -> I8`, `bf_rt_bytes_hash(p) -> I64`, `bf_rt_bytes_to_str(p) -> p` |
| **`Vec`** | `bf_rt_vec_new() -> p`, `bf_rt_vec_with_capacity(p, p) -> p`, `bf_rt_vec_len(p) -> p`, `bf_rt_vec_cap(p) -> p`, `bf_rt_vec_drop(p, p)`, `bf_rt_vec_push(p, p, p) -> p`, `bf_rt_vec_pop(p, p, p) -> I8`, `bf_rt_vec_swap_remove(p, p, p, p) -> I8`, `bf_rt_vec_clear(p, p) -> p`, `bf_rt_vec_shrink_to_fit(p, p) -> p`, `bf_rt_vec_get(p, p, p, p) -> I8`, `bf_rt_vec_index(p, p, p, p)`, `bf_rt_vec_set(p, p, p, p) -> p`, `bf_rt_vec_take(p, p, p, p) -> p`, `bf_rt_vec_restore(p, p, p, p) -> p`, `bf_rt_vec_eq(p, p, p) -> I8`, `bf_rt_vec_hash(p, p) -> I64`, `bf_rt_vec_to_str(p, p) -> p` |
| **`Map`** | `bf_rt_map_new() -> p`, `bf_rt_map_len(p) -> p`, `bf_rt_map_drop(p, p, p)`, `bf_rt_map_insert(p, p, p, p, p) -> p`, `bf_rt_map_remove(p, p, p, p, p) -> I8`, `bf_rt_map_get(p, p, p, p, p) -> I8`, `bf_rt_map_get_bytes_word(p, p, p) -> I8`, `bf_rt_map_contains_key(p, p, p, p) -> I8`, `bf_rt_map_index(p, p, p, p, p)`, `bf_rt_map_clear(p, p, p) -> p`, `bf_rt_map_eq(p, p, p, p) -> I8`, `bf_rt_map_hash(p, p, p) -> I64`, `bf_rt_map_to_str(p, p, p) -> p` |
| **`RawVal` & FBIP** | `bf_rt_rawval_alloc(p, p) -> p`, `bf_rt_rawval_alloc_reuse(p, p, p) -> p`, `bf_rt_rawval_drop_reuse(p, p) -> p`, `bf_rt_rawval_drop(p, p)`, `bf_rt_rawval_read(p, p, p)`, `bf_rt_rawval_into_inner(p, p, p)`, `bf_rt_rawval_clone(p, p) -> p`, `bf_rt_rawval_eq(p, p, p) -> I8`, `bf_rt_rawval_hash(p, p) -> I64`, `bf_rt_rawval_to_str(p, p) -> p` |
| **Testing** | `bf_rt_testing_assert_eq_fail_msg(p, p, p) -> p`, `bf_rt_testing_assert_ne_fail_msg(p, p, p) -> p`, `bf_rt_testing_check_no_leaks(p, p) -> I8`, `bf_rt_testing_expect_exit(I32, I32, p) -> I8` |
| **Boxed Composites, Arrays & Closures** | `bf_rt_c_field(p, p, p, p, p, p)`, `bf_rt_alloc_box(p, p) -> p`, `bf_rt_box_alloc_reuse(p, p, p) -> p`, `bf_rt_box_drop(p, p)`, `bf_rt_boxed_record_drop_reuse(p, p) -> p`, `bf_rt_boxed_variant_drop_reuse(p, p) -> p`, `bf_rt_array_oob_trap(p, p)`, `bf_rt_boxed_array_cow_write(p, p, p, p) -> p`, `bf_rt_boxed_array_repeat(p, p) -> p`, `bf_rt_boxed_array_slice(p, p, p, p) -> p`, `bf_rt_closure_drop(p)`, `bf_rt_fn_to_str(p) -> p` |

---

## JIT Symbol Registration & Platform ABI Details

### JIT Registration (`register_runtime_symbols` — [rt_abi.rs](../../../crates/bf-codegen/src/rt_abi.rs#L172-L334))

`register_runtime_symbols` registers every `bf_rt::*` symbol (including `bf_rt_float_parse`, even though it is declared lazily) directly into `cranelift_jit::JITBuilder` via `builder.symbol(name, bf_rt::$name as *const u8)`.

### Platform-Specific ABI Workarounds Across `bf-codegen`

> [!WARNING]
> 1. **Static Linux musl bulk-memory libcalls ([`register_runtime_symbols`](../../../crates/bf-codegen/src/rt_abi.rs#L173-L189)):** Under `#[cfg(target_env = "musl")]`, a statically linked binary has no dynamic symbol table (`dlsym`) for Cranelift JIT to resolve `memcpy`, `memmove`, `memset`, and `memcmp`. `register_runtime_symbols` explicitly imports those four C symbols via `unsafe extern "C"` and binds them into `JITBuilder`.
> 2. **Windows stack guard-page probing (`lib.rs#L943-L951`):** Enables inline `probestack` on `x86_64` and `aarch64` so large frames touch each page sequentially without requiring an external `__chkstk` / `__cranelift_probestack` symbol.
> 3. **Windows PIC & ARM64 COFF relocations (`lib.rs#L967-L976`, `L1185-L1198`):** Disables `is_pic` on Windows targets and rewrites every symbol/ext-func reference to `colocated = false` on Windows ARM64 AOT objects.
> 4. **Windows CRT symbols (e.g., `_fltused`):** `bf-codegen` itself does *not* emit `_fltused` or CRT startup symbols; those are provided by the host toolchain / `bf-standalone` / `bf-staticlib` runtime link step.

---

## Key Flow Call-Stack: Generic Runtime Hook Marshaling

```text
bf_codegen::lower_ir_function (e.g., IrInst::ReadMethod(VecGet)) [lib.rs#L3966]
 ├─ layout::mem_layout(elem_ty) -> (esz, eal)                     [layout.rs#L7]
 ├─ bf_codegen::alloc_zeroed_slot(fb, esz, eal, ptr_ty)           [lib.rs#L1862]
 ├─ Descriptors::value(fb, elem_ty, type_defs) -> e_ops           [lib.rs#L998]
 ├─ call bf_rt_vec_get(vec_ptr, idx, out_ptr, e_ops) -> hit: I8   [rt_abi.rs#L569]
 └─ bf_codegen::pack_nullable_get_result(...)                     [lib.rs#L1896]
     └─ layout::load_val_from_mem(fb, elem_ty, out_ptr, 0, ...)   [layout.rs#L373]
         └─ layout::clif_types(elem_ty, type_defs, ptr_ty)        [layout.rs#L52]
```
