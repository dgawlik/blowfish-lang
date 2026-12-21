# HIR-to-Perceus-IR Lowering (`lower.rs`)

## Executive Brief

`crates/bf-ir/src/lower.rs` translates concrete, monomorphized Typed HIR (`bf_hir::HirProgram`) into **`pre-rc` Perceus SSA block-parameter IR** (`IrModule`).

- **Inputs:** `&HirProgram` (monomorphized functions, `type_defs`, `rodata_consts`, `expect_exit_thunks`) and `LowerOptions { checked_overflow: bool }`.
- **Outputs:** A `PerceusPass::PreRc` `IrModule` with pruned, contiguously numbered basic blocks, deduplicated `string_table`/`bytes_table`, and zero PHI nodes.
- **Source File Covered:** [lower.rs](../../../crates/bf-ir/src/lower.rs) (5,674 lines).

> [!IMPORTANT]
> **Lowering Guarantees & Subtle Invariants**
> 1. **Strict Left-to-Right Evaluation:** Operands, call arguments, record updates, and nested index expressions in `Place` paths are always lowered left-to-right before any mutation or side effect.
> 2. **Zero-PHI SSA Construction:** Every `mut` local is tracked in `FnBuilder::env: HashMap<LocalId, ValueId>`. Divergent branches (`if`, `match`, `and`/`or`, `?.`, `??`) and loops thread modified outer locals through sorted block parameters.
> 3. **Safe Nested `Place` Mutation (`VecTake`/`VecRestore`):** Index expressions along a mutated place path are evaluated *before* splitting the root container so no early return/panic can fire while a `Vec` slot is temporarily moved out.
> 4. **FBIP-Friendly Construction Ordering:** `RecordUpdate` and `FieldAssign` read unmodified sibling fields from `base` *after* evaluating all updated values and *immediately before* `AllocBoxedRecord`, placing `Drop(base)` directly adjacent to `AllocBoxedRecord` for Stage 4 FBIP reuse.
> 5. **Overflow-Safe Inclusive Ranges & CoW Snapshot Loops:** `for i in a..=b` tests `i == end` before incrementing with `checked: false` (never trapping at `T::MAX`); `for x in vec/bytes` iterates an immutable SSA handle so mutations inside the loop trigger CoW on the binding while iteration sees the snapshot.

---

## 1. Program & Function Lowering Harness

