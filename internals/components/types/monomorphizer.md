# Stage 3 Monomorphizer (`bf-types::mono`)

## Executive Brief

`crates/bf-types/src/mono.rs` transforms Stage 2 polymorphic `TypedBlock`s, HM type schemes, row-polymorphic records/variants, deferred interface `Dispatch` nodes, `dyn` coercions, and `std::meta` reflection calls into a completely concrete Stage 3 `HirProgram`.

- **Responsibility:**
  - Specialize generic, row-polymorphic, and const-generic functions on demand via a memoized worklist.
  - Intern generic and recursive nominal types (`intern_nominal`) using tie-the-knot placeholders so cycles terminate in $O(1)$.
  - Guard against polymorphic recursion and exponential type blowup (`MAX_MONO_DEPTH`, `MAX_TYPE_NODES`, `MAX_TYPE_DEPTH` -> `E_POLY_RECURSION`).
  - Propagate concrete post-monomorphization effects across the specialized call graph and verify pure/interface/explicit effect ceilings.
  - Synthesize pinned closure-ABI adapters for first-class named functions (`FnValue`) and `dyn` vtables (including two-phase `mut self` reboxing adapters).
  - Deterministically reorder and remap all `FnId`s, materialize `testing.expect_exit` thunks, validate `main`, and invoke `bf_hir::finalize_program_layouts`.
- **Critical Invariants:**
  1. **Deterministic single-instance naming:** The first specialization (`spec_num == 0`) keeps its exact original name; additional specializations are suffixed `{name}$mono{k}`. Monomorphic functions keep declaration order and exact names.
  2. **Tie-the-knot nominal interning:** `intern_nominal` inserts into `nominal_cache` and pushes a placeholder `HirTypeDef` *before* finalizing fields/arms, preventing infinite recursion on `List[T]`/`TreeNode[T]`; `bf_hir::finalize_program_layouts` subsequently patches all placeholder `HirNominalRef`s.
  3. **Post-mono effect soundness:** Deferred interface `Dispatch`, reflection visitors, and spawned closures can introduce effects unknown during Stage 2; the post-mono fixed-point pass closes all `edges` before `FnId` remapping and enforces pure/ceiling constraints.
  4. **Lazy private reflection visitors:** Non-root private functions inside `reflection_modules` are NOT eagerly seeded, preventing dead code emission when only a subset of visitors is invoked.
  5. **Mutable `dyn` snapshot safety:** `mut self` vtable adapters return `(result, reboxed_dyn_object)` rather than mutating the shared environment box in place, preserving outstanding CoW snapshots.

---

## 1. Core Data Structures & Safety Budgets

