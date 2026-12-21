# Aliasing Verification & UFCS Overload Subsumption (`bf-types::aliasing` & `bf-types::overload`)

> **Sources:**
> - [`crates/bf-types/src/aliasing.rs`](../../../crates/bf-types/src/aliasing.rs) (748 lines)
> - [`crates/bf-types/src/overload.rs`](../../../crates/bf-types/src/overload.rs) (677 lines)
> - Upstream UFCS dispatch hook: [`crates/bf-types/src/lib.rs#L9544-L9930`](../../../crates/bf-types/src/lib.rs#L9544-L9930)

## Executive Brief

These two modules enforce two pillars of Blowfish's static semantics (`LANGUAGE.md §3.6`):

1. **`bf-types::aliasing`** is a **post-monomorphization HIR pass** (`check_program_aliasing`) that enforces root-`LocalId` exclusivity for mutable in-out arguments, validates that every mutable target is a real splittable projection chain (`check_place`), and forbids sibling mutation of a place while that place is being assigned to or passed as `mut`.
2. **`bf-types::overload`** implements the **strict subsumption partial order** ($a \le b$ and $a < b$) used by UFCS and free-function overload resolution as well as cross-module overload collision detection. It resolves calls to the unique minimal (most specific) matching candidate without declaration-order tie-breaking.

- **Inputs / Outputs:**
  - `aliasing.rs`: Takes a monomorphized `&HirProgram` (`functions` + `expect_exit_thunks`) and appends `E_MUT_ALIAS` and `E_MUT_REQUIRED` diagnostics to `&mut DiagnosticBag`.
  - `overload.rs`: Takes `&TypeSubst`, `&[NominalDef]`, candidate `(FnId, Option<Ty>)` pairs, and receiver `recv_ty`, returning `OverloadResolution::{Unique(FnId), None, Ambiguous(Vec<FnId>)}`.

---

## Part 1: Root-`LocalId` Aliasing & Place Verification (`aliasing.rs`)

### Why Root-`LocalId` Granularity (Not Field-Disjoint Borrows)?

Blowfish has **no borrow checker or reference lifetimes**. Mutable parameters (`mut x`) and nested mutable places (`s.arr[i].push(v)`) compile via **split-and-restore** with Perceus reference counting and Copy-on-Write (CoW): the runtime extracts the target sub-value from its root container, mutates it, and writes it back along the projection path.

- **Two `mut` parameters rooted at the same `LocalId` are ALWAYS rejected (`E_MUT_ALIAS`)**, even on different fields (`f(mut r.a, mut r.b)`), because both splits mutate the same root value upon restore.
- **One `mut` parameter + one or more read-only uses of the same `LocalId` (`b.append(b)`, `f(mut x, x)`) is EXPLICITLY ALLOWED.** `collect_mutated_in_expr` tracks only *mutations*, not reads; Perceus inserts a `dup` for the read-only copy before the mutation, triggering CoW cleanly.

```mermaid
flowchart LR
    A["HirProgram (functions + expect_exit_thunks)"] --> B["check_program_aliasing"]
    B --> C["check_block / check_stmt / check_expr"]
    C --> D["Writable Place Check (check_place -> E_MUT_REQUIRED)"]
    C --> E["Duplicate mut Root Check (mut_targets: HashMap[LocalId] -> E_MUT_ALIAS)"]
    C --> F["Sibling Mutation Scan (collect_mutated_in_expr -> E_MUT_ALIAS)"]
```

### Writable Place Verification (`check_place`, [`aliasing.rs#L28-L45`](../../../crates/bf-types/src/aliasing.rs#L28-L45))

Only physical projection chains can be split and restored in Perceus IR. User-defined `Index::index` getters return a value copy (not a writable reference), so mutating through one must fail unless rewritten to `index_modify`:

```python
# check_place — crates/bf-types/src/aliasing.rs#L28-L45
def check_place(expr: HirExpr, root: LocalId, diags: DiagnosticBag):
    while True:
        match expr.kind:
            case HirExprKind.FieldAccess(receiver) | HirExprKind.Index(receiver) | HirExprKind.TupleIndex(receiver):
                expr = receiver
            case HirExprKind.Local(id, _) if id == root:
                return
            case _:
                diags.error("E_MUT_REQUIRED", "mutation requires a writable place", expr.span)
                return
```

`check_place` is invoked at all three mutable call boundaries:
1. **`HirExprKind::Call`** ([`aliasing.rs#L328-L379`](../../../crates/bf-types/src/aliasing.rs#L328-L379)): for every `arg` with `arg.mut_local == Some(id)`, verifies `check_place(&arg.expr, id)`.
2. **`HirExprKind::MutMethodCall`** ([`aliasing.rs#L303-L327`](../../../crates/bf-types/src/aliasing.rs#L303-L327)): when `place` is `Some(p)` (nested receiver like `a.b.push(x)`), verifies `check_place(p, target_id)`.
3. **`HirExprKind::CallIndirect`** ([`aliasing.rs#L229-L257`](../../../crates/bf-types/src/aliasing.rs#L229-L257)): when `mut_local` is `Some(root)`:
   - If `slot.is_some()` (dynamic `dyn` interface vtable dispatch), verifies `check_place(callee, root)`.
   - Otherwise (closure/fn pointer with `mut` first parameter, e.g. `index_modify`), verifies `check_place(args[0], root)`.

### Five Aliasing & Sibling-Mutation Rules (`E_MUT_ALIAS`)

| Rule | HIR Construct | Check Implemented | Rejected Example |
|---|---|---|---|
| **1. Duplicate `mut` root** | `Call` ([`L328-L361`](../../../crates/bf-types/src/aliasing.rs#L328-L361)) | `mut_targets: HashMap<LocalId, ...>` detects second `mut_local` with same `LocalId` | `swap(mut v, mut v)` or `f(mut r.a, mut r.b)` |
| **2. Self-mutation in own projection index** | `Call` ([`L334-L343`](../../../crates/bf-types/src/aliasing.rs#L334-L343)) | `collect_mutated_in_expr(&arg.expr)` contains `id` | `f(mut a[{ a.push(1); 0 }])` |
| **3. Sibling mutation in call args** | `Call` ([`L362-L378`](../../../crates/bf-types/src/aliasing.rs#L362-L378)) | For every `mut` arg `(mut_id, mut_idx)`, scans every `arg_idx != mut_idx` | `foo(mut b, { b.push(1); 0 })` |
| **4. Sibling mutation in `mut` method / indirect call** | `MutMethodCall` ([`L303-L327`](../../../crates/bf-types/src/aliasing.rs#L303-L327)), `CallIndirect` ([`L229-L257`](../../../crates/bf-types/src/aliasing.rs#L229-L257)) | Scans `place` (or `callee`) and all `args` for mutations of `target_id` / `root` | `b.push({ b.push(1); 2 })` |
| **5. Sibling mutation in assignments** | `Assign` ([`L59-L77`](../../../crates/bf-types/src/aliasing.rs#L59-L77)), `FieldAssign` ([`L78-L104`](../../../crates/bf-types/src/aliasing.rs#L78-L104)), `IndexAssign` ([`L105-L125`](../../../crates/bf-types/src/aliasing.rs#L105-L125)) | Scans RHS and all index sub-expressions for mutations of target `LocalId` | `v[0] = { v.push(9); 42 }` |

### What Counts as a Mutation (`collect_mutated_in_block` / `collect_mutated_in_expr`)

[`collect_mutated_in_block`](../../../crates/bf-types/src/aliasing.rs#L457-L515) and [`collect_mutated_in_expr`](../../../crates/bf-types/src/aliasing.rs#L517-L748) recursively traverse all expressions and nested blocks (including `if`, `match`, loops, `TestingRcStats`/`TestingAssertNoLeaks` bodies) and insert `LocalId` into `out: HashMap<LocalId, Span>` for:
- `HirStmt::Assign { id }`, `HirStmt::FieldAssign { target_id }`, `HirStmt::IndexAssign { target_id }`
- `HirExprKind::MutMethodCall { target_id }`
- `HirExprKind::Call { args }` where `a.mut_local == Some(id)`
- `HirExprKind::CallIndirect { mut_local: Some(id) }`

> [!WARNING]
> **Subtle corner case in `collect_mutated_in_block` ([`aliasing.rs#L469-L477`](../../../crates/bf-types/src/aliasing.rs#L469-L477)):** For `HirStmt::FieldAssign`, `check_stmt` ([`L87-L92`](../../../crates/bf-types/src/aliasing.rs#L87-L92)) scans index expressions inside `path` (`HirFieldStep::Index`), whereas `collect_mutated_in_block` records `target_id` and recurses into `value` but does *not* walk `HirFieldStep::Index` expressions inside `path`. A mutation hidden exclusively inside a nested index of a `FieldAssign` statement inside a block argument (e.g., `foo(mut a, { s.arr[{ a.push(1); 0 }] = 2; 0 })`) would not be collected by `collect_mutated_in_block`.

---

## Part 2: UFCS 3-Tier Lookup & Strict Subsumption Partial Order (`overload.rs`)

### UFCS Value-Method Dispatch Tiers

When typechecking `receiver.method[T...](args...)`, [`TypeChecker::check_method_call`](../../../crates/bf-types/src/lib.rs#L9544-L9930) first filters out associated type calls (`Type.func`, qualified interface calls, `Type.from` -> `From.to`) and module-qualified calls (`mod.func`, `std::testing`, `std::io`, `std::meta`, OS), then evaluates `receiver` **once** and dispatches across three user-visible tiers:

```mermaid
flowchart TD
    R["Evaluate receiver once -> recv: TypedExpr"] --> Pre["OS / Concurrency handle methods & nested IndexMut rewrite"]
    Pre --> T1["Tier 1: Callable record field (obj.callback(x)) -> CallIndirect"]
    T1 -- "miss" --> Cast["Explicit casts: trunc_to_* / try_to_*"]
    Cast -- "miss" --> T2["Tier 2: Interface impls (interface_call) -> Built-in methods (check_builtin_method)"]
    T2 -- "miss" --> T3["Tier 3: UFCS free functions (lookup_fn_candidates -> overload::resolve_overload)"]
    T3 -- "Unique(fn_id)" --> Call["Rewrite as fn_id(receiver, args...) (auto-mut if param 0 is mut)"]
    T3 -- "Ambiguous(ids)" --> ErrA["Emit E_AMBIGUOUS_CALL"]
    T3 -- "None" --> ErrU["Emit E_UNKNOWN_METHOD"]
```

> [!IMPORTANT]
> **Nested `IndexMut` rewrite in `check_method_call` ([`lib.rs#L9711-L9788`](../../../crates/bf-types/src/lib.rs#L9711-L9788)):** Because a user-defined `Index::index` returns a value copy (which `aliasing.rs::check_place` rejects for mutation), calling a mutating method on `c[i]` (such as `c[i].push(x)`) is automatically desugared into `c.index_modify(i, fn(mut $slot) { $slot.push(x) })`, or emits `E_INDEX_MUT` if `c` does not implement `IndexMut`.

### Overload Specificity Hierarchy

[`crates/bf-types/src/overload.rs`](../../../crates/bf-types/src/overload.rs) defines a strict partial order where pattern $A$ is strictly more specific than $B$ ($A < B$) iff $A \le B$ (`subsumes(A, B)`) and $\neg(B \le A)$:

1. **Exact nominal type** (`Admin`)
2. **Closed structural record** (`{ name: Str, role: Str }`)
3. **More-specific open row** (`{ name: Str, role: Str, ..r } < { name: Str, ..r }`; required `port: Int <` optional `port?: Int`; concrete `Int <` generic `T`)
4. **Less-specific open row** (`{ name: Str, ..r }`)
5. **Unconstrained generic** (`[T]`)

Incomparable candidates (e.g. `{ name: Str, age: Int, ..r }` vs `{ name: Str, role: Str, ..r }`) are **never** broken by declaration order — they always yield `OverloadResolution::Ambiguous` (`E_AMBIGUOUS_CALL`).

```python
# crates/bf-types/src/overload.rs#L21-L26
class OverloadResolution(Enum):
    UNIQUE = "Unique(FnId)"
    NONE = "None"
    AMBIGUOUS = "Ambiguous(list[FnId])"
```

### Two Relations: Applicability (`match_ty`) vs. Subsumption (`subsumes`)

`overload.rs` intentionally separates **call-site applicability** from **specificity ordering**:

| Feature | `match_ty` ([`overload.rs#L40-L238`](../../../crates/bf-types/src/overload.rs#L40-L238)) | `subsumes` ([`overload.rs#L402-L515`](../../../crates/bf-types/src/overload.rs#L402-L515)) |
|---|---|---|
| **Purpose** | Can concrete/inferred `recv` be passed to `param`? | Is every concrete type accepted by `a` also accepted by `b`? |
| **Type/Const var consistency** | Tracks `tv_binds: HashMap<u32, Ty>` & `cv_binds: HashMap<u32, ConstDim>` so repeated `T` in `(T, T)` must agree (`types_compatible`) | Checks structural positionwise subsumption; `b = Var(_)` -> `true`, `a = Var(_)` -> `false` |
| **Numeric widening** | **Allowed** via `widening::can_widen` (`i32 -> i64`, `IntLit -> Int`, `FloatLit -> Float`) | **Disallowed** (`ca == cb` exact equality), except defaulted nested literals `IntLit(_) <= i64` and `FloatLit(_) <= f64` |
| **Nullable widening (`T -> T?`)** | **Allowed** (`non_null` matches `Ty::Nullable(b)`) | Only `Nullable(ea) <= Nullable(eb)` (except required `f: T` vs optional `f?: T` inside `record_subsumes`) |
| **Non-opaque nominal record vs open row** | **Allowed** (`!def.is_opaque`, instantiates fields with `instantiate_nominal_record_fields`, checks `record_fields_match`) | **Allowed** (`!def.is_opaque`, checks `record_subsumes` against open `b`) |
| **Variants / Functions / Ranges** | Full structural matching (`Variant` tag subset + open check, `Fn` arity + recursive match, `Range` kind) | Falls through to `_ => false` (incomparable unless `b` is `Var(_)`) |

### Record Subsumption (`record_subsumes`, [`overload.rs#L529-L599`](../../../crates/bf-types/src/overload.rs#L529-L599))

```python
# record_subsumes — crates/bf-types/src/overload.rs#L529-L599
def record_subsumes(subst, nominal_defs, fa, lacks_a, fb, lacks_b) -> bool:
    # 1. An open row `a` is never subsumed by a closed row `b`.
    if lacks_a is not None and lacks_b is None:
        return False

    # 2. Every field named in `b` must be satisfied by `a`.
    for fname, f_b in fb.items():
        if fname in fa:
            f_a = fa[fname]
            # Optional `f?: T` in `a` is LESS specific than required `f: T` in `b`!
            if f_a.optional and not f_b.optional:
                return False
            # Required `f: T` in `a` vs optional `f?: T` in `b` (stored as `T?`):
            # compare against unwrapped `inner_b` OR full `f_b.ty`
            if not f_a.optional and f_b.optional:
                if isinstance(resolved := subst.resolve(f_b.ty), Ty.Nullable):
                    ok = subsumes(f_a.ty, resolved.inner) or subsumes(f_a.ty, f_b.ty)
                else:
                    ok = subsumes(f_a.ty, f_b.ty)
            else:
                ok = subsumes(f_a.ty, f_b.ty)
            if not ok:
                return False
        elif not f_b.optional:
            return False  # Required in `b`, absent in `a`
        else:
            # Optional in `b`, absent in `a`: valid only if `a` is closed OR explicitly lacks `fname`
            if lacks_a is not None and fname not in lacks_a:
                return False

    # 3. Extra fields & lacks constraints
    if lacks_b is None:
        # `b` is closed: `a` may not have any extra fields
        if any(fname not in fb for fname in fa):
            return False
    else:
        # Every field explicitly lacked by `b` (and not in `fb`) must be absent from `a`
        # AND explicitly lacked by `a` if `a` is open.
        for lacked in lacks_b:
            if lacked not in fb:
                if lacked in fa:
                    return False
                if lacks_a is not None and lacked not in lacks_a:
                    return False
    return True
```

### Resolution, Open-Row Guard & Collision Detection

```python
# resolve_overload — crates/bf-types/src/overload.rs#L629-L677
def resolve_overload(subst, nominal_defs, candidates: list[tuple[FnId, Optional[Ty]]], recv_ty: Ty) -> OverloadResolution:
    is_open_row_recv = isinstance(subst.resolve(recv_ty), Ty.Record) and subst.resolve(recv_ty).tail is not None

    matching = []
    for fn_id, p0 in candidates:
        if p0 is None:
            continue
        # CRITICAL INVARIANT: An open row receiver CANNOT assume fields supplied only by later callers.
        # Use `subsumes` (proven fields only) instead of `receiver_matches_param`!
        applicable = (
            subsumes(subst, nominal_defs, recv_ty, p0)
            if is_open_row_recv
            else receiver_matches_param(subst, nominal_defs, recv_ty, p0)
        )
        if applicable:
            matching.append((fn_id, p0))

    if len(matching) == 0:
        return OverloadResolution.NONE
    if len(matching) == 1:
        return OverloadResolution.UNIQUE(matching[0][0])

    # Minimal elements under strict subsumption (`ty_j < ty_i` beats candidate `i`): O(k^2)
    best = [
        fn_i for i, (fn_i, ty_i) in enumerate(matching)
        if not any(i != j and strictly_more_specific(subst, nominal_defs, ty_j, ty_i)
                   for j, (_, ty_j) in enumerate(matching))
    ]
    return OverloadResolution.UNIQUE(best[0]) if len(best) == 1 else OverloadResolution.AMBIGUOUS(best)
```

- **Collision detection (`receiver_signatures_collide`, [`overload.rs#L613-L626`](../../../crates/bf-types/src/overload.rs#L613-L626)):** Two overloads in the same module or merged cross-module overload set collide iff both take 0 parameters (`(None, None)`) or their first-parameter types mutually subsume each other (`subsumes(a, b) && subsumes(b, a)`).
- **Important nuance on `subst_simple_ty` ([`overload.rs#L351-L398`](../../../crates/bf-types/src/overload.rs#L351-L398)):** When `instantiate_nominal_record_fields` instantiates a generic nominal record for open-row matching/subsumption, optional fields are wrapped in `Ty::nullable(ty)` and type/const variables are substituted through `Var`, `Vec`, `Handle`, `Map`, `Weak`, `RawVal`, `Nullable`, `Array`, `Tuple`, and `Nominal` (other nested forms like inner `Record`/`Variant`/`Fn` pass through unchanged).

### Call Stack: UFCS Overload Dispatch & Post-Mono Aliasing Check

```text
1. Typecheck Phase — UFCS Dispatch:
   TypeChecker::check_method_call (lib.rs#L9544)
    ├─ [Tier 1] probe_callable_record_field -> check_indirect_call (lib.rs#L9791)
    ├─ [Tier 2] interface_call -> check_builtin_method (lib.rs#L9873-L9882)
    └─ [Tier 3] lookup_fn_candidates -> resolve_fn_overload (lib.rs#L6681, #L9886)
        └─ overload::resolve_overload (overload.rs#L629)
            ├─ [open-row recv] overload::subsumes -> record_subsumes (overload.rs#L402, #L529)
            ├─ [other recv]    overload::receiver_matches_param -> match_ty (overload.rs#L29, #L40)
            │   └─ instantiate_nominal_record_fields / record_fields_match (overload.rs#L270, #L317)
            └─ [>= 2 matches]  overload::strictly_more_specific (overload.rs#L602)

2. Post-Monomorphization Phase — Aliasing Verification:
   bf_types::check_program (lib.rs)
    └─ aliasing::check_program_aliasing(&hir_program, &mut diags) (aliasing.rs#L17)
        ├─ [each HirFunction.body & ExpectExitThunk.body] check_block (aliasing.rs#L47)
        │   ├─ check_stmt (Assign / FieldAssign / IndexAssign sibling checks) (aliasing.rs#L56)
        │   └─ check_expr (Call / MutMethodCall / CallIndirect) (aliasing.rs#L153)
        │       ├─ check_place (writable projection chain -> E_MUT_REQUIRED) (aliasing.rs#L28)
        │       └─ collect_mutated_in_expr / collect_mutated_in_block (-> E_MUT_ALIAS) (aliasing.rs#L457, #L517)
```