*Source: `lower_program_pre_rc`, `lower_function`, `FnBuilder`, `prune_and_renumber_blocks` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L29-L338), [lower.rs](../../../crates/bf-ir/src/lower.rs#L5630-L5674).*

```python
@dataclass
class FnBuilder:
    next_val: int
    blocks: list[IrBlock]
    cur_bb: int
    terminated: bool
    env: dict[LocalId, ValueId]          # current SSA value for every in-scope local
    local_tys: dict[LocalId, IrType]
    mut_param_locals: list[LocalId]      # ordered list of `mut` params returned in `mut_outs`
    loops: list[LoopTarget]              # active loop stack for `break` / `continue`
    fn_ret_ty: IrType
    closure_env_val: Optional[ValueId]   # hidden bb0 param 0 (`ClosureEnv`) if `is_closure`
    capture_offsets: list[int]           # byte offsets from `compute_closure_env_layout`
    type_defs: list[IrTypeDef]
    fn_mut_param_tys: list[list[IrType]] # precomputed per-callee `mut` param types
    string_table: list[str]              # deduplicated via `string_intern`
    bytes_table: list[bytes]             # deduplicated via `bytes_intern`
    opts: LowerOptions
```

**Module-Level Setup (`lower_program_pre_rc`, [lower.rs](../../../crates/bf-ir/src/lower.rs#L29-L101)):**
1. Lowers `hir.type_defs` via `lower_type_def` and `hir.rodata_consts` into `const_table`.
2. Precomputes `fn_mut_param_tys` for every function in `hir.functions` so `HirExprKind::Call` sites know how many fresh `mut_outs` SSA values to allocate regardless of declaration order.
3. Lowers every function in `hir.functions`, then appends all `hir.expect_exit_thunks` into `functions` and records their indices in `expect_exit_thunks`.

**Function Entry & Closure Parameter ABI (`lower_function`, [lower.rs](../../../crates/bf-ir/src/lower.rs#L239-L338)):**
- If `f.is_closure`, prepends a hidden `IrParam { value: %v0, mode: Borrowed, is_mut: false, ty: ClosureEnv }` to `bb0` and shifts `mut_param_indices` by `param_offset = 1`.
- All RC user parameters start as `ParamMode::Owned` in `pre-rc` (later refined by `borrow::infer_borrows`); non-RC scalar parameters start as `ParamMode::Borrowed`.
- After lowering `f.body`, if `!builder.terminated`, emits `Return { val: None if Unit else body_val, mut_outs: current_mut_outs() }`.
- Finally runs **`prune_and_renumber_blocks`** ([lower.rs](../../../crates/bf-ir/src/lower.rs#L5630-L5674)): DFS from `bb0` drops unreachable blocks (such as unused `LetPat` failure blocks or dead fallthroughs after exhaustive `match`) and remaps `BlockId`s contiguously (`0..kept.len()`).

---

## 2. Zero-PHI SSA Threading for Mutable Locals & Loops

### Branch Merging (`merge_two_branches` & `merge_multi_branches`)

*Source: `merge_multi_branches`, `merge_two_branches`, `diff_mutated_locals` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L3989-L4119), [lower.rs](../../../crates/bf-ir/src/lower.rs#L5342-L5356).*

Whenever control flow forks (`If`, `OptChain`, `Coalesce`, `Match*`, short-circuit `And`/`Or`):
1. Snapshot `env_before = self.env.clone()`.
2. Lower each branch starting from `env_before`, collecting surviving `(end_bb, val_opt, env_exit)` tuples (diverging branches that already `return`/`break`/`continue`/`panic` are omitted).
3. Merge rules:
   - **0 surviving exits:** sets `self.terminated = true` and returns `None` (`Never`).
   - **1 surviving exit** (`merge_two_branches` fast path): resumes directly in the surviving `bb_idx` without creating a redundant merge block, updating only pre-existing outer locals in `env_before`.
   - **2+ surviving exits:** computes `mutated` = sorted `LocalId`s present in `env_before` whose `ValueId` changed on *any* surviving branch. Allocates `merge_bb` with block parameters `[res_param (if result_ty.has_runtime_repr()), *mutated_params]`, patches every surviving branch terminator to `Jump { target: merge_bb, args }`, and updates `self.env` at `merge_bb`.

**Short-Circuit `And` / `Or` (`lower_short_circuit`, [lower.rs](../../../crates/bf-ir/src/lower.rs#L3796-L3867)):**
Branches via `BrIf` to `rhs_bb` or `short_bb` (which emits `ConstBool(!is_and)`), then diffs `rhs_env` against `env_before` so mutations performed inside `rhs` (e.g., `cond and step(mut x)`) are properly threaded through `merge_bb`.

### Loop Pre-Scan & `LoopTarget` Stack

*Source: `While`, `WhileLet`, `Loop`, `Break`, `Continue`, `collect_assigned_in_block` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L656-L788), [lower.rs](../../../crates/bf-ir/src/lower.rs#L2263-L2370), [lower.rs](../../../crates/bf-ir/src/lower.rs#L5395-L5628).*

Before emitting a loop header, `lower.rs` performs a syntactic pre-scan (`collect_assigned_in_block` / `collect_assigned_in_expr`) collecting every `LocalId` assigned via `Assign`, `FieldAssign`, `IndexAssign`, `MutMethodCall`, `Call(mut_local)`, or `CallIndirect(mut_local)`, then filters to locals already in `self.env` (outer locals). Those locals become block parameters on both `header_bb` and `exit_bb` (and `step_bb` for `for` loops).

```python
@dataclass
class LoopTarget:
    continue_bb: BlockId          # header_bb for while/loop; step_bb for for-loops!
    break_bb: BlockId             # exit_bb
    mutated_locals: list[LocalId] # threaded in exact order to continue_bb & break_bb
    result_ty: IrType             # non-Unit for value-producing `loop { break expr }`
    exit_reached: bool            # tracks whether `exit_bb` is reachable (for `loop`)
```

- `Loop` initializes `exit_reached = false`; only a `Break` flips it to `true`. If no `break` is lowered, the loop diverges cleanly (`self.terminated = true`, returning `None`).
- `WhileLet` snapshots `env_after_scrut` *after* lowering the scrutinee (in case the scrutinee expression mutates an outer local) so `fail_bb` forwards `env_after_scrut` to `exit_bb`.

### Overflow-Safe Inclusive `for i in start..=end` (`lower_for_range_vals`)

*Source: `lower_for_range_vals` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L844-L1034).*

To guarantee that `for i in 0u8..=255u8` executes `255` without overflowing on `255 + 1`, and that `continue` still advances `i` and preserves mutated locals, `lower_for_range_vals` builds a 4-block CFG with a dedicated `step_bb`:

```mermaid
flowchart TD
    Pre["Preheader: br_if (start <= end)"] -->|"true (start, muts...)"| Hdr["header_bb(i_cur, muts...)"]
    Pre -->|"false (muts...)"| Exit["exit_bb(muts...)"]
    Hdr -->|"body fallthrough / continue (muts...)"| Step["step_bb(muts...)"]
    Step -->|"br_if (i_cur == end) == true"| Exit
    Step -->|"false"| Inc["inc_bb: i_next = add (unchecked) i_cur, 1"]
    Inc -->|"jump (i_next, muts...)"| Hdr
```

- For half-open `start..end`, preheader jumps unconditionally to `header_bb`, which tests `i_cur < end` before entering `body_bb`; `step_bb` adds `1` (`checked: false`) unconditionally and jumps back to `header_bb`.
- For inclusive `start..=end`, `header_bb` *is* the body block (guarded by the preheader `start <= end` check), and `step_bb` checks `i_cur == end` **before** entering `inc_bb` to compute `i_cur + 1` (`checked: false`).

### CoW Snapshot Collection Loops (`lower_for_collection_snapshot`)

*Source: `lower_for_collection_snapshot` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L1039-L1185).*

For `for item in coll` (`Vec[T]`, `Bytes`, or `[T; N]`):
- Evaluates `snap_v = lower_expr(iter)` **once** before the loop, computes `len_v` (`VecLen`, `BytesLen`, or constant `N`), and threads `(idx_cur: usize, mutated_locals...)` through `header_bb`.
- Inside `body_bb`, emits `IndexRead(snap_v, idx_cur)`. Because `snap_v` stays live in the loop while the loop body may mutate the original `LocalId` bound to the collection, Perceus RC automatically `dup`s the handle on entry so any mutation triggers Copy-on-Write while the loop continues iterating the immutable snapshot.

---

## 3. Nested `Place` CoW Path Updates (`VecTake`/`VecRestore`) & FBIP Ordering

### Problem: Mutating Deeply Nested Mutable Places Without Extra CoW Clones

When Blowfish lowers `a.b[i].c.push(x)`, `f(mut a[i].b)`, or `a[i].b = v`, the target element sits inside one or more immutable/CoW containers (`Record`, `Tuple`, `Vec`, `Map`, `Array`). If a `Vec` element were read via `IndexRead` (which borrows and `dup`s the element to RC=2), mutating that nested element would always see `header == 2` and force an unnecessary CoW clone!

### Solution: `projections` $\rightarrow$ `split_place` $\rightarrow$ `restore_place`

*Source: `Projection`, `Parent`, `projections`, `split_place`, `restore_place` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L204-L215), [lower.rs](../../../crates/bf-ir/src/lower.rs#L2591-L2743).*

```python
# projections -> split_place -> restore_place — lower.rs#L2591-L2743
def lower_mut_place_operation(root_local, place_expr, other_args, op):
    # 1. Evaluate ALL index expressions along `place_expr` left-to-right BEFORE splitting!
    #    Invariant: no panic/early-return can happen while a Vec slot is moved out.
    steps: list[Projection] = projections(place_expr)

    # 2. Evaluate remaining call arguments left-to-right.
    arg_vals = [lower_expr(a) for a in other_args]

    # 3. Split owned root container down to the target leaf.
    leaf, parents = split_place(env[root_local], steps)
    #   - Projection.Field(ty, idx): reads every sibling field into `parts`, pushes Parent.Product
    #   - Projection.Index(Vec(T), i): emits `MutMethod(VecTake)` -> moves slot out (preserving RC=1!)
    #                                  pushes Parent.Index(new_vec, Vec(T), i, ...)
    #   - Projection.Index(other, i):  emits `IndexRead`, pushes Parent.Index(coll, other, i, ...)

    # 4. Perform the leaf mutation (`MutMethod`, `Call`, `CallIndirect`, or `rebuild_field_path`).
    updated_leaf = op(leaf, arg_vals)

    # 5. Walk `parents` in reverse order to rebuild the root value.
    new_root = restore_place(updated_leaf, parents)
    #   - Parent.Product(ty, idx, fields): overwrites fields[idx] = updated_leaf, emits MakeTuple / record ctor
    #   - Parent.Index(Vec(T), ...):       emits `MutMethod(VecRestore)` putting updated_leaf back in slot
    #   - Parent.Index(other, ...):        emits `IndexWrite`
    env[root_local] = new_root
```

**Four Call Sites Sharing This Mechanism:**
1. **`HirStmt::FieldAssign`** ([lower.rs](../../../crates/bf-ir/src/lower.rs#L566-L632)): Evaluates all index expressions in `path` and the RHS `value` first, then finds `split = path.rposition(Index).unwrap_or(0)`. Everything up to `split` uses `split_place` / `restore_place` (`VecTake`/`VecRestore`), while the pure record/tuple suffix `&path[split..]` uses `rebuild_field_path` to preserve optimal FBIP constructor ordering!
2. **`HirExprKind::MutMethodCall`** ([lower.rs](../../../crates/bf-ir/src/lower.rs#L1896-L1933)): Splits `place`, runs `IrInst::MutMethod`, and restores into `env[target_id]`.
3. **`HirExprKind::Call`** ([lower.rs](../../../crates/bf-ir/src/lower.rs#L2149-L2198)): Collects projections for all `mut_local` arguments left-to-right alongside value args, splits every `mut` place, emits `Call { mut_outs }`, and restores each `mut_out` back into its root local.
4. **`HirExprKind::CallIndirect`** ([lower.rs](../../../crates/bf-ir/src/lower.rs#L1593-L1670)):
   - **Dynamic dispatch `mut self` (`mut_local = Some(id), slot = Some(idx)`):** Splits receiver place, calls vtable slot returning a 2-tuple `(ret_ty, callee_ty)`, extracts slot 1 to `restore_place` into `env[id]`, and returns slot 0.
   - **Closure `fn(mut x)` (`mut_local = Some(id), slot = None`):** Splits arg 0's place, emits `CallIndirect { mut_out: Some((v, ty)) }`, and restores `v` into `env[id]`.

### FBIP-Friendly `RecordUpdate` & Direct ADT Fast-Paths

- **`RecordUpdate` ([lower.rs](../../../crates/bf-ir/src/lower.rs#L1486-L1515)) and `rebuild_field_path` ([lower.rs](../../../crates/bf-ir/src/lower.rs#L2747-L2883)):** Evaluates `base`, then evaluates all update expressions (which might contain calls or barriers!) **before** emitting any `RecordField` loads for unmodified sibling fields. Those `RecordField` loads land immediately before `AllocBoxedRecord`, making `base`'s last use directly precede `AllocBoxedRecord`. Pass 2 (`rc.rs`) therefore places `Drop(base)` right before `AllocBoxedRecord`, and Pass 3 (`fbip.rs`) fuses them into `DropReuse` + `AllocReuseRecord` with zero allocations.
- **Direct Nominal ADT Construction & Matching Fast-Paths:**
  - `WrapNominal(MakeVariant { tag, payloads })` on a nominal ADT ([lower.rs](../../../crates/bf-ir/src/lower.rs#L1680-L1694)) lowers directly to `AllocBoxedVariant` / `MakeVariant` of the nominal type, skipping an intermediate structural variant + `WrapNominal`.
  - `HirPatternKind::NominalWrap(Tag { .. })` on a nominal ADT ([lower.rs](../../../crates/bf-ir/src/lower.rs#L3457-L3466)) matches tags and extracts payloads directly off the nominal ADT handle without emitting `UnwrapNominal`, keeping the ADT node eligible for in-place FBIP reuse in recursive functions (like tree/list transforms).

---

## 4. Pattern Matching CFG Compilation & Variant Row Coercions

*Source: `lower_match_general`, `lower_pattern`, `lower_widen_variant`, `lower_narrow_variant` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L2388-L2587), [lower.rs](../../../crates/bf-ir/src/lower.rs#L3169-L3615).*

### General `match` & Guard-Mutation Trampoline

`lower_match_general` ([lower.rs](../../../crates/bf-ir/src/lower.rs#L3169-L3253)) iterates over arms sequentially, threading `env_cur` across arms so side effects from a failing guard remain visible to subsequent arms:

```python
# lower_match_general — lower.rs#L3169-L3253
env_cur = dict(env_orig)
for arm in arms:
    guard_muts = [id for id in assigned_in(arm.guard) if id in env_cur] if arm.guard else []
    next_arm_bb = new_block()
    next_arm_params = [add_block_param(next_arm_bb, local_tys[id]) for id in guard_muts]

    # If the guard can mutate outer locals, pattern mismatch must NOT see post-guard values!
    # Route pattern failure via a trampoline that passes pre-guard `env_cur` values.
    pat_fail_bb = next_arm_bb if not guard_muts else new_block()

    env = dict(env_cur)
    lower_pattern(arm.pattern, scrut_v, scrut_ty, fail_bb=pat_fail_bb)

    if not terminated:
        if arm.guard:
            gv = lower_expr(arm.guard)
            if not terminated:
                body_bb = new_block()
                terminate(BrIf(gv, body_bb, [], next_arm_bb, [env[id] for id in guard_muts]))
                switch_to(body_bb)
        if not terminated:
            exits.append((cur_bb, lower_expr(arm.body), dict(env)))

    if guard_muts:
        switch_to(pat_fail_bb)
        terminate(Jump(next_arm_bb, [env_cur[id] for id in guard_muts]))

    switch_to(next_arm_bb)
    for id, pv in zip(guard_muts, next_arm_params):
        env_cur[id] = pv
    env = dict(env_cur)

terminate(Unreachable)  # Maranget exhaustiveness already proven in Stage 3
return merge_multi_branches(env_orig, exits, result_ty)
```

### `lower_pattern` Highlights ([lower.rs](../../../crates/bf-ir/src/lower.rs#L3257-L3615))

- **Literals (`Bool`, `Int`, `Uint`, `Float`, `Char`, `Str`):** Emits `Const*` + `Cmp(Eq)` + `BrIf(ok_bb, fail_bb)` (`BoolLit(false)` uses `Unary(Not)`).
- **Nullables (`NullLit`, `Some(p)`):** Emits `NullableIsSome`; `Some` unwraps via `NullableUnwrap` in `ok_bb` and recurses.
- **Tags (`Tag { tag, args }`):** Handles both `CheckedOverflow` (`CheckedIsOk`/`CheckedUnwrap`) and `Variant`/`Nominal Adt` (`VariantTag` == `tag_idx`, then `VariantPayload` per payload).
- **Records (`Record { fields }`):**
  - Present field (`Some(idx)`): loads `RecordField`. If the pattern expects `Nullable(T)` against a non-nullable concrete field `T` (from row-polymorphic optional field matching), wraps it with `MakeSome`.
  - Omitted optional field (`None`): synthesizes `ConstNull` and matches the sub-pattern against it.
- **Arrays (`Array { elems, rest }`):** Loads prefix elements via `ArrayElem`. For `..rest`, emits `ArraySlice` when `rest_ty.is_boxed() || rest_len > 4`, otherwise unrolls `ArrayElem` + `MakeArray`.
- **Or-Patterns (`Or(alts)`):** Collects deterministic binding list via `collect_pattern_bindings(&alts[0])`, creates `or_ok_bb` parameterized by those bindings, chains each alternative's `alt_fail` to the next alternative (last uses outer `fail_bb`), and jumps matched alternatives into `or_ok_bb`.
- **Open-Variant Row Narrowing (`Binding { narrow_to: Some(nt) }`):** Calls `lower_narrow_variant` to remap tag discriminants from the wider scrutinee `Variant` into the narrower residual `Variant` type.

### Variant Row Widening & Narrowing

- **`lower_widen_variant`** ([lower.rs](../../../crates/bf-ir/src/lower.rs#L2388-L2507)): Converts `CheckedOverflow(T)` or a narrower `Variant` into a superset `Variant` by switching on source tags (`CheckedIsOk` or `VariantTag`), extracting payloads, constructing the target tag at its canonical destination `BTreeMap` index, and merging into `merge_bb`.
- **`lower_narrow_variant`** ([lower.rs](../../../crates/bf-ir/src/lower.rs#L2511-L2587)): Mirror operation for residual bindings after earlier match arms eliminated excluded tags; switches only over `dst_arms` using their source tag indices, with `Unreachable` fallthrough.

---

## 5. Nullables, `?` Propagation, Collections, Concurrency & Testing

### `OptChain` (`?.`), `Coalesce` (`??`), and `Try` (`?`)

- **`OptChain` ([lower.rs](../../../crates/bf-ir/src/lower.rs#L1308-L1379)):** Tests `NullableIsSome`; in `some_bb`, binds `NullableUnwrap` to `bind_id`, evaluates `some_expr`, and wraps with `MakeSome` **only if** `some_expr`'s IR type is not already `Nullable` (automatic flattening); in `null_bb`, emits `ConstNull`.
- **`Coalesce` ([lower.rs](../../../crates/bf-ir/src/lower.rs#L1380-L1443)):** Tests `NullableIsSome`; in `some_bb`, unwraps (re-wrapping with `MakeSome` only if the overall result type is `Nullable`, e.g., `a ?? b` where `b: T?`); in `null_bb`, evaluates `rhs`.
- **`Try` (`lower_try_expr`, [lower.rs](../../../crates/bf-ir/src/lower.rs#L2887-L3045)):**
  - For `CheckedOverflow`: branches on `CheckedIsOk`, returning `#Overflow` (or raw `CheckedOverflow`) + `current_mut_outs()` on `err_bb`, and `CheckedUnwrap` on `ok_bb`.
  - For open `[#Ok(T) | ..r]` variants: checks `VariantTag == ok_idx`. On `err_bb`, if `src_ty == ret_ty` returns `scrut_v` directly; otherwise dispatches each non-`Ok` tag to remap into `ret_ty` and returns early with `current_mut_outs()`. On `ok_bb`, emits `VariantPayload` whenever `!matches!(ok_ty, IrType::Unit | IrType::Never)` (preserving zero-sized product projections for static type integrity).

### Higher-Order Collection Combinators (`.map`, `.filter`, `.fold`)

*Source: `lower_collection_map`, `lower_collection_filter`, `lower_collection_fold` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L4141-L5340).*

All three combinators lower directly into inline SSA loops invoking the callback via `CallIndirect`:
- **`[T; N].map(f) -> [U; N]`:** Empty array returns `MakeArray([])`. For `N >= 1`, evaluates `m0 = f(arr[0])` first; if `N == 1` returns `MakeArray([m0])`; otherwise seeds the output array via `MakeArrayRepeat(m0, N)` (avoiding uninitialized memory!) and loops `i = 1..N` updating slots with `IndexWrite`.
- **`Vec[T].map(f)` / `Bytes.map(f)`:** Pre-allocates the output `Vec[U]` via `CtorCall(VecWithCapacity, [len])` and pushes each mapped element via `MutMethod(VecPush)`.
- **Bounded `Range` combinators:** Mirror `lower_for_range_vals`—using the overflow-safe `start <= end` pre-check and `cur == end` post-check for `RangeKind::Inclusive`.

### Concurrency, Weak References, `RawVal` & Testing Lowering

*Source: `CtorCall`, `MethodCall`, `Testing*` — [lower.rs](../../../crates/bf-ir/src/lower.rs#L1796-L2020).*

- **`Ask` / `AskTimeout` Desugaring** ([lower.rs](../../../crates/bf-ir/src/lower.rs#L1805-L1838)): Pops the message-builder closure `(Reply[R]) -> Msg` from `args`, emits `ReplyNew { dst: reply, waiter, worker: args[0] }`, calls the builder via `CallIndirect(reply) -> msg`, and appends `[waiter, msg]` to `CtorCall(Ask | AskTimeout)` so `msg` is the final `Owned` transferred operand (triggering `MarkShared` in `rc.rs`).
- **Weak Handles:** `CtorOp::WeakNew` $\rightarrow$ `IrInst::WeakNew`; `ReadMethodOp::WeakIsAlive` $\rightarrow$ `IrInst::WeakIsAlive`; `ReadMethodOp::WeakUpgrade` $\rightarrow$ `IrInst::WeakUpgrade`.
- **`RawVal.alloc(v)`:** Lowers to first-class `IrInst::AllocBox` (not `CtorCall`) so Pass 3 FBIP can pair `Drop` + `AllocBox` into `DropReuse` + `AllocReuse`. (`RawVal.write` stays `MutMethod(RawValWrite)` through `rc.rs` and is expanded in `fbip.rs`.)
- **`std::testing` RC Accounting:** `TestingRcStats` and `TestingAssertNoLeaks` bracket `lower_block(body)` with two `RcRawSnapshot` instructions, feed them into `RcStatsDiff(before, after)`, and (for `AssertNoLeaks`) emit `TestingCheckNoLeaks(stats)`. Field reads on `IrType::RcStats` lower to `StructField` indices `0..5` (`allocs`, `frees`, `live_bytes`, `fbip_reuses`, `sidecars_alloc`, `sidecars_freed`).
