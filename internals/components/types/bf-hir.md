# Stage 3 Typed HIR & Hybrid Memory Layout (`bf-hir`)

## Executive Brief

`crates/bf-hir` defines the **monomorphized, concrete Intermediate Representation (Stage 3 HIR)** emitted by `bf-types::mono` and consumed by Stage 4 (`bf-ir` Perceus lowering/RC/FBIP) and Stage 5 (`bf-codegen` Cranelift JIT/AOT).

- **Responsibility:**
  - `src/lib.rs`: Define all concrete types (`HirType`), nominal definitions (`HirTypeDef`), `.rodata` constant values (`HirConstVal`), functions (`HirFunction`), statements (`HirStmt`), patterns (`HirPattern`), expressions (`HirExprKind`), deterministic pretty-printing (`bf dump hir`), and whole-program `HirNominalRef` patching (`finalize_program_layouts`).
  - `src/layout.rs`: Compute canonical hybrid memory layouts (`<= 32`B stack-inline vs `> 32`B / recursive Perceus-boxed), detect inline nominal cycles, calculate `0x0` null-pointer niches, handle `#[repr(C)]` flat inline layouts, and converge all nominal definitions to a fixed point (`finalize_nominal_layouts`).
- **Critical Invariants:**
  1. **Zero polymorphism in HIR:** Every type variable, row variable, const generic, interface dispatch, and `std::meta` reflection node is gone before HIR is finalized.
  2. **$O(1)$ cycle-safe type queries via `HirNominalRef`:** Every `HirType::Nominal(HirNominalRef)` caches `{ id, size, align, is_boxed, has_rc, uses_null_niche }` inline so `mem_layout`, `uses_null_niche`, `is_boxed_type`, and `type_has_rc` never look up `HirProgram.type_defs` and can never recurse infinitely on cyclic ADTs.
  3. **32-byte hybrid threshold (`UNBOXED_MAX_BYTES = 32`):** Flat records, tuples, fixed arrays, and non-recursive variants with total byte size `<= 32`B live unboxed on the stack/in registers; anything `> 32`B or recursive is Perceus-boxed as an 8-byte pointer to `[ header: i64 (8B) | pad | payload... ]`.
  4. **Variant 8-byte payload alignment:** Unboxed variants force `unboxed_align = max_payload_align.max(8)` so payloads always start at byte offset `8`, matching Cranelift's `[I8, I64 * qwords]` lowering 1:1.
  5. **Idempotent flat nullables:** `HirType::nullable(T?) == T?` (`T??` collapses to `T?`).

---

## 1. Core HIR Data Model (`crates/bf-hir/src/lib.rs`)

### Program, Functions & Nominal Type Definitions

