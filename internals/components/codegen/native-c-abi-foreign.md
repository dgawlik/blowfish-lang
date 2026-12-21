# Native C-ABI & Foreign Function Lowering (`bf-codegen` — `foreign.rs`)

## Executive Brief

`crates/bf-codegen/src/foreign.rs` lowers all foreign function boundaries (`extern "C"`, `pub extern "C" fn`, and `extern "rust"`) in two distinct modes:

1. **Direct Native Cranelift C ABI (`c_import` & `c_export`):** Compiles `extern "C"` imports and `pub extern "C" fn` exports directly to the target platform's native C calling convention (**System V AMD64**, **Windows x64 Fastcall**, or **AAPCS64 / AppleAarch64**) inside Cranelift — requiring **zero generated Rust or Cargo wrapper shims**.
2. **Slot-Array Adapter ABI (`import` & `export` fallback):** Used when an import has a Rust bridge source (`ext.source.is_some()`), or for exports inside a module that also contains Rust imports ([`has_rust_imports`](../../../crates/bf-codegen/src/foreign.rs#L33-L37)). Emits private `__bf_import_{idx}` / `__bf_export_{idx}` thunks that communicate with the Rust bridge compiled by `bf-cli::bridge`.

### Critical Invariants

> [!IMPORTANT]
> - **CoW safety on `extern "C"` `mut` parameters:** Blowfish values may be reference-counted and aliased. `c_import` **always** copies a `mut` parameter into a fresh aligned C stack buffer before passing its pointer to C, then marshals the updated C buffer back into a fresh Blowfish return value — C can never mutate aliased Blowfish memory in place ([`c_import`](../../../crates/bf-codegen/src/foreign.rs#L668-L674)).
> - **Zero-copy `ref` on flat C types:** Read-only `ref` parameters whose memory layout matches C byte-for-byte (`is_c_flat`) pass the payload pointer directly (`box_ptr + payload_off` for boxed `> 32B` values, or `bf_slot` for unboxed) with zero copy ([`c_import`](../../../crates/bf-codegen/src/foreign.rs#L675-L685)).
> - **Boundary validation (non-null `RawPtr` & canonical `Bool`):** Every value crossing from C into Blowfish runs [`emit_validate_c_mem`](../../../crates/bf-codegen/src/foreign.rs#L422-L460): `Bool` bytes are normalized to `0`/`1`, and any `NULL` pointer for a non-nullable `RawPtr` triggers an immediate trap (`bf_rt_trap_overflow` + user trap 1). `Nullable` pointers skip this check.
> - **Staticlib auto-initialization:** Every direct C export (`c_export`) unconditionally invokes `bf_rt_init()` at entry ([`c_export`](../../../crates/bf-codegen/src/foreign.rs#L844-L845)) so C hosts linking a `--staticlib` archive never have to manually initialize `libbf_rt`.

---

## Native C Layout & Cross-Platform ABI Classification

### C Layout vs. Blowfish Flatness ([`c_layout`](../../../crates/bf-codegen/src/foreign.rs#L43-L79), [`is_c_flat`](../../../crates/bf-codegen/src/foreign.rs#L101-L107))

Blowfish's C ABI subset supports `Unit`, integers (`i8..i128`, `u8..u128`, `isize`/`usize`), `f32`/`f64`, `Bool` (1 byte), `RawPtr`/`Nullable` (8 bytes), fixed `Array(T, N)`, and `Nominal::Record` (`repr(C)` structs).

- **`is_c_flat(t, defs)`:** True when Blowfish's payload bytes match C layout identically:
  - `Nominal(n)` -> `defs[n.id].repr_c`
  - `Array(elem, _)` -> `!elem.is_boxed() && is_c_flat(elem, defs)` (an array whose elements are `> 32B` boxed Blowfish structs stores element *pointers* in Blowfish, whereas C stores contiguous inline structs, so it is **not** flat!)
  - All other C-ABI primitives -> `true`.

### Target Classification Engine (`classify_c_type` — [foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L204-L296))

```mermaid
flowchart TD
    T["C ABI Type T"] --> K{"Kind of T?"}
    K -->|"Unit"| V["CPass::Void"]
    K -->|"Int / Float / Bool / RawPtr / Nullable"| SC["CPass::Scalar(clif_ty)"]
    K -->|"Nominal Record or Array"| FAM{"abi_family(isa)"}

    FAM -->|"WinX64 (WindowsFastcall)"| W{"c_size in {1, 2, 4, 8}?"}
    W -->|"yes"| WREG["CPass::Regs([(0, sz, I8/I16/I32/I64)])"]
    W -->|"no (3,5,6,7,>8)"| WIND["CPass::Indirect (ptr / StructReturn)"]

    FAM -->|"Aarch64 (AAPCS64 / Apple)"| HFA{"hfa_info (1..=4 identical f32/f64, no pad)?"}
    HFA -->|"yes"| HREG["CPass::Regs(count x F32/F64)"]
    HFA -->|"no"| A16{"c_size <= 16?"}
    A16 -->|"yes"| AREG["CPass::Regs(1 or 2 x I64)"]
    A16 -->|"no"| AIND["CPass::Indirect (ptr / StructReturn)"]

    FAM -->|"SysVX64 (SystemV AMD64)"| S16{"c_size > 16?"}
    S16 -->|"yes & return"| SIND["CPass::Indirect (StructReturn)"]
    S16 -->|"yes & param"| SARG["CPass::StructArg(align_up(sz, 8))"]
    S16 -->|"no (<= 16)"| EB["Eightbyte scan (up to 2 x 8B): INT dominates SSE"]
    EB --> SREG["CPass::Regs([I64 | F32 | F64] per eightbyte)"]
```

```python
# crates/bf-codegen/src/foreign.rs#L125-L296 — AbiFamily, CPass, hfa_info, classify_c_type
class AbiFamily(Enum):
    WinX64  = "WindowsFastcall"
    SysVX64 = "SystemV"
    Aarch64 = "aarch64"

class CPass(Enum):
    Void                                          # No register/stack arg
    Scalar(ty: ClifType)                          # Single register
    Regs(chunks: list[tuple[int, int, ClifType]]) # (byte_off, byte_len, reg_ty) slices
    Indirect(size: int, align: int)               # Hidden ptr param or StructReturn
    StructArg(size: int, align: int)              # SysV >16B stack by-value (ArgumentPurpose::StructArgument)

def hfa_info(t: IrType, defs) -> Optional[tuple[ClifType, int]]:
    leaves = collect_c_leaves(t, base=0, defs=defs)
    if not (1 <= len(leaves) <= 4):
        return None
    first_ty = leaves[0].clif_ty
    if first_ty not in (F32, F64):
        return None
    elem_sz = 4 if first_ty == F32 else 8
    if c_layout(t, defs).size != len(leaves) * elem_sz:
        return None  # Reject structs with padding
    if all(l.is_float and l.clif_ty == first_ty and l.size == elem_sz and l.off == i * elem_sz
           for i, l in enumerate(leaves)):
        return (first_ty, len(leaves))
    return None

def classify_c_type(t: IrType, is_return: bool, family: AbiFamily, defs, ptr) -> CPass:
    if is_unit(t):   return CPass.Void
    if is_scalar(t): return CPass.Scalar(scalar_clif_ty(t))
    size, align = c_layout(t, defs)
    match family:
        case AbiFamily.WinX64:
            if size in (1, 2, 4, 8):
                return CPass.Regs([(0, size, int_ty_for_bytes(size))])
            return CPass.Indirect(size, align)
        case AbiFamily.Aarch64:
            if (hfa := hfa_info(t, defs)) is not None:
                fty, count = hfa
                es = 4 if fty == F32 else 8
                return CPass.Regs([(k * es, es, fty) for k in range(count)])
            if size <= 16:
                chunks = [(0, min(size, 8), I64)]
                if size > 8:
                    chunks.append((8, size - 8, I64))
                return CPass.Regs(chunks)
            return CPass.Indirect(size, align)
        case AbiFamily.SysVX64:
            if size > 16:
                if is_return:
                    return CPass.Indirect(size, align)
                return CPass.StructArg(align_up(size, 8), max(align, 8))
            # Classify up to two 8-byte eightbytes; any non-float leaf forces INTEGER (I64)
            is_int, is_sse = [False, False], [False, False]
            for off, sz, is_f, _ in collect_c_leaves(t, 0, defs):
                for eb in range(off // 8, min((off + max(sz - 1, 0)) // 8, 1) + 1):
                    (is_sse if is_f else is_int)[eb] = True
            chunks = []
            for eb in range(max(ceil_div(size, 8), 1)):
                off = eb * 8
                length = min(size - off, 8)
                rty = (F32 if length <= 4 else F64) if (not is_int[eb] and is_sse[eb]) else I64
                chunks.append((off, length, rty))
            return CPass.Regs(chunks)
```

### Signature Construction (`build_c_signature` — [foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L305-L353))

1. **Return classification:**
   - `CPass::Void` -> no return `AbiParam`.
   - `CPass::Scalar(ty)` -> 1 return `AbiParam(ty)`.
   - `CPass::Regs(chunks)` -> 1 return `AbiParam` per chunk register.
   - `CPass::Indirect` -> prepends `AbiParam::special(ptr, ArgumentPurpose::StructReturn)` as **parameter 0** (and 0 returns).
2. **Parameter classification:**
   - If `p.is_mut || ext.refs.contains(&i)` -> `is_ptr_mode = true`, appends `AbiParam::new(ptr)`.
   - Otherwise classifies via `classify_c_type(..., is_return=false)`: `StructArg { size, .. }` emits `AbiParam::special(ptr, ArgumentPurpose::StructArgument(size))`; `Indirect` emits `AbiParam::new(ptr)`; `Regs` expands each chunk into a separate `AbiParam`.

---

## Memory Marshaling, Box Header Stripping & Validation

### Copying & Partial-Width Chunk Helpers

- **`emit_copy_bytes` ([foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L359-L396)):** For `len <= 128`, emits an unrolled sequence of 8/4/2/1-byte loads and stores; for `len > 128`, emits `fb.call_memcpy(config, dst, src, len)`.
- **`load_c_chunks` / `store_c_chunks` ([foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L540-L580)):** When a register chunk covers fewer bytes than its register width (e.g., a 3-byte or 12-byte struct where `len = 3` or `4` in an `I64` chunk), reading/writing a full 8-byte `I64` directly at `c_buf + off` could overrun the buffer. Both helpers stage partial chunks through a zeroed 8-byte stack slot using `emit_copy_bytes` of exact length `len`.

### Boxed `> 32B` Header Stripping (`emit_bf_to_c` & `emit_c_to_bf` — [foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L463-L538))

```python
# crates/bf-codegen/src/foreign.rs#L463-L538
def emit_bf_to_c(fb, t: IrType, bf_slot, c_dst, defs):
    c_size, _ = c_layout(t, defs)
    if c_size == 0: return
    # Strip Perceus 8-byte header (+ alignment pad) when Blowfish boxes values > 32B
    if t.is_boxed():
        box_ptr = fb.load(ptr, bf_slot, 0)
        payload_off, _ = t.boxed_alloc_metrics(defs)
        src_base = box_ptr + payload_off
    else:
        src_base = bf_slot

    if is_c_flat(t, defs):
        emit_copy_bytes(fb, c_dst, src_base, c_size)
    elif isinstance(t, Array):
        # Unpack array of boxed elements into contiguous C array
        bf_es, _ = mem_layout(t.elem)
        c_stride = align_up(*c_layout(t.elem, defs))
        for j in range(t.len):
            emit_bf_to_c(fb, t.elem, src_base + j * bf_es, c_dst + j * c_stride, defs)

def emit_c_to_bf(fb, t: IrType, c_src, bf_slot, defs, alloc_box, trap_ref):
    c_size, _ = c_layout(t, defs)
    if c_size == 0: return
    # Allocate fresh Perceus box (rc=1) when Blowfish representation is boxed
    if t.is_boxed():
        payload_off, alloc_sz = t.boxed_alloc_metrics(defs)
        box_ptr = fb.call(alloc_box, [alloc_sz, 8])[0]
        fb.store(box_ptr, bf_slot, 0)
        dst_base = box_ptr + payload_off
    else:
        dst_base = bf_slot

    if is_c_flat(t, defs):
        emit_copy_bytes(fb, dst_base, c_src, c_size)
        emit_validate_c_mem(fb, t, dst_base, defs, trap_ref)
    elif isinstance(t, Array):
        bf_es, _ = mem_layout(t.elem)
        c_stride = align_up(*c_layout(t.elem, defs))
        for j in range(t.len):
            emit_c_to_bf(fb, t.elem, c_src + j * c_stride, dst_base + j * bf_es, defs, alloc_box, trap_ref)
```

### C-to-Blowfish Validation (`needs_c_validation`, `emit_validate_c_mem`, `emit_trap_if_null_ptr` — [foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L109-L122), [L398-L460](../../../crates/bf-codegen/src/foreign.rs#L398-L460))

| Type | Validation Action |
|---|---|
| `Bool` | Loads `I8`, computes `b != 0` (`IntCC::NotEqual`), stores normalized `0`/`1` back in-place. |
| `RawPtr(_)` | Loads `ptr`, branches on `p == 0` -> calls `rt.trap_overflow()` + `trap(TrapCode::unwrap_user(1))`. |
| `Nullable(_)` | Skipped (`needs_c_validation` returns `false`; `0x0` is valid `null`). |
| `Array(elem, n)` / `Nominal::Record` | Recursively walks elements/fields only when `needs_c_validation` is true. |

---

## Direct `extern "C"` Import & Export Lifecycles

```mermaid
sequenceDiagram
    participant BF as "Blowfish Caller (Fast)"
    participant IMP as "c_import Thunk"
    participant C as "External C Symbol (Native C ABI)"

    BF->>IMP: "SSA params (flattened / boxed ptrs)"
    Note over IMP: "1. Spill params to bf_param_slots"
    Note over IMP: "2. Alloc sret_buf (if Indirect ret)"
    Note over IMP: "3. mut -> copy to fresh C buf (CoW-safe)<br/>ref + flat -> zero-copy payload ptr<br/>by-val -> Scalar / Regs / Indirect / StructArg"
    IMP->>C: "call ext.symbol(call_args...)"
    C-->>IMP: "C return regs / writes sret_buf & mut bufs"
    Note over IMP: "4. emit_c_to_bf on return (box >32B, validate Bool/RawPtr)"
    Note over IMP: "5. emit_c_to_bf on every mut_param_indices buffer"
    Note over IMP: "6. ops_drop all ParamMode::Owned input slots"
    IMP-->>BF: "Multi-value return [ret..., mut_outs...]"
```

### Direct `extern "C"` Export (`c_export` — [foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L814-L1035))

```mermaid
sequenceDiagram
    participant HOST as "C Host (Native C ABI)"
    participant EXP as "c_export Wrapper (Linkage::Export)"
    participant RT as "libbf_rt"
    participant BODY as "Blowfish Body (CallConv::Fast)"

    HOST->>EXP: "Native C args ([sret_ptr], c_params...)"
    EXP->>RT: "call bf_rt_init() [staticlib auto-init]"
    Note over EXP: "Unmarshal every C param via emit_c_to_bf<br/>(record mut_ptrs, validate Bool/RawPtr, box >32B)"
    EXP->>BODY: "call bf_fn(body_args...)"
    BODY-->>EXP: "Multi-value return [ret..., mut_outs...]"
    Note over EXP: "Release ParamMode::Borrowed input boxes<br/>(Owned params were consumed by body)"
    Note over EXP: "For each mut write-back:<br/>emit_bf_to_c -> caller mut_ptr, then release temp box"
    Note over EXP: "Marshal return -> C regs or sret_ptr, then release temp box"
    EXP-->>HOST: "C return registers (or void if sret)"
```

> [!NOTE]
> Ownership symmetry between `c_import` and `c_export`:
> - In **`c_import`** ([foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L803-L807)), the C callee cannot drop Blowfish boxes, so the wrapper drops `ParamMode::Owned` input slots after the C call finishes reading them.
> - In **`c_export`** ([foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L949-L953)), the Blowfish body consumes `Owned` parameters itself, so the wrapper drops `ParamMode::Borrowed` input slots (plus temporary Blowfish boxes produced for `mut` write-backs and the primary return after copying their payloads back to C).

---

## Slot-Array Adapter ABI (`extern "rust"` Bridges)

When a foreign import has an inline/external Rust bridge (`ext.source.is_some()`), or when exporting from a module where `has_rust_imports(ir)` is true, `foreign::import` ([foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L1041-L1120)) and `foreign::export` ([foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L1122-L1205)) use a uniform pointer-array protocol shared with `bf-cli::bridge`:

### Slot Layout (`slot_types` — [foreign.rs](../../../crates/bf-codegen/src/foreign.rs#L11-L18))

```text
slots[0 .. params.len()]                     -> input parameter slots
slots[params.len()]                          -> primary return slot
slots[params.len()+1 .. params.len()+1+M]    -> mut parameter write-back slots
```

### Two-Phase Bridge Protocol

```python
# crates/bf-codegen/src/foreign.rs#L1041-L1205 — import & export (Rust bridge mode)
def __bf_import_wrapper(params...):
    # Allocates `slots: [*mut u8; N]` and one zeroed aligned buffer per slot type
    slots = alloc_slot_ptr_array(len(types))
    for i, t in enumerate(types):
        buf = alloc_zeroed_slot(mem_layout(t))
        if i < len(func.params):
            store_val_to_mem(t, params[i], buf)
        slots[i] = buf
    call("__bf_import_{idx}", slots)
    for i, p in enumerate(func.params):
        if p.mode == ParamMode.Owned:
            ops_drop(slots[i], ops(p.ty))
    return [load_val_from_mem(types[i], slots[i]) for i in range(len(func.params), len(types))]

def __bf_export_wrapper(slots: *mut *mut u8, cleanup: *const u8):
    if cleanup != 0:
        # Phase 2 (post-copy cleanup): release owned Blowfish return & mut-out boxes
        for i in range(len(func.params), len(types)):
            ops_drop(slots[i], ops(types[i]))
        return
    # Phase 1 (execution): invoke Blowfish Fast body and store outputs into slots
    args = [load_val_from_mem(p.ty, slots[i]) for i, p in enumerate(func.params)]
    results = call(body, args)
    for i in range(len(func.params), len(types)):
        store_val_to_mem(types[i], next_slice(results), slots[i])
    for i, p in enumerate(func.params):
        if p.mode == ParamMode.Borrowed:
            ops_drop(slots[i], ops(p.ty))
```

---

## Key Flow Call-Stacks

### Flow A: Blowfish Calling `extern "C"` with `mut` Boxed Struct (`> 32B`)

```text
bf_fn_caller (CallConv::Fast)
 └─ bf_fn_{idx}_{import_name} (generated by foreign::c_import)  [foreign.rs#L586]
     ├─ build_c_signature -> mut param = (is_ptr_mode=true, ptr) [foreign.rs#L305]
     ├─ store_val_to_mem -> bf_param_slots[i] (stores box_ptr)  [foreign.rs#L636]
     ├─ alloc_zeroed_slot -> fresh c_buf (CoW-safe stack copy)  [foreign.rs#L670]
     ├─ emit_bf_to_c: loads box_ptr, skips +payload_off, copies [foreign.rs#L463]
     ├─ call extern "C" ext.symbol(c_buf, ...)                  [foreign.rs#L714]
     ├─ emit_c_to_bf (for mut write-back):                      [foreign.rs#L497]
     │   ├─ call bf_rt_alloc_box(alloc_sz, 8) -> new box_ptr
     │   ├─ emit_copy_bytes(new_box + payload_off, c_buf, c_sz)
     │   └─ emit_validate_c_mem (normalizes Bool, traps NULL RawPtr)
     ├─ if ParamMode::Owned: call bf_rt_ops_drop(old_slot, ops) [foreign.rs#L804]
     └─ return [primary_ret..., new_box_ptr]                    [foreign.rs#L809]
```

### Flow B: C Host Calling `pub extern "C" fn` in a `--staticlib` Archive

```text
C host code (SystemV / WinX64 / AAPCS64)
 └─ exported symbol `ext.symbol` (generated by foreign::c_export) [foreign.rs#L814]
     ├─ call bf_rt_init()                                       [foreign.rs#L845]
     ├─ emit_c_to_bf for each C param (regs / ptr / StructArg)  [foreign.rs#L878]
     │   └─ emit_validate_c_mem -> trap on NULL RawPtr          [foreign.rs#L422]
     ├─ call bf_fn_{idx}_{name} (CallConv::Fast)                [foreign.rs#L946]
     ├─ release ParamMode::Borrowed input slots                 [foreign.rs#L951]
     ├─ for each mut out: emit_bf_to_c -> caller mut_ptr + drop [foreign.rs#L989]
     ├─ marshal return -> C regs or sret_ptr + drop return box  [foreign.rs#L996]
     └─ return C registers                                      [foreign.rs#L1027]
```