`MonoRecordRow`, `MonoSubst`, `MonoFnKey`, `Monomorphizer` — [mono.rs](../../../crates/bf-types/src/mono.rs#L27-L122)

```python
MAX_MONO_DEPTH = 64       # Call-chain specialization depth cap
MAX_TYPE_NODES = 1024     # Total concrete HirType AST nodes allowed per type_var arg
MAX_TYPE_DEPTH = 256      # Max nesting depth per type_var arg (independent of call depth)

class MonoRecordRow(Enum):
    Nominal(ref: HirNominalRef)              # Bound to a non-opaque nominal record
    Fields(fields: dict[str, HirType])       # Bound to structural anonymous fields

@dataclass
class MonoSubst:
    type_vars: dict[VarId, HirType]
    const_vars: dict[VarId, int]
    record_rows: dict[VarId, MonoRecordRow]
    variant_rows: dict[VarId, dict[str, list[HirType]]]

@dataclass
class Monomorphizer:
    type_defs: list[HirTypeDef]
    nominal_cache: dict[tuple[NominalDefId, tuple[HirType, ...], tuple[int, ...]], HirNominalId]
    fn_cache: dict[MonoFnKey, tuple[FnId, str]]
    spec_counts: list[int]                   # Specializations emitted per original fn idx
    out_fns: list[HirFunction | None]        # Indexed by provisional FnId
    orig_to_out_ids: list[list[FnId]]        # Original fn idx -> ordered specialized FnIds
    fn_value_adapters: dict[FnId, FnId]      # target_fn -> __fn_adapter_{id}
    dyn_adapters: dict[tuple[FnId, HirType, HirType], FnId]
    builtin_adapters: dict[tuple[str, HirType], FnId]
    adapter_out_ids: list[FnId]              # Placed after user fns during deterministic reorder
    worklist: list[PendingMono]
    next_synth_local: int = 100_000          # Disjoint from Stage 2 LocalIds
    descriptors: list[HirConstEntry]         # Post-mono .rodata $meta{id} entries
    reflection_origins: dict[FnId, Span]     # Preserves user call-site Span across nested visitors
    edges: list[tuple[FnId, FnId]]           # Specialized call graph for post-mono effect closure
```

---

## 2. Six-Phase Monomorphization Pipeline (`Monomorphizer::run`)

`Monomorphizer::run` — [mono.rs](../../../crates/bf-types/src/mono.rs#L125-L391)

```mermaid
flowchart TD
    P0["Phase 0: Finalize Stage 2 .rodata consts\nRecord const_count offset"] --> P1["Phase 1: Seed non-polymorphic, non-closure fns\n(skip lazy private fns in reflection_modules)"]
    P1 --> P2["Phase 2: Drain worklist\nspecialize_function() -> out_fns[fn_id]"]
    P2 --> P25["Phase 2.5: Post-mono effect fixed-point over edges\nVerify pure / interface ceiling / fn effect_ceiling"]
    P25 --> P3["Phase 3: Deterministic FnId reorder\n(orig_to_out_ids ++ adapter_out_ids)\nremap_fn_ids_in_block()"]
    P3 --> P4["Phase 4: Materialize testing.expect_exit thunks\nDrain newly triggered worklist & adapters"]
    P4 --> P5["Phase 5: Validate main signature\n(0 params or args: Vec[Str]; Unit/Never/i32/i64/#Ok(()))"]
    P5 --> P6["Phase 6: Append post-mono descriptors to rodata_consts\nbf_hir::finalize_program_layouts(&mut program)"]
```

### Worklist Specialization & Polymorphic Recursion Guard

`Monomorphizer::enqueue_specialization`, `within_type_budget` — [mono.rs](../../../crates/bf-types/src/mono.rs#L413-L460), [mono.rs](../../../crates/bf-types/src/mono.rs#L3440-L3463)

```python
def enqueue_specialization(orig_idx: int, subst: MonoSubst, depth: int) -> FnId:
    key = MonoFnKey(orig_idx, subst)
    if key in fn_cache:
        return fn_cache[key][0]

    # Guard against BOTH deep call chains AND exponential type growth (e.g. Box[Box[...]])
    oversized = any(
        not within_type_budget(ty, MAX_TYPE_DEPTH, remaining=MAX_TYPE_NODES)
        for ty in subst.type_vars.values()
    )
    if depth > MAX_MONO_DEPTH or oversized:
        diags.error("E_POLY_RECURSION", f"monomorphization {'type size' if oversized else 'depth'} limit exceeded")
        if orig_to_out_ids[orig_idx]:
            return orig_to_out_ids[orig_idx][0]  # Recover without cascading panics

    spec_num = spec_counts[orig_idx]
    spec_counts[orig_idx] += 1
    name = base_name if spec_num == 0 else f"{base_name}$mono{spec_num}"

    fn_id = FnId(len(out_fns))
    out_fns.append(None)
    orig_to_out_ids[orig_idx].append(fn_id)
    fn_cache[key] = (fn_id, name)
    worklist.append(PendingMono(orig_idx, fn_id, name, subst, depth))
    return fn_id
```

### Per-Function Specialization Checks (`specialize_function`)

`Monomorphizer::specialize_function` — [mono.rs](../../../crates/bf-types/src/mono.rs#L776-L870)

Before specializing a function's body, `specialize_function`:
1. Sets `self.active = task.fn_id`, `self.active_idx = task.orig_idx`, and `self.tc.cur_module_id = sig.module_id`.
2. **Generic interface bound check:** Evaluates every transitive bound in `tc.interfaces.bounds[orig_idx]` under `task.subst` and verifies `select_impl` or `builtin_bound` succeeds (else `E_UNSATISFIED_BOUND`).
3. **Deferred const generic equations:** Evaluates all `tc.subst.deferred_const_eqs` under `task.subst.const_vars`; any inequality raises `E_TYPE_MISMATCH`.
4. Finalizes `params`, `capture_tys`, `ret_ty`, specializes `body`, and computes `is_test` (`root_module && !is_closure && assoc_type.is_none() && name.starts_with("test_") && params.is_empty()`).

---

## 3. Recursive Nominal Tie-the-Knot Interning (`intern_nominal`)

`Monomorphizer::intern_nominal` — [mono.rs](../../../crates/bf-types/src/mono.rs#L875-L989)

```python
def intern_nominal(def_id: NominalDefId, concrete_args: list[HirType],
                   concrete_const_args: list[int], span: Span) -> HirNominalRef:
    key = (def_id, tuple(concrete_args), tuple(concrete_const_args))
    if key in nominal_cache:
        return type_defs[nominal_cache[key]].as_ref()

    new_id = HirNominalId(len(type_defs))
    nominal_cache[key] = new_id   # 1. Memoize BEFORE recursing into fields/arms!

    # 2. Push provisional placeholder HirTypeDef (tie-the-knot)
    type_defs.append(HirTypeDef(
        id=new_id, repr_c=tc.repr_c(def_id), name=format_generic_name(def_id, concrete_args, concrete_const_args),
        size=8, align=8, kind=Newtype(Unit), ...
    ))

    # 3. Build local substitution for the nominal's own type/const params and finalize body
    nom_subst = bind_nominal_params(def_id, concrete_args, concrete_const_args)
    match nominal_defs[def_id].body:
        case Record(fields):
            # Optional fields wrap as HirType::nullable(fty)
            kind = Record([HirRecordField(name, nullable_if_opt(finalize_ty(rf.ty, nom_subst)), offset=0) ...])
        case Adt(arms):
            kind = Adt({tag: [finalize_ty(p, nom_subst) for p in ps] for tag, ps in arms})
        case Newtype(inner):
            kind = Newtype(finalize_ty(inner, nom_subst))

    type_defs[new_id].kind = kind
    return type_defs[new_id].as_ref()  # Exact layout flags patched later by finalize_program_layouts()
```

---

## 4. Row Polymorphism, Optional Fields & Intra-SCC Recursion

### Record & Variant Row Resolution

- **Nominal preservation (`finalize_ty` for `Ty::Record`, [mono.rs](../../../crates/bf-types/src/mono.rs#L1173-L1220)):** When an open record `{ host: Str | r }` instantiates `r` to `MonoRecordRow::Nominal(nref)`, if the open record introduces **no new non-optional fields** outside the nominal's fields, `finalize_ty` returns `HirType::Nominal(nref)` directly rather than degrading it to a structural `HirType::Record`. If it *does* extend the nominal with a new field (e.g. `{ ..cfg, tag: "v1" }`), it produces a structural `HirType::Record` containing the merged fields.
- **Variant narrowing links (`resolve_mono_variant_row`, [mono.rs](../../../crates/bf-types/src/mono.rs#L1052-L1086)):** Follows `tc.subst.variant_narrow_links` recursively, resolving the parent variant row and subtracting `excluded` tags so match-arm narrowing lowers to exact reduced variants.
- **Optional record fields:**
  - `MakeRecord` ([mono.rs](../../../crates/bf-types/src/mono.rs#L1868-L1893)): Emits fields in canonical layout order, filling omitted optional fields with `NullLit`.
  - `FieldAccess` ([mono.rs](../../../crates/bf-types/src/mono.rs#L2439-L2481)): When a row-polymorphic function reads `r.port` on a concrete record that omits optional `port`, lowers directly to `NullLit` (wrapping non-local receivers in a block statement to preserve evaluation side effects).
  - `FieldAssign` ([mono.rs](../../../crates/bf-types/src/mono.rs#L1562-L1579)): Mutating an omitted optional field emits `E_MUT_ABSENT_OPTIONAL_FIELD`.
  - `RecordUpdate` ([mono.rs](../../../crates/bf-types/src/mono.rs#L1894-L1977)): Preserves `HirExprKind::RecordUpdate` when `h_base.ty == own_ty` (enabling Stage 4 FBIP reuse); otherwise evaluates `base` once into `let __rec_base = ...` and constructs a fresh `MakeRecord`.
- **Post-mono `Weak[T]` & polymorphic operator validation:**
  - `Ty::Weak(inner)` ([mono.rs](../../../crates/bf-types/src/mono.rs#L1119-L1141)) validates that the concrete target is a heap-backed type (`Thread`, `Str`, `Bytes`, `RawVal`, `Vec`, `Map`, `Dyn`), else `E_WEAK_TARGET`.
  - `Binary` ([mono.rs](../../../crates/bf-types/src/mono.rs#L2643-L2678)) lowers polymorphic `+` on `Str` to `StrConcat` and validates `<`/`<=`/`>`/`>=` operands are numeric, `Char`, or `Str`.

### Intra-SCC Polymorphic Calls & Reflection Spans

- **Intra-SCC recursion without `CallInst` ([mono.rs](../../../crates/bf-types/src/mono.rs#L2848-L2877)):** When a polymorphic function calls itself or an SCC sibling before generalization produced a `CallInst`, `specialize_expr` constructs `callee_subst` by resolving the callee's scheme vars (`type_vars`, `const_vars`, `record_rows`, `variant_rows`) directly under the caller's active `subst`.
- **Reflection origin spans (`reflection_origins`, [mono.rs](../../../crates/bf-types/src/mono.rs#L2158-L2169), [mono.rs](../../../crates/bf-types/src/mono.rs#L2882-L2893)):** When a polymorphic callee lives in `reflection_modules`, the user's call-site `Span` is propagated through nested specializations so diagnostics point at the caller's code.

---

## 5. Post-Mono Effect Propagation & Ceiling Verification

`Monomorphizer::run` — [mono.rs](../../../crates/bf-types/src/mono.rs#L206-L265)

```python
# 1. Fixed-point closure over all specialized call edges (direct calls, Dispatch, reflection, spawn/ask closures)
while True:
    changed = False
    for (src, dst) in edges:
        target = out_fns[dst]
        caller = out_fns[src]
        for eff in target.effects:
            if eff not in caller.effects:
                caller.effects.add(eff)
                changed = True
    if not changed:
        break

# 2. Check every specialization against its Stage 2 inferred effects & declared ceilings
for orig_idx, spec_ids in enumerate(orig_to_out_ids):
    sig = tc.fn_sigs[orig_idx]
    for fn_id in spec_ids:
        fn = out_fns[fn_id]
        if not fn.effects.issubset(inferred_effects[orig_idx]):
            if not sig.is_effectful:
                diags.error("E_EFFECT_IN_PURE_FN", f"specialization of {sig.name} requires effects")
            if is_interface_method_with_explicit_tags(orig_idx) and exceeds_interface_tags(fn.effects):
                diags.error("E_EFFECT_CEILING", "specialization exceeds interface ceiling")
            if sig.effect_ceiling is not None and not fn.effects.issubset(sig.effect_ceiling):
                diags.error("E_EFFECT_CEILING", "specialization exceeds effect ceiling")
```

---

## 6. Deferred Interface Dispatch & Closure / `dyn` Vtable Adapters

### Deferred `TypedExprKind::Dispatch` Lowering

`specialize_expr` (`TypedExprKind::Dispatch`) — [mono.rs](../../../crates/bf-types/src/mono.rs#L2697-L2827)

1. Reconstructs concrete `tuple = [from_hir(recv.ty), from_hir(param_i)...]` and queries `tc.select_impl(interface, &tuple)`.
2. If an impl method is found: instantiates its scheme, unifies concrete argument and return types (`E_IMPL_SIGNATURE` on mismatch), enqueues specialization, records `(active, callee)` in `edges`, and checks `E_EFFECT_IN_PURE_FN` if an effectful specialization was selected inside a pure function.
3. Otherwise falls back to builtin operations when `builtin_bound` holds:
   - `IndexMut::index_set` (on `Local` receiver) -> `HirStmt::IndexAssign`
   - `Ord::cmp` -> `builtin_cmp` ([mono.rs](../../../crates/bf-types/src/mono.rs#L2981-L3042)): binds both operands once to `cmp_{id}` locals and emits nested `if a < b { #Less } else if a > b { #Greater } else { #Equal }`
   - `Index::index` -> `HirExprKind::Index`
   - `Hashable` -> `HirExprKind::Hash`, `Display` -> `HirExprKind::ToStr`, `Eq` -> `HirExprKind::Binary(Eq)`
   - Missing impl emits `E_UNSATISFIED_BOUND`.

### Adapters: `FnValue`, `dyn` Vtables & Two-Phase `mut self` Reboxing

```mermaid
flowchart LR
    subgraph FnValue["First-Class Named Function"]
        FV["TypedExprKind::FnValue"] --> FA["get_or_create_fn_value_adapter()\n__fn_adapter_{id} (is_closure=true)"]
        FA --> FC["Forwards (%env ignored, __p0..__pN) -> Call(target_fn)"]
    end

    subgraph DynBox["dyn (A + B) Boxing (BoxDyn)"]
        BD["TypedExprKind::BoxDyn(val)"] --> T["Build vtable: dyn_adapter() / builtin_adapter()\nfor each ObjectMethod in Registry.objects[key]"]
        T --> M["Intern .rodata Meta descriptor via descriptor(&val.ty)"]
        M --> R["For each `mut self` slot: finish_mut_adapter()\nlet mut self = LoadCapture(0); res = call(mut self, args...);\nreturn (res, MakeClosure(self, vtable))"]
        R --> MC["Emit MakeClosure { captures: [val], vtable: Some((meta, table)) }"]
    end
```

1. **First-class named functions (`get_or_create_fn_value_adapter`, [mono.rs](../../../crates/bf-types/src/mono.rs#L464-L534)):** Wraps any named function (monomorphic or specialized generic) in a `is_closure: true` thunk `__fn_adapter_{id}` so every `CallIndirect` uses the uniform `(%env, params...)` closure ABI regardless of the underlying function's Perceus borrow ABI.
2. **`dyn` method adapters (`dyn_adapter`, `builtin_adapter`, [mono.rs](../../../crates/bf-types/src/mono.rs#L536-L717)):**
   - Each vtable slot gets a `is_closure: true` adapter `__dyn_{id}` with `capture_tys = [concrete]` that loads `LoadCapture(0)` as the receiver and calls either the specialized `$impl` function or builtin `Hash` / `ToStr`.
   - **Two-phase mutable `dyn` completion (`finish_mut_adapter`, [mono.rs](../../../crates/bf-types/src/mono.rs#L622-L674)):** Because a `mut self` adapter must construct a fresh `dyn` object carrying the *complete* sibling vtable `(meta, table)`, `BoxDyn` first creates all adapter `FnId`s and the `.rodata` `meta` descriptor, then mutates each `mut self` adapter body in place to:
     1. Bind `let mut self = LoadCapture(0);`
     2. Call the target method with `mut_local: Some(receiver)`
     3. Rebox `updated = MakeClosure { fn_id: table[0], captures: [self], vtable: Some((meta, table)) }`
     4. Return `(call_result, updated)` as a 2-tuple.
3. **Dynamic `meta.info(dyn_val)` ([mono.rs](../../../crates/bf-types/src/mono.rs#L2170-L2209)):** When `TypedExprKind::Meta` targets a `HirType::Dyn(_)` value, it emits `CallIndirect { slot: Some(0), callee: v, args: [] }` to read the `.rodata` `Meta` descriptor stored at vtable slot 0.

---

## 7. Deterministic `FnId` Remapping & `expect_exit` Thunks

- **Remapping (`remap_fn_ids_in_block` / `_expr`, [mono.rs](../../../crates/bf-types/src/mono.rs#L3069-L3438)):** Rewrites every `Call.callee`, `MakeClosure.fn_id`, every `FnId` inside `MakeClosure.vtable`, and `FnValue.fn_id` from provisional worklist IDs to compact declaration-ordered IDs (`orig_to_out_ids` followed by `adapter_out_ids`).
- **`testing.expect_exit` thunks ([mono.rs](../../../crates/bf-types/src/mono.rs#L296-L339)):** Each raw thunk body is specialized *after* Phase 3; any newly discovered polymorphic callees or adapters spawned by the thunk are drained immediately, assigned sequential IDs appended to `hir_fns`, added to `old_to_new`, and remapped before producing `__bf_expect_exit_thunk_{idx}`.

---

## Key Call-Stack Trace

```text
bf_types::check_modules
 └─ mono::Monomorphizer::run(tc, typed_bodies, effects, thunks) [mono.rs:125]
     ├─ Phase 1: enqueue_specialization (monomorphic roots)     [mono.rs:176, 413]
     ├─ Phase 2: worklist -> specialize_function                [mono.rs:198, 776]
     │   ├─ finalize_ty -> intern_nominal (tie-the-knot)        [mono.rs:1089, 875]
     │   └─ specialize_block / specialize_expr                  [mono.rs:1291, 1692]
     │       ├─ (Reflect) -> reflect::expand_reflection         [mono.rs:2158]
     │       ├─ (BoxDyn) -> dyn_adapter + finish_mut_adapter    [mono.rs:2063, 540, 622]
     │       ├─ (FnValue) -> get_or_create_fn_value_adapter     [mono.rs:2235, 464]
     │       ├─ (Dispatch) -> select_impl / builtin_cmp         [mono.rs:2697, 2981]
     │       └─ (Call) -> build_callee_subst + enqueue_spec     [mono.rs:2828, 3044]
     ├─ Phase 2.5: post-mono effect fixed-point & ceiling check [mono.rs:206]
     ├─ Phase 3: deterministic reorder + remap_fn_ids_in_block  [mono.rs:267, 3069]
     ├─ Phase 4: expect_exit thunks specialization              [mono.rs:296]
     ├─ Phase 5: main signature validation                      [mono.rs:342]
     └─ Phase 6: bf_hir::finalize_program_layouts               [mono.rs:389]
```
