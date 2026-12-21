# Borrow Inference, Perceus RC Insertion & FBIP Reuse Passes

## Executive Brief

After `lower.rs` emits `pre-rc` SSA IR, three sequential Stage 4 passes transform it into leak-free, borrow-optimized, FBIP-accelerated Perceus IR:

1. **Pass 1 — Inter-Procedural Borrow Inference** ([borrow.rs](../../../crates/bf-ir/src/borrow.rs)): Koka / Lean 4 style monotone fixpoint that refines RC parameters from `Owned` to `Borrowed` whenever they do not escape, mutate, merge into block parameters, or feed a matching-type boxed allocation.
2. **Pass 2 — Exact Perceus RC Insertion** ([rc.rs](../../../crates/bf-ir/src/rc.rs)): Splits critical `br_if` edges, runs backward RC liveness, inserts minimal `Dup`/`Drop` (plus `MarkShared` on concurrency transfers) at exact last-use points, and specializes `WeakDup`/`WeakDrop`.
3. **Pass 3 — FBIP Reuse Optimization** ([fbip.rs](../../../crates/bf-ir/src/fbip.rs)): Expands `RawValWrite` into observer-preserving `DropReuse` + `AllocReuse`, then greedily pairs intra-block `Drop` + `Alloc*` of identical boxed types across barrier-free spans into linear `DropReuse` + `AllocReuse*` reuse tokens.

```mermaid
flowchart LR
    Pre["PreRc IrModule (all RC params Owned, 0 RC ops)"] --> P1["Pass 1: borrow::infer_borrows"]
    P1 -->|"PostBorrow: minimal Owned params"| P2["Pass 2: rc::insert_rc"]
    P2 -->|"PostRc: split br_if edges, exact dup/drop/weak/mark_shared"| P3["Pass 3: fbip::optimize_fbip"]
    P3 -->|"PostFbip: RawValWrite + Drop/Alloc fused to DropReuse/AllocReuse*"| Ver["verify::verify_module"]
```

---

## 1. Pass 1: Inter-Procedural Borrow Inference (`borrow.rs`)

