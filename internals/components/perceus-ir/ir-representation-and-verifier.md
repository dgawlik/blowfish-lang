# Perceus IR Representation, Pipeline & Verifier

## Executive Brief

`bf-ir` implements **Stage 4** of the Blowfish compiler: a custom SSA block-parameter intermediate representation purpose-built for **Perceus Reference Counting**, **inter-procedural borrow inference**, **Functional But In-Place (FBIP) reuse**, and **multi-value in-out `mut` returns**.

- **Inputs:** Concrete, monomorphized Typed HIR (`bf_hir::HirProgram`) plus `LowerOptions { checked_overflow: bool }`.
- **Outputs:** Verified `IrModule` containing concrete `IrTypeDef`s, immortal `.rodata` `const_table` entries, deduplicated `string_table`/`bytes_table`, and SSA `IrFunction`s consumed directly by Stage 5 Cranelift codegen (`bf-codegen`).
- **Upstream / Downstream Boundaries:** `bf-hir` (Stage 3 monomorphizer) $\rightarrow$ `bf-ir` (Stage 4 Perceus IR) $\rightarrow$ `bf-codegen` (Stage 5 Cranelift JIT/AOT).
- **Source Files Covered:**
  - [lib.rs](../../../crates/bf-ir/src/lib.rs) — Pipeline entry points (`lower_program`, `lower_program_to_pass`) and re-exports.
  - [ir.rs](../../../crates/bf-ir/src/ir.rs) — Core IR data structures, memory layout rules, `IrInst` instruction set, `operand_uses` ownership contract, and telemetry stats.
  - [verify.rs](../../../crates/bf-ir/src/verify.rs) — Structural, type, Cooper–Harvey–Kennedy dominance, abstract Perceus RC balance, and linear FBIP reuse-token verifier.
  - [pretty.rs](../../../crates/bf-ir/src/pretty.rs) — Canonical textual IR pretty-printer (`bf dump perceus`).