`HirProgram`, `HirFunction`, `HirTypeDef`, `HirNominalRef` — [lib.rs](../../../crates/bf-hir/src/lib.rs#L140-L210), [lib.rs](../../../crates/bf-hir/src/lib.rs#L510-L570)

```python
@dataclass(frozen=True)
class HirNominalRef:
    id: HirNominalId
    size: int              # 8 if boxed, else unboxed payload/aligned byte size
    align: int             # 8 if boxed, else unboxed alignment
    is_boxed: bool         # True if recursive or > 32 bytes
    has_rc: bool           # True if boxed or transitively owns RC handles
    uses_null_niche: bool  # True if T? uses 0x0 pointer niche (zero overhead)

@dataclass
class HirTypeDef:
    repr_c: bool
    id: HirNominalId
    module: str
    name: str
    is_opaque: bool
    is_recursive: bool
    is_boxed: bool
    has_rc: bool
    uses_null_niche: bool
    size: int              # Handle size (8 if boxed, inline bytes otherwise)
    align: int
    alloc_size: int        # Total mimalloc allocation size (0 if unboxed)
    payload_offset: int    # Offset of payload inside heap box (or tag->payload for unboxed ADT)
    kind: Record(list[HirRecordField]) | Adt(dict[str, list[HirType]]) | Newtype(HirType)

@dataclass
class HirFunction:
    foreign: ForeignSig | None   # Some for extern "C" / extern "rust" declarations & exports
    id: FnId
    module: str
    name: str
    display_name: str            # Used by to_str ("<fn foo>" vs "<closure>")
    is_pub: bool
    is_test: bool                # Root-module test_*() eligible for `bf test`
    is_closure: bool             # Pinned indirect-call ABI (closures & fn-value adapters)
    capture_tys: list[HirType]   # Ordered environment box field types
    is_effectful: bool
    effects: set[EffectTag]      # Post-monomorphization closed EffectSet
    params: list[HirParam]       # (id, name, is_mut, ty)
    ret_ty: HirType
    body: HirBlock
    span: Span

@dataclass
class HirProgram:
    type_defs: list[HirTypeDef]
    rodata_consts: list[HirConstEntry]     # Immortal .rodata constants (header == 0)
    functions: list[HirFunction]
    main_fn: FnId | None
    expect_exit_thunks: list[HirFunction]  # Isolated thunks for testing.expect_exit
```

### Notable Semantic HIR Constructs

Several HIR nodes preserve high-level structure deliberately for Stage 4 (`bf-ir`) optimization and safety passes:

| Node / Enum | Source | Purpose for Downstream Stages |
|---|---|---|
| `HirExprKind::RecordUpdate` | [lib.rs](../../../crates/bf-hir/src/lib.rs#L949-L953) | Kept distinct from `MakeRecord` so `bf-ir` orders field reads and `Drop(base)` right before `AllocBoxedRecord`, enabling FBIP in-place reuse. |
| `HirExprKind::MakeClosure.vtable` | [lib.rs](../../../crates/bf-hir/src/lib.rs#L971-L977) | `Option<(const_id, Vec<FnId>)>`: `dyn` objects reuse the closure `{ vtable_ptr, env_ptr }` ABI; slot `0` points to the `.rodata` `Meta` constant, slots `1..=K` hold method adapter `FnId`s. |
| `HirExprKind::CallIndirect.slot` | [lib.rs](../../../crates/bf-hir/src/lib.rs#L989-L995) | `None` = closure call; `Some(0)` = dynamic `meta.info(dyn_val)` lookup; `Some(k)` (`k >= 1`) = `dyn` vtable method dispatch. |
| `MutMethodOp::VecTake` / `VecRestore` | [lib.rs](../../../crates/bf-hir/src/lib.rs#L878-L881) | Internal paired moves for `index_modify` on `Vec[T]`, guaranteeing no user expression observes an uninitialized slot. |
| `ReadMethodOp::StrDecode` | [lib.rs](../../../crates/bf-hir/src/lib.rs#L835-L836) | Internal byte-cursor UTF-8 decoder for string iterators (never $O(N)$ scalar indexing). |
| `HirPatternKind::Binding.narrow_to` | [lib.rs](../../../crates/bf-hir/src/lib.rs#L636-L642) | Carries the narrowed remaining variant type after prior arms peel off tags. |
| `HirPatternKind::Record.fields` | [lib.rs](../../../crates/bf-hir/src/lib.rs#L661-L664) | Each entry is `(Option<usize>, name, pat)`: `None` field index denotes an omitted optional field in a concrete record (matches `null`). |

---

## 2. Canonical Memory Layout & Null-Niche Rules (`layout.rs`)

### Concrete Type Sizes & `0x0` Null Niche

`mem_layout` ([layout.rs](../../../crates/bf-hir/src/layout.rs#L104-L183)), `HirType::uses_null_niche` ([lib.rs](../../../crates/bf-hir/src/lib.rs#L268-L288)), `type_has_rc` ([layout.rs](../../../crates/bf-hir/src/layout.rs#L329-L352))

| `HirType` | `(size, align)` | `uses_null_niche` | `type_has_rc` | Notes |
|---|---|---|---|---|
| `Int(k)` | `(bit_width/8, bit_width/8)` | `false` | `false` | `isize`/`usize` are 8B on 64-bit |
| `Float(F32 \| F64)` | `(4, 4)` / `(8, 8)` | `false` | `false` | — |
| `Bool` / `Char` | `(1, 1)` / `(4, 4)` | `false` | `false` | — |
| `Unit` / `Never` | `(0, 1)` | `false` | `false` | Zero-sized |
| `RawPtr(_)` | `(8, 8)` | **`true`** | `false` | Non-null raw pointer; `0x0` = `null` |
| `Str`, `Vec`, `Map`, `Handle`, `RawVal` | `(8, 8)` | **`true`** | **`true`** | Single Perceus/runtime pointer |
| `Weak(T)` | `mem_layout(T)` | **`true`** | **`true`** | Weak sidecar handle |
| `Dyn(_)` / `Fn { .. }` | `(16, 8)` | **`true`** | **`true`** | Fat pair `{ ptr, env }`; `fn_ptr/vtable == 0x0` niche |
| `Bytes` | `(24, 8)` | **`true`** | **`true`** | Zero-copy slice header `(buf_ptr, offset, len)` |
| `RcStats` | `(48, 8)` | `false` | `false` | 6 `u64` counters |
| `Nullable(T)` | `mem_layout(T)` if niche, else `align_up(align_up(1, al) + sz, al)` | — (flat) | `type_has_rc(T)` | Tagged `[flag: u8 | pad | T]` when no niche |
| `Range(kind, T)` | `0B` (`Full`), `sz` (1-bound), `2*sz` (2-bound) | `false` | `type_has_rc(T)` | Inline bounds |
| `CheckedOverflow(T)` | `align_up(align_up(1, al) + sz, al)` | `false` | `type_has_rc(T)` | `[tag: u8 | pad | T]` |
| `Record` / `Tuple` | `(payload_sz, align)` if `<= 32B`, else `(8, 8)` | `is_boxed` | `is_boxed \|\| any(field)` | Boxed: `[header: i64 | pad | fields...]` |
| `Array(T, N)` | `(stride*N, al)` if `<= 32B`, else `(8, 8)` | `is_boxed` | `is_boxed \|\| (N>0 && rc(T))` | `stride = align_up(elem_sz, elem_al)` |
| `Variant` | `(unboxed_sz, al.max(8))` if `<= 32B`, else `(8, 8)` | `is_boxed` | `is_boxed \|\| any(arm)` | Tag at offset `0` (unboxed) or `8` (boxed) |
| `Nominal(n)` | `(n.size, n.align)` | `n.uses_null_niche` | `n.has_rc` | O(1) from `HirNominalRef` |

### Boxed vs. Unboxed Memory Layouts

```text
Unboxed Record / Tuple (payload_size <= 32B):
+---------+-----+---------+-----+
| field_0 | pad | field_1 | ... |   size = align_up(end, max_align)
+---------+-----+---------+-----+

Boxed Record / Tuple / Array (> 32B or recursive):
+--------------+-----+-----------------------------+
| header: i64  | pad | payload (at payload_offset) |  alloc_size = align_up(payload_offset + payload_size, 8)
+--------------+-----+-----------------------------+
0              8     align_up(8, max_align)

Unboxed Variant (unboxed_size <= 32B):
+---------+-----------+------------------------+
| tag: u8 | pad (7B)  | active arm payload     |  unboxed_align = max_payload_align.max(8)
+---------+-----------+------------------------+
0         1           8 (or 16 for 16B align)

Boxed Variant (> 32B or recursive):
+--------------+---------+-----+------------------------+
| header: i64  | tag: u8 | pad | active arm payload     |  boxed_payload_offset = align_up(9, max_payload_align.max(8))
+--------------+---------+-----+------------------------+
0              8         9     16
```

### `#[repr(C)]` Flat Inline Layout (`inline_layout`)

`inline_layout` — [layout.rs](../../../crates/bf-hir/src/layout.rs#L191-L212)

A `#[repr(C)]` struct field must match the C ABI directly without Perceus headers or heap boxing, even when an embedded fixed array `[u8; 64]` or nested `#[repr(C)]` record exceeds 32 bytes:

```python
def inline_layout(ty: HirType, defs: list[HirTypeDef]) -> tuple[int, int]:
    match ty:
        case HirType.Array(elem, n):
            # Inline C array: never boxed regardless of total byte size
            sz, al = inline_layout(elem, defs)
            return (sz * n, al)
        case HirType.Nominal(n_ref):
            defn = defs[n_ref.id]
            if defn.repr_c and not defn.is_recursive and isinstance(defn.kind, Record):
                cl = composite([inline_layout(f.ty, defs) for f in defn.kind.fields], force_boxed=False)
                return (cl.payload_size, cl.payload_align)
            return mem_layout(ty)
        case _:
            return mem_layout(ty)
```

---

## 3. Cycle Detection, Fixed-Point Convergence & Ref Patching

`finalize_nominal_layouts` ([layout.rs](../../../crates/bf-hir/src/layout.rs#L354-L490)), `finalize_program_layouts` ([lib.rs](../../../crates/bf-hir/src/lib.rs#L1244-L1265)), `patch_type_refs` ([layout.rs](../../../crates/bf-hir/src/layout.rs#L519-L572))

```mermaid
flowchart TD
    A["Monomorphized HirProgram\n(placeholder HirNominalRefs from tie-the-knot interning)"] --> B["1. Build direct inline-containment graph\n(skip Vec, Map, RawVal, Weak, Handle, Fn)"]
    B --> C["2. Per-node DFS self-reachability (>= 1 edge)\nMark is_recursive = true, pre-seed (8, 8, boxed, rc, niche)"]
    C --> D["3. Fixed-point loop (up to N + 4 iterations)\nPatch typedef refs -> recompute Record/Adt/Newtype layouts"]
    D --> E{"Any HirNominalRef changed?"}
    E -- "Yes" --> D
    E -- "No" --> F["4. Final patch of all HirTypeDef inner fields/arms"]
    F --> G["5. finalize_program_layouts()\npatch_type_refs across rodata_consts, functions, expect_exit_thunks"]
```

```python
def finalize_nominal_layouts(type_defs: list[HirTypeDef]):
    n = len(type_defs)
    # Step 1: Build direct inline-containment adjacency list.
    # Only traverses Nominal, Nullable, CheckedOverflow, Array, Range, Record, Tuple, Variant.
    # Deliberately ignores Vec, Map, RawVal, Weak, Fn, Handle because they already heap-indirect!
    adj = [collect_direct_nominal_deps(d.kind) for d in type_defs]

    # Step 2: Detect inline cycles via DFS reachability (start ->+ start)
    for start in range(n):
        if can_reach(adj, start, start):
            d = type_defs[start]
            d.is_recursive = d.is_boxed = d.has_rc = d.uses_null_niche = True
            d.size = d.align = 8

    refs_map = {d.id: d.as_ref() for d in type_defs}
    c_defs_snapshot = list(type_defs) if any(d.repr_c for d in type_defs) else []

    # Step 3: Monotone fixed-point convergence across nested nominal types
    for _ in range(n + 4):
        changed = False
        for d in type_defs:
            patch_typedef_refs(d, refs_map)
            old = d.as_ref()
            match d.kind:
                case Record(fields):
                    cl = (composite([inline_layout(f.ty, c_defs_snapshot) for f in fields], d.is_recursive)
                          if d.repr_c else compute_composite_layout([f.ty for f in fields], d.is_recursive))
                    assign_field_offsets(fields, cl.offsets)
                    update_record_flags(d, cl)  # uses_null_niche = cl.is_boxed
                case Adt(arms):
                    vl = compute_variant_layout(arms, d.is_recursive)
                    update_adt_flags(d, vl)     # uses_null_niche = vl.is_boxed
                case Newtype(inner):
                    if d.is_recursive:
                        # Boxed recursive newtype: [header: i64 | pad | inner]
                        po = align_up(8, max(mem_layout(inner)[1], 1))
                        set_boxed_newtype(d, po, align_up(po + mem_layout(inner)[0], 8))
                    else:
                        # Zero-cost transparent wrapper: inherits inner's size, align, has_rc, uses_null_niche
                        set_transparent_newtype(d, inner)
            if d.as_ref() != old:
                refs_map[d.id] = d.as_ref()
                changed = True
        if not changed:
            break

    for d in type_defs:
        patch_typedef_refs(d, refs_map)
```

After `finalize_nominal_layouts` finishes, `finalize_program_layouts` builds the converged `refs_map` and runs `patch_type_refs` recursively over:
- `program.rodata_consts` (`c.ty`)
- Every function in `program.functions` and `program.expect_exit_thunks` (`params`, `capture_tys`, `ret_ty`, `HirBlock`, `HirStmt` including `HirFieldStep`, `HirExpr`, and `HirPattern` including `Binding.narrow_to` and `Array.rest`).

> [!IMPORTANT]
> **Why `patch_type_refs` is mandatory:** During monomorphization, recursive nominals are interned via tie-the-knot placeholders with provisional `HirNominalRef { size: 0, align: 1, is_boxed: false, ... }`. Any `HirType::Nominal` embedded inside expressions, patterns, or function signatures before layout convergence carries stale flags until `finalize_program_layouts` patches every occurrence in place.

---

## Key Call-Stack Trace

```text
bf_types::mono::Monomorphizer::run
 └─ bf_hir::finalize_program_layouts(&mut hir_program)         [bf-hir/src/lib.rs:1244]
     ├─ layout::finalize_nominal_layouts(&mut type_defs)       [bf-hir/src/layout.rs:354]
     │   ├─ collect_direct_nominal_deps                        [bf-hir/src/layout.rs:492]
     │   ├─ DFS self-reachability cycle detection              [bf-hir/src/layout.rs:384]
     │   └─ fixed-point layout propagation                     [bf-hir/src/layout.rs:409]
     │       ├─ inline_layout (repr(C) flat fields)            [bf-hir/src/layout.rs:191]
     │       ├─ compute_composite_layout                       [bf-hir/src/layout.rs:186]
     │       └─ compute_variant_layout                         [bf-hir/src/layout.rs:250]
     └─ patch_fn_refs / patch_expr_refs / patch_pat_refs       [bf-hir/src/lib.rs:1267]
         └─ layout::patch_type_refs                            [bf-hir/src/layout.rs:519]
```