*Source: `infer_borrows` — [borrow.rs](../../../crates/bf-ir/src/borrow.rs#L14-L131).*

### Design & Key Heuristics

Borrow inference eliminates redundant caller-side `dup` and callee-side `drop` pairs on read-only RC parameters. It starts optimistically (`Borrowed`) and promotes parameters to `Owned` on a two-point lattice (`Borrowed < Owned`) until a global fixpoint is reached across all functions in the module.

Three constraints shape the initialization step **before** fixpoint propagation:
1. **Closure / Adapter ABI Pinning (`f.is_closure`):** Indirect calls (`CallIndirect`) do not know the concrete target function at compile time. Therefore, every closure and `FnValue` adapter thunk pins its hidden `%env: ClosureEnv` (non-RC) to `Borrowed` and **all** RC parameters to `Owned`.
2. **In-Out `mut` Parameters (`p.is_mut`):** Mutable RC parameters are consumed and returned via `mut_outs`, so they must remain `Owned`.
3. **Reuse-Owned Borrow Heuristic (Reinking et al., PLDI 2021):** Before setting initial modes, the pass collects every boxed type allocated anywhere in `f`'s body (`AllocBox` $\rightarrow$ `RawVal(elem_ty)`, `AllocBoxedRecord(ty)`, `AllocBoxedVariant(ty)`). Any RC parameter whose exact `IrType` appears in `alloc_boxed_tys` is initialized to `Owned`! Without this heuristic, a function like `fn bump_a(r: BigRec) -> BigRec` that only reads `r`'s fields and constructs a new `BigRec` would infer `r` as `Borrowed`, preventing Pass 2 from emitting `Drop(r)` and depriving Pass 3 of the `DropReuse` opportunity.

### Algorithm

```python
# infer_borrows — borrow.rs#L14-L131
def infer_borrows(module: IrModule) -> None:
    # Phase 1: Initial parameter mode assignment
    for f in module.functions:
        if f.is_closure:
            for p in f.params:
                p.mode = Owned if p.ty.is_rc() else Borrowed
            continue

        alloc_boxed_tys = set()
        for bb in f.blocks:
            for inst in bb.insts:
                match inst:
                    case AllocBox(elem_ty=e):
                        alloc_boxed_tys.add(RawVal(e))
                    case AllocBoxedRecord(ty=t) | AllocBoxedVariant(ty=t):
                        alloc_boxed_tys.add(t)

        for p in f.params:
            if p.ty.is_rc() and (p.is_mut or p.ty in alloc_boxed_tys):
                p.mode = Owned
            else:
                p.mode = Borrowed

    # Phase 2: Inter-procedural monotone fixpoint
    while True:
        changed = False
        for f in module.functions:
            borrowed_idx = {
                p.value: i for i, p in enumerate(f.params)
                if p.ty.is_rc() and p.mode == Borrowed
            }
            if not borrowed_idx:
                continue

            to_promote = []
            for bb in f.blocks:
                # 1. Instruction operands requiring Owned (includes direct Call to callees!)
                for inst in bb.insts:
                    for val, mode in inst.operand_uses(module):
                        if mode == Owned and val in borrowed_idx:
                            to_promote.append(borrowed_idx[val])
                # 2. Terminators: returns, mut_outs, and ALL block-parameter edges require Owned
                match bb.terminator:
                    case Return(val, mut_outs):
                        for v in ([val] if val is not None else []) + mut_outs:
                            if v in borrowed_idx:
                                to_promote.append(borrowed_idx[v])
                    case Jump(args=edge_args):
                        for v in edge_args:
                            if v in borrowed_idx:
                                to_promote.append(borrowed_idx[v])
                    case BrIf(then_args=ta, else_args=ea):
                        for v in ta + ea:
                            if v in borrowed_idx:
                                to_promote.append(borrowed_idx[v])
                    case Unreachable:
                        pass

            for p_idx in to_promote:
                if f.params[p_idx].mode != Owned:
                    f.params[p_idx].mode = Owned
                    changed = True

        if not changed:
            break
```

> [!NOTE]
> **Why Block-Parameter Edges Promote to `Owned`:** In Perceus IR, every non-entry block parameter (`bb_k.params`) is uniformly treated as an **owned** value (`+1` RC on entry). Passing a `Borrowed` parameter into a `Jump`/`BrIf` argument list therefore promotes it to `Owned` (avoiding mixed borrowed/owned block parameters and keeping Pass 2 + the verifier exact).

---

## 2. Pass 2: Exact Perceus RC Insertion (`rc.rs`)

*Source: `insert_rc`, `fn_has_any_rc_value`, `insert_rc_in_function`, `split_br_if_edges`, `operand_uses_with_callee_modes` — [rc.rs](../../../crates/bf-ir/src/rc.rs#L16-L485).*

### Invariants & Pre-Transformation

1. **Zero-Overhead Scalar Fast Path:** `fn_has_any_rc_value` ([rc.rs](../../../crates/bf-ir/src/rc.rs#L31-L46)) checks function params, return type, block params, and instruction defs. Functions with zero RC values are skipped untouched (no edge splitting, no liveness overhead).
2. **Callee Mode Snapshot:** `insert_rc` snapshots `callee_modes: Vec<Vec<ParamMode>>` up front so each function can be rewritten mutably in place while querying callee parameter modes through `operand_uses_with_callee_modes`.
3. **Critical & RC-Arg `br_if` Edge Splitting (`split_br_if_edges`, [rc.rs](../../../crates/bf-ir/src/rc.rs#L372-L448)):**
   Before liveness runs, any `BrIf` outgoing edge (`then` or `else`) is split into a fresh trampoline block `{ params: [], insts: [], terminator: Jump { target, args } }` whenever:
   - `in_degree[target] > 1` (critical edge to a join/header block), **OR**
   - `args` contains any RC-typed value.

   This establishes two critical invariants for the rest of Pass 2:
   - Every `BrIf` successor has a **unique predecessor** (`preds[b].len() == 1`), providing a dedicated landing pad at block entry to drop values that were live-out of the `BrIf` block on the *other* arm but dead on *this* arm.
   - `BrIf` terminators carry **zero RC edge arguments**, so `BrIf` itself never needs conditional `dup`s before branching—those happen cleanly inside the trampoline's `Jump` terminator.

```mermaid
flowchart LR
    Before["bb0: br_if %c, bb_join(%x_rc), bb_other()"] -.->|"split_br_if_edges"| Split["bb0: br_if %c, bb_tramp(), bb_other()"]
    Split --> Tramp["bb_tramp: [edge drops / dups] jump bb_join(%x_rc)"]
    Tramp --> Join["bb_join(%p: Str)"]
```

### Backward Liveness & Exact Forward RC Insertion Algorithm

*Source: `insert_rc_in_function` — [rc.rs](../../../crates/bf-ir/src/rc.rs#L48-L355).*

```python
# insert_rc_in_function — rc.rs#L48-L355
def insert_rc_in_function(f: IrFunction, callee_modes: list[list[ParamMode]]) -> None:
    if not fn_has_any_rc_value(f):
        return

    val_types = collect_value_types(f)
    split_br_if_edges(f, val_types)
    val_types = collect_value_types(f)
    borrowed_params = {p.value for p in f.params if p.ty.is_rc() and p.mode == Borrowed}

    # Step 2: Backward RC liveness fixpoint (blocks traversed in reverse order)
    live_in, live_out = compute_rc_liveness(f, val_types)

    # Step 3: Rewrite every block with exact Dup / MarkShared / Drop / Weak* ops
    for b_idx, bb in enumerate(f.blocks):
        live_at_term = set(live_out[b_idx]) | {u for u in bb.terminator.used_values() if is_rc(u)}
        live_after_inst, live_after_entry = compute_per_inst_liveness(bb, live_at_term, val_types)

        new_insts = []

        # 3a. Branch-entry edge drops: values live-out of unique pred but dead in this branch
        if b_idx > 0 and len(preds[b_idx]) == 1:
            pred = preds[b_idx][0]
            for v in sorted(live_out[pred] - live_in[b_idx] - borrowed_params):
                new_insts.append(Drop(v, val_types[v]))

        # 3b. Unused owned block/function parameters (including bb0 unused owned params)
        for pv, pty in sorted(bb.params):
            if pty.is_rc() and pv not in borrowed_params and pv not in live_after_entry:
                new_insts.append(Drop(pv, pty))

        # 3c. Per-instruction pre-dups, MarkShared barrier, and post-drops
        for i_idx, inst in enumerate(bb.insts):
            live_after = live_after_inst[i_idx]
            rc_uses = [(u, m) for u, m in operand_uses_with_callee_modes(inst, callee_modes) if is_rc(u)]

            consumed = set()
            for k, (u, mode) in enumerate(rc_uses):
                if mode == Owned:
                    used_later_in_inst = any(v == u for v, _ in rc_uses[k + 1:])
                    needed_after = used_later_in_inst or (u in live_after) or (u in consumed)
                    if u in borrowed_params or needed_after:
                        new_insts.append(Dup(u, val_types[u]))
                    else:
                        consumed.add(u)  # exact last-use move (0 RC ops!)

            # Concurrency publication barrier: runs AFTER any pre-Dup of a live sender alias,
            # immediately BEFORE the transferring CtorCall(Concurrent(_)).
            if is_concurrent_ctor(inst) and rc_uses and rc_uses[-1][1] == Owned and inst.args[-1] == rc_uses[-1][0]:
                v = rc_uses[-1][0]
                new_insts.append(MarkShared(v, val_types[v]))

            defs = inst.defs()
            new_insts.append(inst)

            # Drop owned operands that were only borrowed here and are now dead,
            # plus any newly defined RC values that are never used.
            post_drops = set()
            for u, _ in rc_uses:
                if u not in borrowed_params and u not in live_after and u not in consumed:
                    post_drops.add(u)
            for d, dty in defs:
                if dty.is_rc() and d not in live_after:
                    post_drops.add(d)
            for v in sorted(post_drops):
                new_insts.append(Drop(v, val_types[v]))

        # 3d. Terminator handling
        match bb.terminator:
            case Jump(target, args):
                target_live_in = live_in[target]
                rc_args = [a for a in args if is_rc(a)]
                consumed = set()
                for k, a in enumerate(rc_args):
                    used_later = (a in rc_args[k + 1:]) or (a in target_live_in) or (a in consumed)
                    if a in borrowed_params or used_later:
                        new_insts.append(Dup(a, val_types[a]))
                    else:
                        consumed.add(a)
                for v in sorted(live_at_term - target_live_in - consumed - borrowed_params):
                    new_insts.append(Drop(v, val_types[v]))
            case Return(val, mut_outs):
                rc_rets = [r for r in ([val] if val is not None else []) + mut_outs if is_rc(r)]
                consumed = set()
                for k, r in enumerate(rc_rets):
                    if r in borrowed_params or (r in rc_rets[k + 1:]) or (r in consumed):
                        new_insts.append(Dup(r, val_types[r]))
                    else:
                        consumed.add(r)
            case BrIf | Unreachable:
                pass  # BrIf has no RC edge args due to split_br_if_edges

        # Step 4: Specialize Weak / Nullable(Weak) RC ops
        for inst in new_insts:
            if isinstance(inst, Dup) and is_weak_or_nullable_weak(inst.ty):
                replace_with(WeakDup(inst.val, inst.ty))
            elif isinstance(inst, Drop) and is_weak_or_nullable_weak(inst.ty):
                replace_with(WeakDrop(inst.val, inst.ty))

        bb.insts = new_insts
```

> [!IMPORTANT]
> **Why `MarkShared` Ordering Matters:** Suppose a thread sends `msg` while keeping a local alias of `msg` live after `send`. Because Step 3c emits `Dup(msg)` *before* `MarkShared(msg)` and *before* `CtorCall(Concurrent(Send))`, the fast biased increment happens first while still single-threaded, and then `MarkShared` marks the reachable graph shared-immutable (refcount becomes atomic/immutable) right before the message crosses threads. Furthermore, `verify.rs` relies on `MarkShared` sitting at `i_idx` directly before the transferring `CtorCall` at `i_idx + 1` when checking `bb.insts[i_idx + 2..]` for `E_ALIASED_HANDLE`.

> [!NOTE]
> **Deterministic Ordering:** Every multi-drop set (`edge_drops`, `unused_params`, `post_drops`, `term_drops`) is collected in a `BTreeSet<ValueId>` so drop order is strictly ascending by `ValueId`, guaranteeing reproducible IR dumps and golden tests.

---

## 3. Pass 3: FBIP (Functional But In-Place) Reuse Optimization (`fbip.rs`)

*Source: `optimize_fbip`, `optimize_fbip_in_fn` — [fbip.rs](../../../crates/bf-ir/src/fbip.rs#L17-L166).*

### Two-Phase Intra-Block Rewrite

Pass 3 runs independently on every basic block of every function in two phases:

#### Phase A: Observer-Safe `RawVal.write` Expansion

*Source: [fbip.rs](../../../crates/bf-ir/src/fbip.rs#L24-L60).*

`MutMethod(RawValWrite)` is intentionally kept intact through `borrow.rs` and `rc.rs` rather than being lowered directly to `Drop` + `AllocBox`. Why? Because a `RawVal[T]` heap cell may have live `Weak[RawVal[T]]` observers pointing at its sidecar entry:
- **Observer-preserving write (`observer_write: true`):** Only an explicit `RawVal.write` on *that exact receiver* is allowed to reuse the cell while keeping its weak observers alive.
- **General FBIP reuse (`observer_write: false`):** An unrelated `Drop` + `AllocBox` of the same `RawVal[T]` type must **never** inherit the dropped cell's weak observers—its sidecar must be invalidated if observed.

Phase A therefore expands every `(dst, new_recv) = mut_method @RawValWrite(receiver, val)` into three instructions using a fresh reuse token `%tok`:
```text
%tok      = drop_reuse_write %receiver, rawval<T>    ; observer_write = true
%new_recv = alloc_reuse %tok, rawval<T>(%val)
%dst      = const.unit
```

#### Phase B: Intra-Block `Drop` + `Alloc*` Pairing & Barrier Rules

*Source: [fbip.rs](../../../crates/bf-ir/src/fbip.rs#L61-L164).*

Phase B scans each block linearly with a stack of unpaired eligible drops `pending_drops: list[tuple[int, IrType]]`:

```python
# optimize_fbip_in_fn (Phase B) — fbip.rs#L61-L164
def pair_fbip_in_block(bb: IrBlock, next_val: int) -> int:
    pending_drops: list[tuple[int, IrType]] = []
    pairs: list[tuple[int, int, ValueId]] = []

    for i, inst in enumerate(bb.insts):
        match inst:
            # Eligible boxed heap types: RawVal[U], or boxed Record / Variant / Nominal
            case Drop(ty=t) if is_rawval(t) or (t.is_boxed() and isinstance(t, (Record, Variant, Nominal))):
                pending_drops.append((i, t))

            case AllocBox(elem_ty=e):
                target_ty = RawVal(e)
                # LIFO match (rposition): reuse the most recently dropped matching cell
                if (pos := rposition(pending_drops, lambda d: d[1] == target_ty)) is not None:
                    drop_idx, _ = pending_drops.pop(pos)
                    tok = ValueId(next_val); next_val += 1
                    pairs.append((drop_idx, i, tok))

            case AllocBoxedRecord(ty=t) | AllocBoxedVariant(ty=t):
                if (pos := rposition(pending_drops, lambda d: d[1] == t)) is not None:
                    drop_idx, _ = pending_drops.pop(pos)
                    tok = ValueId(next_val); next_val += 1
                    pairs.append((drop_idx, i, tok))

            # Barriers: clear pending_drops so no unconsumed token spans across them
            case Call() | CallIndirect() | CallIntrinsic() \
               | MarkShared() | ReplyNew() | CtorCall(op=CtorOp.Concurrent(_)) \
               | WeakNew() | WeakUpgrade() | DropReuse() \
               | RcRawSnapshot() | RcStatsDiff() | TestingExpectExit():
                pending_drops.clear()

    # Apply rewrites in place
    for drop_idx, alloc_idx, tok in pairs:
        bb.insts[drop_idx] = DropReuse(dst=tok, val=old.val, ty=old.ty, observer_write=False)
        bb.insts[alloc_idx] = rewrite_alloc_to_reuse(bb.insts[alloc_idx], tok)

    return next_val
```

> [!WARNING]
> **Why Barriers Flush `pending_drops`:** Carrying an unconsumed `DropReuse` token across a call, panic/exit trap, concurrency transfer, weak-reference operation, or `testing.rc_stats` snapshot could either leak a suspended heap cell on unwind or skew live allocation counters. Flushing `pending_drops` on all 12 barrier instruction kinds (including already-expanded `DropReuse` from Phase A) guarantees every reuse token has a short, exception-safe, verifier-checked intra-block lifetime.

---

## 4. End-to-End Walkthrough: Boxed Record Update Across All Four Passes

Consider updating field `a` on a 40-byte (`> 32B`, Perceus-boxed) record `BigRec = { a: i64, b: i64, c: i64, d: i64, e: i64 }` lowered via `HirExprKind::RecordUpdate` ([lower.rs](../../../crates/bf-ir/src/lower.rs#L1486-L1515)):

1. **`PreRc` (`lower.rs`):** `RecordUpdate` evaluates `99` first, reads fields `1..4` from `%v0`, then emits `AllocBoxedRecord`:
   ```text
   fn bump_a(owned %v0: {a: i64, b: i64, c: i64, d: i64, e: i64}) -> {...}:
     bb0(%v0: {...}):
       %v1 = const.i64 99
       %v2 = record_field.i64 %v0[1]
       %v3 = record_field.i64 %v0[2]
       %v4 = record_field.i64 %v0[3]
       %v5 = record_field.i64 %v0[4]
       %v6 = alloc_boxed_record {...}(%v1, %v2, %v3, %v4, %v5)
       return %v6
   ```
2. **`PostBorrow` (`borrow.rs`):** Because `bump_a` allocates `AllocBoxedRecord` of the exact same type as `%v0`, the reuse-owned heuristic keeps `%v0` as **`owned`** (rather than inferring `borrowed`).
3. **`PostRc` (`rc.rs`):** Backward liveness sees that `%v5 = record_field.i64 %v0[4]` is the **last use** of owned `%v0` (which was only borrowed by `record_field`). Step 3c inserts `drop %v0` immediately after `%v5`—right before `alloc_boxed_record`:
   ```text
       %v5 = record_field.i64 %v0[4]
       drop %v0, {...}
       %v6 = alloc_boxed_record {...}(%v1, %v2, %v3, %v4, %v5)
       return %v6
   ```
4. **`PostFbip` (`fbip.rs`):** With zero barriers between `drop %v0` and `alloc_boxed_record` of identical boxed type, Phase B fuses the pair into a linear reuse token `%v7`:
   ```text
       %v5 = record_field.i64 %v0[4]
       %v7 = drop_reuse %v0, {...}
       %v6 = alloc_reuse_record %v7, {...}(%v1, %v2, %v3, %v4, %v5)
       return %v6
   ```
5. **Verification (`verify.rs`):** `verify_rc_and_tokens` enters `bb0` with `owned = {%v0: 1}`, `live_tokens = {}`; `drop_reuse` decrements `%v0` to `0` and inserts `%v7` into `live_tokens`; `alloc_reuse_record` removes `%v7` and inserts `%v6: 1`; `return %v6` consumes `%v6`, leaving `owned = {}` and `live_tokens = {}` — **PASS**. At runtime, if `%v0->header == 1`, `bump_a` mutates the heap cell in-place with zero `mimalloc` allocations and increments `fbip_reuses`.