> [!IMPORTANT]
> **Critical IR Invariants**
> 1. **Zero PHI Nodes:** All SSA merges use typed block parameters (`IrBlock::params`) matched positionally by incoming `Jump` and `BrIf` argument lists.
> 2. **Single Source of Truth for Ownership:** `IrInst::operand_uses` ([ir.rs](../../../crates/bf-ir/src/ir.rs#L1217-L1479)) defines whether every operand is `Owned` or `Borrowed`. Borrow inference (`borrow.rs`), RC insertion (`rc.rs`), and the verifier (`verify.rs`) all query this exact contract.
> 3. **Layout Parity with HIR & Runtime:** `IrType::mem_layout`, `is_boxed`, `boxed_alloc_metrics`, and `compute_closure_env_layout` match `bf_hir::layout` byte-for-byte (`UNBOXED_MAX_BYTES = 32`, `HEAP_HEADER_BYTES = 8`, `CLOSURE_ENV_HEADER_BYTES = 24`).
> 4. **Canonical Tag Ordering:** Structural `Variant` and nominal `Adt` tags are stored in `BTreeMap<String, Vec<IrType>>`, so runtime `u8` discriminants are always alphabetical indices.
> 5. **Linear FBIP Reuse Tokens:** Every `DropReuse` produces a `ReuseToken(T)` that must be consumed **exactly once** within the **same basic block** by an `AllocReuse*` of matching type `T`.

---

## 1. Stage 4 Pipeline Orchestration (`lib.rs`)

The crate exposes two top-level drivers in [lib.rs](../../../crates/bf-ir/src/lib.rs#L18-L41):
- `lower_program(hir, opts)` runs all four passes through `PerceusPass::PostFbip`.
- `lower_program_to_pass(hir, opts, pass)` stops immediately after the requested [`PerceusPass`](../../../crates/bf-ir/src/ir.rs#L78-L105) (`pre-rc`, `post-borrow`, `post-rc`, or `post-fbip`), powering `bf dump perceus --pass=...` and pass-level verification.

```mermaid
flowchart LR
    HIR["bf_hir::HirProgram"] --> L["lower::lower_program_pre_rc (PreRc)"]
    L -->|"pass >= PostBorrow"| B["borrow::infer_borrows (PostBorrow)"]
    B -->|"pass >= PostRc"| R["rc::insert_rc (PostRc)"]
    R -->|"pass >= PostFbip"| F["fbip::optimize_fbip (PostFbip)"]
    F --> M["IrModule"]
    M --> V["verify::verify_module_at_pass"]
    M --> P["pretty::format_module"]
    M --> C["bf-codegen (Cranelift)"]
```

### Pass Orchestration & Verification Call Stack

```text
bf_ir::lower_program(hir: &HirProgram, opts: LowerOptions) -> IrModule  [lib.rs#L18-L20]
└─ bf_ir::lower_program_to_pass(hir, opts, PerceusPass::PostFbip)       [lib.rs#L24-L41]
   ├─ bf_ir::lower::lower_program_pre_rc(hir, opts) -> IrModule         [lower.rs#L29-L101]
   │  └─ lower_function(...) -> IrFunction                              [lower.rs#L239-L338]
   │     └─ prune_and_renumber_blocks(blocks)                           [lower.rs#L5630-L5674]
   ├─ bf_ir::borrow::infer_borrows(&mut module)                         [borrow.rs#L14-L131]
   ├─ bf_ir::rc::insert_rc(&mut module)                                 [rc.rs#L16-L29]
   │  └─ insert_rc_in_function(f, &callee_modes)                        [rc.rs#L48-L355]
   └─ bf_ir::fbip::optimize_fbip(&mut module)                           [fbip.rs#L17-L21]
      └─ optimize_fbip_in_fn(f)                                         [fbip.rs#L23-L166]

bf_ir::verify::verify_module(&module)                                   [verify.rs#L36-L38]
└─ verify_module_at_pass(&module, PerceusPass::PostFbip)                [verify.rs#L42-L56]
   └─ verify_function_at_pass(f, &module, pass)                         [verify.rs#L62-L650]
      ├─ compute_rpo_and_preds(f)                                       [verify.rs#L925-L961]
      ├─ compute_dominators(n, &rpo, &rpo_pos, &preds)                  [verify.rs#L964-L1007]
      └─ verify_rc_and_tokens(f, &module, &defs, &mut errors)           [verify.rs#L653-L922]
```

---

## 2. Core IR Data Structures & Type System (`ir.rs`)

### Module, Function, Block & Terminator Model

*Source: `IrModule`, `IrFunction`, `IrParam`, `IrBlock`, `IrTerminator`, `IrTypeDef`, `PerceusPass`, `ParamMode` — [ir.rs](../../../crates/bf-ir/src/ir.rs#L21-L162), [ir.rs](../../../crates/bf-ir/src/ir.rs#L473-L532), [ir.rs](../../../crates/bf-ir/src/ir.rs#L1630-L1683).*

```python
class PerceusPass(IntEnum):
    PreRc = 0       # "pre-rc"
    PostBorrow = 1  # "post-borrow"
    PostRc = 2      # "post-rc"
    PostFbip = 3    # "post-fbip"

class ParamMode(Enum):
    Owned = "owned"
    Borrowed = "borrowed"

@dataclass
class IrTypeDef:
    repr_c: bool
    id: IrNominalId
    module: str
    name: str
    is_opaque: bool
    is_recursive: bool
    is_boxed: bool
    has_rc: bool
    uses_null_niche: bool
    size: int             # stack/inline footprint in bytes
    align: int
    alloc_size: int       # heap allocation size if boxed (including 8B header)
    payload_offset: int   # offset from heap ptr to payload
    kind: IrTypeDefKind   # Record(fields) | Adt(BTreeMap<tag, [IrType]>) | Newtype(inner)

@dataclass
class IrParam:
    value: ValueId
    mode: ParamMode
    is_mut: bool
    ty: IrType

@dataclass
class IrBlock:
    id: BlockId
    params: list[tuple[ValueId, IrType]]
    insts: list[IrInst]
    terminator: IrTerminator

# IrTerminator variants:
#   Jump(target: BlockId, args: list[ValueId])
#   BrIf(cond: ValueId, then_bb: BlockId, then_args: list[ValueId],
#        else_bb: BlockId, else_args: list[ValueId])
#   Return(val: Optional[ValueId], mut_outs: list[ValueId])
#   Unreachable

@dataclass
class IrFunction:
    foreign: Optional[ForeignSig]
    module: str
    name: str
    is_test: bool
    is_closure: bool            # pins indirect-call ABI: %env Borrowed, all RC params Owned
    capture_tys: list[IrType]
    params: list[IrParam]
    mut_param_indices: list[int] # indices into `params` returned via multi-value `mut_outs`
    ret_ty: IrType
    is_effectful: bool
    effects: EffectSet
    blocks: list[IrBlock]       # blocks[0] is always entry bb0; bb.id.0 == index

@dataclass
class IrModule:
    type_defs: list[IrTypeDef]
    const_table: list[IrConstEntry]  # immortal .rodata entries (header == 0)
    functions: list[IrFunction]
    main_fn: Optional[int]
    expect_exit_thunks: list[int]    # indices into `functions`
    string_table: list[str]
    bytes_table: list[bytes]
```

### `IrType` Classification & Memory Layout Rules

*Source: `IrType`, `compute_closure_env_layout` — [ir.rs](../../../crates/bf-ir/src/ir.rs#L118-L387).*

| `IrType` Variant | `(size, align)` | `is_rc()` | `uses_null_niche()` | Notes / Heap Layout |
| --- | --- | --- | --- | --- |
| `Int(k)` / `Float(k)` / `Bool` / `Char` | scalar (`1..8`B) | `false` | `false` | Pure register scalars. |
| `Unit` / `Never` / `Range(Full, _)` | `(0, 1)` | `false` | `false` | `has_runtime_repr() == false`. |
| `RawPtr(name)` | `(8, 8)` | `false` | `true` | Non-RC foreign pointer with `0x0` null niche. |
| `ClosureEnv` | `(8, 8)` | `false` | `false` | Hidden param 0 of lifted closures/thunks; non-RC borrowed pointer. |
| `ReuseToken(T)` | `(8, 8)` | `false` | `false` | Linear heap cell pointer produced by `DropReuse`. |
| `Str`, `Vec(T)`, `Map(K,V)`, `RawVal(T)`, `Handle(..)` | `(8, 8)` | `true` | `true` | Perceus RC heap pointer (`[ header: i64 \| ... ]`). |
| `Bytes` | `(24, 8)` | `true` | `true` | 24B view `{ buf: ptr, offset: usize, len: usize }`; `buf == 0` niche. |
| `Dyn(name)`, `Fn { params, ret }` | `(16, 8)` | `true` | `true` | Fat pointer `{ fn_or_vtable_ptr, env_or_data_ptr }`; word 0 == 0 niche. |
| `Weak(target)` | `target.mem_layout()` | `true` | `true` | Word 0 is the weak sidecar/handle pointer; extra words preserve `Bytes` slice or `Dyn` vtable. |
| `Nullable(inner)` | `inner` if niche else `{ u8, pad, inner }` | `inner.is_rc()` | `false` | Flat nullable; zero overhead for heap pointers and boxed composites. |
| `Range(kind, elem)` | `0`, `esz`, or `2*esz` | `false` | `false` | Half-open & inclusive store `(start, end)`; `From`/`To*` store 1 bound. |
| `CheckedOverflow(inner)` | `{ u8, pad, inner }` | `inner.is_rc()` | `false` | Dedicated `[#Ok(T) \| #Overflow]` layout for checked downcasts. |
| `RcStats` / `RcRawSnapshot` | `(48, 8)` / `(56, 8)` | `false` | `false` | 6 `usize` fields (`RcStats`) / raw counter snapshot (`RcRawSnapshot`). |
| `Record` / `Tuple` / `Array` / `Variant` | inline if `<= 32B`, else `(8, 8)` | `is_boxed()` or any child `is_rc()` | `is_boxed()` | Boxed when unboxed size > `UNBOXED_MAX_BYTES` (32B). Variants align unboxed tag payload to `max_payload_align.max(8)`. |
| `Nominal(nref)` | `(n.size, n.align)` | `n.has_rc` | `n.uses_null_niche` | Layout flags precomputed in `bf-hir` (recursive ADTs always boxed). |

**Boxed Allocation & Closure Environment Metrics** ([ir.rs](../../../crates/bf-ir/src/ir.rs#L164-L179), [ir.rs](../../../crates/bf-ir/src/ir.rs#L279-L321)):
- **Boxed Record / Tuple / Array:** `payload_offset = align_up(8, payload_align)`, `alloc_size = align_up(payload_offset + payload_size, 8)`.
- **Boxed Variant:** `[ header: i64 (8B) | tag: u8 (1B) | pad | max_arm_payload ]`, with `payload_offset = align_up(9, max_palign.max(8))` and `alloc_size = align_up(payload_offset + max_psize, 8)`.
- **Closure Environment (`compute_closure_env_layout`):** Starts after `CLOSURE_ENV_HEADER_BYTES = 24` (`header: i64`, `env_ops: *const TypeOps`, `name_str: *mut BfBufHeader`), aligns each capture `cty` to `al.max(1)`, and rounds total `alloc_size` up to `max_align.max(8)`.

---

## 3. Instruction Set & Ownership Contract (`IrInst`)

*Source: `IrInst`, `IrInst::defs`, `IrInst::operand_uses` — [ir.rs](../../../crates/bf-ir/src/ir.rs#L533-L1479).*

### Instruction Families

1. **Constants & `.rodata`:** `ConstInt`, `ConstUint`, `ConstFloat`, `ConstBool`, `ConstChar`, `ConstStr`, `ConstBytes`, `ConstData` (immortal `.rodata` with `header == 0`), `ConstNull`, `ConstUnit`.
2. **Perceus RC, Weak & FBIP:** `Dup`, `Drop`, `WeakNew`, `WeakUpgrade`, `WeakIsAlive`, `WeakDup`, `WeakDrop`, `IsUnique`, `DropReuse { observer_write }`, `AllocBox`, `AllocReuse`, `AllocBoxedRecord`, `AllocReuseRecord`, `AllocBoxedVariant`, `AllocReuseVariant`.
3. **Concurrency Primitives:** `MarkShared { val, ty }` (transitions biased RC graph to shared-immutable before cross-thread transfer), `ReplyNew { dst, waiter, worker, ty }` (multi-def: defines `dst: Reply[R]` and `waiter: usize`).
4. **Nullables, Ranges & Checked Downcasts:** `MakeSome`, `NullableIsSome`, `NullableUnwrap`, `MakeRange`, `RangeStart`, `RangeEnd`, `TryCast`, `CheckedIsOk`, `CheckedUnwrap`.
5. **Composites & Nominals:** `MakeVariant`, `VariantTag`, `VariantPayload`, `MakeRecord`, `RecordField`, `MakeTuple`, `TupleField`, `MakeArray`, `MakeArrayRepeat`, `ArraySlice`, `ArrayElem`, `WrapNominal`, `UnwrapNominal`, `StructField` (for `RcStats`).
6. **Closures & Dynamic Dispatch:** `MakeClosure { vtable: Option<(meta_const_id, Vec<fn_idx>)>, fn_idx, captures }` (shared by closures and `dyn Interface` boxing), `FnValue { fn_idx, name_str_id }`, `LoadCapture { env, index, offset }`, `CallIndirect { mut_out, slot, callee, args }`.
7. **Collections, Strings & Hashing:** `CtorCall`, `ReadMethod`, `MutMethod { dst, new_recv }`, `IndexRead`, `IndexWrite { new_recv }`, `StrConcat`, `ToStr`, `Hash`.
8. **Arithmetic, Comparisons, Casts & Calls:** `Unary { checked }`, `Binary { checked }`, `Cmp`, `Widen`, `TruncCast`, `Call { dst, mut_outs, callee_idx, args }`, `CallIntrinsic`.
9. **Testing & RC Telemetry:** `TestingAssert`, `TestingAssertEq { negate }`, `TestingFail`, `TestingExpectExit { thunk_id }`, `RcRawSnapshot`, `RcStatsDiff`, `TestingCheckNoLeaks` (testing assertions return structural `[#Fail(Str) | #Ok(Unit)]`).

### Multi-Definition Instructions (`IrInst::defs`)

Most instructions define 0 values (pure RC/barrier ops: `MarkShared`, `Dup`, `Drop`, `WeakDup`, `WeakDrop`) or 1 value (`single_def()`). Four instructions produce **multiple** SSA definitions ([ir.rs](../../../crates/bf-ir/src/ir.rs#L1056-L1104)):
- `ReplyNew` $\rightarrow$ `[(dst, ty), (waiter, usize)]`
- `MutMethod` $\rightarrow$ `[(dst, ret_ty), (new_recv, recv_ty)]`
- `CallIndirect` (when `mut_out = Some(out)`) $\rightarrow$ `[(dst, ret_ty), out]`
- `Call` $\rightarrow$ `[(dst, ret_ty), *mut_outs]`

### Single-Source-of-Truth Operand Modes (`IrInst::operand_uses`)

Every operand passed to an instruction is classified as `Owned` (consumes 1 RC count) or `Borrowed` (reads without consuming):

```python
# Summarized contract of IrInst::operand_uses(self, module) — ir.rs#L1217-L1479
def operand_uses(inst, module) -> list[tuple[ValueId, ParamMode]]:
    match inst:
        # Pure RC / Weak / FBIP
        case Dup(val) | WeakDup(val) | IsUnique(val) | MarkShared(val) | ReplyNew(worker=val):
            return [(val, Borrowed)]
        case WeakNew(val) | WeakUpgrade(val) | WeakIsAlive(val):
            return [(val, Borrowed)]
        case Drop(val) | WeakDrop(val) | DropReuse(val):
            return [(val, Owned)]
        case AllocBox(val):
            return [(val, Owned)]
        case AllocReuse(token, val):
            return [(token, Owned), (val, Owned)]
        case AllocReuseRecord(token, fields) | AllocReuseVariant(token, payloads=fields):
            return [(token, Owned), *((v, Owned) for v, _ in fields)]

        # Constructors consume their children; projections borrow their container
        case MakeSome(val) | WrapNominal(val) | MakeArrayRepeat(elem=val) | TestingFail(msg=val):
            return [(val, Owned)]
        case MakeVariant(payloads=xs) | AllocBoxedVariant(payloads=xs) \
           | MakeRecord(fields=xs) | AllocBoxedRecord(fields=xs) \
           | MakeTuple(elems=xs) | MakeClosure(captures=xs):
            return [(v, Owned) for v, _ in xs]
        case MakeArray(elems=xs):
            return [(v, Owned) for v in xs]
        case NullableIsSome(val) | NullableUnwrap(val) | VariantTag(val) | VariantPayload(val) \
           | RecordField(val) | TupleField(val) | ArrayElem(val) | ArraySlice(val) \
           | UnwrapNominal(val) | LoadCapture(env=val) | ToStr(val) | Hash(val) | StructField(val):
            return [(val, Borrowed)]

        # Calls & indirect dispatch
        case Call(callee_idx, args):
            # Queries callee's inferred ParamMode (defaults to Owned if out-of-range)
            return [(a, module.functions[callee_idx].params[i].mode) for i, a in enumerate(args)]
        case CallIndirect(callee, args):
            return [(callee, Borrowed), *((a, Owned) for a in args)]
        case CallIntrinsic(args):
            return [(a, Borrowed) for a in args]

        # Collections & Concurrency CtorCall / ReadMethod / MutMethod / IndexWrite
        case CtorCall(op=CtorOp.Concurrent(cop), args):
            # Spawn/Send/TrySend/Ask/AskTimeout/Reply transfer the LAST argument as Owned
            transfer = cop in {Spawn, Send, TrySend, Ask, AskTimeout, Reply}
            return [(a, Owned if (transfer and i == len(args) - 1) else Borrowed)
                    for i, a in enumerate(args)]
        case CtorCall(op, args):
            mode = Owned if op in {BytesFromStr, BytesFromVecU8, RawValAlloc} else Borrowed
            return [(a, mode) for a in args]
        case ReadMethod(op, receiver, args):
            recv_mode = Owned if op == RawValIntoInner else Borrowed
            return [(receiver, recv_mode), *((a, Borrowed) for a in args)]
        case MutMethod(op, receiver, args):
            arg_mode = Owned if op in {VecRestore, VecPush, MapInsert, RawValWrite} else Borrowed
            return [(receiver, Owned), *((a, arg_mode) for a in args)]
        case IndexWrite(receiver, recv_ty, index, val):
            idx_mode = Owned if isinstance(recv_ty, Map) else Borrowed
            return [(receiver, Owned), (index, idx_mode), (val, Owned)]
        # All other read/arithmetic/cmp/cast/range/testing ops: all operands Borrowed.
```

> [!NOTE]
> `IrFunction::stats()` ([ir.rs](../../../crates/bf-ir/src/ir.rs#L1698-L1734)) computes `PerceusFnStats { block_count, inst_count, dup_count, drop_count, fbip_reuse_count, weak_op_count, mark_shared_count }`. Notably, `MutMethod(RawValWrite)` is counted under `drop_count` prior to FBIP expansion (since it semantically drops the old cell contents), while `AllocReuse*` instructions increment `fbip_reuse_count`.

---

## 4. Built-In Perceus IR Verifier (`verify.rs`)

*Source: `verify_module_at_pass`, `verify_function_at_pass`, `verify_rc_and_tokens`, `compute_rpo_and_preds`, `compute_dominators` — [verify.rs](../../../crates/bf-ir/src/verify.rs#L42-L1007).*

The verifier runs in two tiers depending on `pass`:
- **All passes (`PreRc`..`PostFbip`):** Structural integrity, unique SSA definitions, exact SSA dominance, operand/edge/return type soundness, `dyn`/closure vtable invariants, and intra-block exclusive-handle transfer checks.
- **RC passes (`PostRc` & `PostFbip`):** Abstract ownership interpreter verifying exact Perceus RC balance across all CFG paths and linear intra-block FBIP reuse-token pairing.

### Phases 1–4: Structural, Dominance & Type Verification

1. **Block & Entry Integrity** ([verify.rs](../../../crates/bf-ir/src/verify.rs#L78-L105)): Requires non-empty `f.blocks`, contiguous `bb.id.0 == idx`, and exact 1:1 `(ValueId, IrType)` match between `bb0.params` and `f.params`.
2. **Unique SSA Definitions** ([verify.rs](../../../crates/bf-ir/src/verify.rs#L107-L122)): Builds `defs: HashMap<ValueId, (bb_idx, Option<inst_idx>, IrType)>` and flags any duplicate `ValueId` across block params and instructions.
3. **Exact Dominator Tree — Cooper, Harvey & Kennedy (2001)** ([verify.rs](../../../crates/bf-ir/src/verify.rs#L925-L1007)):

```python
# compute_dominators — verify.rs#L964-L1007
def compute_dominators(n: int, rpo: list[int], rpo_pos: list[Optional[int]],
                       preds: list[list[int]]) -> list[Optional[int]]:
    idom: list[Optional[int]] = [None] * n
    idom[0] = 0

    def intersect(b1: int, b2: int) -> int:
        while b1 != b2:
            while rpo_pos[b1] > rpo_pos[b2]:
                b1 = idom[b1]
            while rpo_pos[b2] > rpo_pos[b1]:
                b2 = idom[b2]
        return b1

    changed = True
    while changed:
        changed = False
        for b in rpo:
            if b == 0:
                continue
            new_idom = None
            for p in preds[b]:
                if idom[p] is not None:
                    new_idom = p if new_idom is None else intersect(p, new_idom)
            if idom[b] != new_idom:
                idom[b] = new_idom
                changed = True
    return idom
```

4. **Dominance & Specialized Type Soundness Checks** ([verify.rs](../../../crates/bf-ir/src/verify.rs#L149-L639)):
   - Every operand used at `(b_idx, i_idx)` must be defined in a reachable block `def_bb` where either `def_bb == b_idx` with `def_pos < i_idx` (or `def_pos is None`, i.e., block param), or `dominates(def_bb, b_idx)`.
   - **Exclusive Handle Alias Detection (`E_ALIASED_HANDLE`)** on `MarkShared { val, ty }` ([verify.rs](../../../crates/bf-ir/src/verify.rs#L180-L212)): collects `roots = [(val, ty)]` plus all `(cval, cty)` if `val` was defined by `MakeClosure`. For any root with `Handle(k, ..)` where `k.is_exclusive()`, scans `bb.insts[i_idx + 2..]` (skipping `i_idx + 1`, which is the transferring `CtorCall` itself). Any later use in the block proves an external alias and fails verification with `E_ALIASED_HANDLE`.
   - **Weak Target Whitelist:** `WeakNew`/`WeakUpgrade` only permit `Str`, `Bytes`, `Vec`, `Map`, `RawVal`, `Handle(Thread)`, or `Dyn`. `WeakDup`/`WeakDrop` only permit `Weak(T)` or `Nullable(Weak(T))`.
   - **FBIP Token Types:** `AllocReuse` requires `ReuseToken(RawVal(elem_ty))`; `AllocReuseRecord`/`AllocReuseVariant` require `ReuseToken(ty)`.
   - **Calls & Dynamic Dispatch:** Checks `Call` arg counts/types, `mut_outs.len() == callee.mut_param_indices.len()`, `ret_ty` equality; `CallIndirect` validates `Dyn` vtable slot calls vs `Fn` signatures; `MakeClosure` with `vtable = Some((meta, methods))` verifies `ty` is `Dyn`, `captures.len() == 1`, `const_table[meta]` exists, `methods[0] == fn_idx`, and every vtable entry has `is_closure == true`.
   - **CFG Edges & Returns:** Every `Jump`/`BrIf` edge must match target `bb.params` arity and types; `BrIf.cond` must be `Bool`; `Return` must supply `f.mut_param_indices.len()` typed `mut_outs` and a `val` matching `f.ret_ty`.

### Phase 5: Abstract Perceus RC & Linear Token Interpreter (`verify_rc_and_tokens`)

*Source: `verify_rc_and_tokens` — [verify.rs](../../../crates/bf-ir/src/verify.rs#L653-L922).*

Only executed when Phases 1–4 produced zero errors and `pass in {PostRc, PostFbip}`. It runs a forward worklist dataflow analysis where the abstract state at block entry is `owned: BTreeMap<ValueId, i32>` (the exact owned reference count held by the current frame for each RC SSA value; entries with count `0` are omitted).

```python
# verify_rc_and_tokens — verify.rs#L653-L922
def verify_rc_and_tokens(f: IrFunction, module: IrModule, defs, errors):
    borrowed_params = {p.value for p in f.params if p.ty.is_rc() and p.mode == Borrowed}
    entry_states: list[Optional[dict[ValueId, int]]] = [None] * len(f.blocks)
    entry_states[0] = {p.value: 1 for p in f.params if p.ty.is_rc() and p.mode == Owned}

    worklist = deque([0])
    while worklist:
        b_idx = worklist.popleft()
        owned = dict(entry_states[b_idx])
        live_tokens: set[ValueId] = set()  # strictly intra-block!

        for inst in f.blocks[b_idx].insts:
            match inst:
                case Dup(val) | WeakDup(val) if is_rc(val):
                    assert_readable(owned, borrowed_params, val)  # borrowed or owned[val] > 0
                    owned[val] = owned.get(val, 0) + 1
                case Drop(val) | WeakDrop(val) if is_rc(val):
                    if val in borrowed_params and owned.get(val, 0) == 0:
                        error("cannot drop borrowed parameter")
                    else:
                        dec_owned(owned, val)  # errors on <= 0 (double-drop / drop after move)
                case DropReuse(dst, val):
                    if is_rc(val):
                        if val in borrowed_params and owned.get(val, 0) == 0:
                            error("cannot drop_reuse borrowed parameter")
                        else:
                            dec_owned(owned, val)
                    live_tokens.add(dst)
                case AllocReuse(dst, token, val) \
                   | AllocReuseRecord(dst, token, fields=_) \
                   | AllocReuseVariant(dst, token, payloads=_):
                    if token not in live_tokens:
                        error("invalid or already-used reuse token")
                    live_tokens.discard(token)
                    for child in rc_children(inst):
                        dec_owned(owned, child)
                    owned[dst] = owned.get(dst, 0) + 1
                case _:
                    for u, mode in inst.operand_uses(module):
                        if not is_rc(u): continue
                        if mode == Borrowed:
                            assert_readable(owned, borrowed_params, u)
                        else:
                            dec_owned(owned, u)
                    for d, dty in inst.defs():
                        if dty.is_rc():
                            owned[d] = owned.get(d, 0) + 1

        # Invariant: no reuse token may escape a basic block
        if live_tokens:
            error(f"FBIP token leak: {live_tokens}")

        # Terminator verification & CFG join balance
        match f.blocks[b_idx].terminator:
            case Jump(target, args):
                propagate_edge(target, args, owned)
            case BrIf(then_bb, then_args, else_bb, else_args):
                propagate_edge(then_bb, then_args, dict(owned))
                propagate_edge(else_bb, else_args, owned)
            case Return(val, mut_outs):
                for rv in [*( [val] if val else [] ), *mut_outs]:
                    if is_rc(rv):
                        dec_owned(owned, rv)
                if owned:
                    error(f"RC leak at return: {owned}")
            case Unreachable:
                pass

def propagate_edge(target, args, state):
    for a in args:
        if is_rc(a):
            dec_owned(state, a)
    for pv, pty in f.blocks[target].params:
        if pty.is_rc():
            state[pv] = state.get(pv, 0) + 1
    if entry_states[target] is None:
        entry_states[target] = state
        worklist.append(target)
    elif entry_states[target] != state:
        error(f"unbalanced RC state across CFG join at {target}")
```

> [!WARNING]
> **Exact Join Equality Invariant:** `verify_rc_and_tokens` does **not** widen or intersect `owned` maps at CFG joins—it requires `entry_states[target] == state` identically along every incoming edge. This is only satisfiable because Pass 2 (`rc.rs`) splits critical `br_if` edges and inserts branch-entry edge drops so every predecessor arrives with the exact same live owned set.

---

## 5. Canonical IR Pretty-Printer (`pretty.rs`)

*Source: `format_module`, `format_function` — [pretty.rs](../../../crates/bf-ir/src/pretty.rs#L6-L90).*

`pretty.rs` formats an `IrModule` into deterministic human-readable text for `bf dump perceus` and snapshot tests:
- **Module Preamble:** When `fn_filter` is `None`, emits `opaque type nom#<id> (<name>) [size=..., align=..., boxed|unboxed]` headers for all `type_defs` and suppresses internal `__bf_expect_exit_thunk_*` functions (shown only when explicitly matched by `fn_filter`).
- **Function Signatures:** Renders `effect<tag1, tag2>` prefix when `is_effectful`, explicit `owned`/`borrowed` and `mut` annotations per parameter, and parenthesized multi-value return types `(ret_ty, mut_ty0, ...)` whenever `mut_param_indices` is non-empty.
- **Notable Instruction Syntax:**
  - `drop_reuse_write` vs `drop_reuse` distinguishes `observer_write == true` (preserving weak observers on `RawVal.write`) from general FBIP reuse.
  - `make_dyn <ty> meta#<id> vtable[...](%capture)` vs `make_closure <ty> @fn#<idx>(...)`.
  - `%updated, %dst = call_indirect %callee.vtable[<slot>](...) -> <ret_ty>` renders both optional `mut_out` and `dyn` vtable dispatch slot.
  - Checked integer arithmetic appends `.checked` (`add.checked`, `neg.checked`) only when `checked && ty.is_int()`.
