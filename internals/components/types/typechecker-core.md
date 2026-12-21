# Typechecker Core (`bf-types/src/lib.rs`)

## Executive Brief

`crates/bf-types/src/lib.rs` implements the core of Blowfish's **Stage 2 (Hindley-Milner Type & Effect Inference)** and orchestrates **Stage 3 (Monomorphization)** and **Pass 5 (Disjoint-Place Aliasing)** across multi-module compilation units.

- **Inputs:** A slice of parsed `ModuleInput { name, program: &ast::Program }` modules (from `bf-syntax`) and a mutable `DiagnosticBag` (from `bf-diagnostics`). The last module in the slice is treated as `root_module_id`.
- **Outputs:** A fully monomorphized, concrete `HirProgram` (`bf-hir`), plus optional side-channel metadata for IDE hover/completion (`analyze_modules -> Vec<EditorType>`) or capability auditing (`audit_receivers -> BTreeMap<usize, &'static str>`).
- **Upstream / Downstream Boundaries:**
  - *Pre-check expansion:* Delegates to `interfaces::expand_implementations` before creating `TypeChecker` so interface impls and default methods are materialized as AST functions.
  - *Peer sub-modules inside `bf-types`:* Coordinates `widening`, `smart_cast`, `const_eval`, `overload`, `patterns`, `builtins`, `interfaces`, `meta`, `ffi`, `os`, and `concurrency` during inference.
  - *Downstream:* Hands typed pre-monomorphization bodies (`Vec<TypedBlock>`), inferred effect sets, and `expect_exit` thunks to `mono::Monomorphizer::run` (Stage 3, which also validates `main` and lowers to concrete `HirProgram`), followed by `aliasing::check_program_aliasing` (Pass 5).
- **Critical Invariants:**
  1. **Flat nullability (`T?? == T?`):** `Ty::nullable` collapses nested `Nullable` at construction and resolution time; syntactic `field?: T?` is rejected eagerly (`E_REDUNDANT_OPTIONAL_NULLABLE`), while generic `field?: T` instantiated with `U?` flattens silently.
  2. **Opaque encapsulation:** An `opaque type` can never be constructed, destructured, field-accessed, structurally compared (`==`/`!=`), hashed, or matched against a row-polymorphic `{ .., ..r }` outside its defining module.
  3. **Callee-first SCC generalization:** Functions are typechecked in reverse topological SCC order (Tarjan's algorithm) so callees are generalized into `FnScheme` before callers instantiate them.
  4. **Immutable CoW closure captures:** Closures capture outer variables by immutable snapshot (chained across nested closures); mutating a captured variable is a hard error (`E_MUT_CLOSURE_CAPTURE`).
  5. **Effect soundness:** Pure functions (`fn`) cannot call effectful functions or invoke effectful/open-effect closures unless the callee is a *pure-capable HOF* (zero own effects, all effects via callback parameters) called with pure arguments.

---

## Multi-Module Compilation Pipeline

### Public Entry Points & Speculative Two-Pass Collection Retry

All public entry points route through `check_inputs` ([lib.rs](../../../crates/bf-types/src/lib.rs#L2237-L2263)) and `check_pass` ([lib.rs](../../../crates/bf-types/src/lib.rs#L2265-L2374)):

| Entry Point | Source | Purpose |
| :--- | :--- | :--- |
| `check_program` | [lib.rs](../../../crates/bf-types/src/lib.rs#L2189-L2197) | Single-module wrapper (`name = "main"`) over `check_modules`. |
| `check_modules` | [lib.rs](../../../crates/bf-types/src/lib.rs#L2201-L2203) | Standard multi-module compiler pipeline returning `HirProgram`. |
| `analyze_modules` | [lib.rs](../../../crates/bf-types/src/lib.rs#L2213-L2217) | IDE mode: collects resolved `EditorType` entries for spans in `root_module_id`. |
| `audit_receivers` | [lib.rs](../../../crates/bf-types/src/lib.rs#L2222-L2235) | Capability auditor mode: classifies member-call receiver sites (`"fs"`, `"proc"`, `"net"`, `"conc"`, `"user"`) prior to DCE so ambiguous names like `recv` (socket vs inbox) are resolved statically. |

> [!IMPORTANT]
> **Speculative Two-Pass Collection-Shape Retry (`check_inputs`):** A worker body (e.g., inside `spawn`) can call `.map`/`.filter`/`.fold` on an inbox payload whose type is still an unconstrained `Ty::Var` until a later `send` constrains it. During pass 1, `check_method_call` records such unresolved sites in `pending_collections`. After pass 1 completes, `check_pass` resolves each pending receiver to a `collection_hints` entry (`Some(n)` for `[T; n]`, `None` for `Vec[T]`). If pass 1 produced errors *and* `hints` is non-empty, `check_inputs` discards the speculative diagnostics/audit sites and runs `check_pass` a second time carrying only the collection shapes (allocating fresh element type vars so sender/callback unification still runs cleanly).

```mermaid
flowchart TD
    IN["ModuleInput slice"] --> EXP["interfaces::expand_implementations"]
    EXP --> SEED["seed_builtin_iter_defs (6 nominal iterators)"]
    SEED --> P0["Pass 0: Collect items, nominal/fn stubs, bind fn Type.func"]
    P0 --> P05["Pass 0.5: Fixed-point resolve_all_uses & pub use re-exports"]
    P05 --> P1["Pass 1: Alias cycle checks, nominal bodies, repr, const eval, fn sigs, overload collisions, check_impls"]
    P1 --> P2["Pass 2: Tarjan SCC callee-first body checking, mailbox defaults, generalize_fn_if_polymorphic, W_UNMATCHED_TAG"]
    P2 --> P3["Pass 3: Fixed-point inter-procedural effect propagation & E_EFFECT_CEILING verification"]
    P3 --> P4["Pass 4: Append lifted_closures -> mono::Monomorphizer::run (Stage 3 + main validation)"]
    P4 --> P5["Pass 5: aliasing::check_program_aliasing"]
    P5 --> OUT["Concrete HirProgram"]
```

### Pass-by-Pass Breakdown (`TypeChecker::run_modules`)

`TypeChecker::run_modules` ([lib.rs](../../../crates/bf-types/src/lib.rs#L2476-L3188)) drives the six internal passes:

1. **Built-in Seeding (`seed_builtin_iter_defs` — [lib.rs](../../../crates/bf-types/src/lib.rs#L2377-L2474)):** Pre-registers six public non-opaque nominal record iterators in `ModuleId(0)` (`VecIter[T]`, `ArrayIter[T, const N: usize]`, `BytesIter`, `StrIter`, `CharIndices`, `RangeIter[T]`) and saves `interfaces.builtin_count`.
2. **Pass 0 — Item Registration ([lib.rs](../../../crates/bf-types/src/lib.rs#L2480-L2690)):**
   - Registers interfaces, nominal `type`/`opaque type` placeholders (allocating fresh `Ty::Var`, `ConstDim::Var`, and `RecordRowState::Open` IDs for explicit generic parameters), `alias` ASTs, `const` ASTs, and `fn` stubs.
   - Populates `module_exports[m_idx]` for every `pub` item (merging multiple `pub fn` overloads under `ResolvedImport::Fns(Vec<FnId>)`).
   - Binds flat associated functions (`fn Type.func`) to `(NominalDefId, method_name)` in `assoc_fns`. Associated functions MUST be defined in the defining module of `Type` (qualified paths trigger `E_ASSOC_FOREIGN_TYPE`).
3. **Pass 0.5 — Fixed-Point Import & Re-Export Resolution (`resolve_all_uses` — [lib.rs](../../../crates/bf-types/src/lib.rs#L3190-L3436)):**
   - Pre-seeded per module with `io -> ["std", "io"]` and `testing -> ["std", "testing"]`.
   - Loops until no further `use` makes progress so arbitrary-depth `pub use` re-export chains converge before emitting `E_PRIVATE_ITEM`, `E_UNKNOWN_IMPORT`, or `E_UNKNOWN_MODULE`.
   - Blocks non-`std::*` modules from importing `std::__os` (`E_PRIVATE_ITEM`).
   - Distinguishes loaded `.bf` stdlib modules from compiler-intrinsic `std::*` namespaces, and exempts built-in OS handle names (`File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`) that are resolved natively in `resolve_type_expr`.
4. **Pass 1 — Declarations, Constants & Signatures ([lib.rs](../../../crates/bf-types/src/lib.rs#L2692-L2875)):**
   - **Eager alias cycle check:** Expands *every* declared `alias` with fresh dummy args so cyclic aliases fail with `E_CYCLIC_ALIAS` even if unreferenced.
   - **Nominal bodies & FFI repr:** Resolves `NominalBodyKind` (`Record`, `Adt`, or `Newtype`) within each type's `TypeParamScope`, then calls `validate_repr` (in `ffi.rs`).
   - **Const evaluation:** Evaluates every `const` in declaration order via `ensure_const_evaluated` (dependency-ordered DFS with cycle detection).
   - **Function signatures:** Resolves explicit `Type`, `Row`, and `Const` (enforcing `usize` via `E_CONST_TYPE`) generic parameters. Lowercase row params with no lacks (`[e]`) are dual-bound into `effect_rows` so they work in `effect<e> fn(...)`. Records `effect_ceiling` (reset to `None`/open if `effect<e>` mentions an effect row variable), parameter `LocalId`s, return type (foreign functions default to `Unit`, Blowfish functions to a fresh `Ty::Var`), and callback `effect_param_vars`. Validates FFI signatures via `validate_foreign`.
   - **Overload & interface validation:** Runs `validate_overload_collisions` ([lib.rs](../../../crates/bf-types/src/lib.rs#L3492-L3557)) rejecting identical receiver signatures within a module (`E_DUPLICATE_FN`) or across merged cross-module imports (`E_IMPORT_COLLISION`), runs `check_impls`, and pre-generalizes interface methods.
5. **Pass 2 — SCC Body Checking & Generalization ([lib.rs](../../../crates/bf-types/src/lib.rs#L2877-L3105)):**
   - Computes Tarjan's SCCs (`compute_call_sccs` — [lib.rs](../../../crates/bf-types/src/lib.rs#L3593-L3705)) over static AST calls (identifiers, interface method names, module-qualified calls, and `Type.assoc` calls).
   - **Workaround for `std::meta` visitors:** `collect_called_refs_in_expr` ([lib.rs](../../../crates/bf-types/src/lib.rs#L10680-L10854)) skips static visitor-identifier arguments to `std::meta::*` operations (using `meta::reflection_arity`), preventing artificial recursion edges that would block generalization.
   - **Const-generic recursion pre-generalization:** Before checking an SCC's bodies, any function with explicit `const` parameters and full parameter/return annotations is pre-generalized. Self-recursive calls with altered dimensions (`N + 1`) therefore instantiate fresh const vars and are deterministically diagnosed as `E_POLY_RECURSION` in Stage 3, while type-only recursive HM functions still trigger the HM occurs check (`E_TYPE_MISMATCH`).
   - **Foreign imports (`!export`):** Synthesize a diverging `Panic("unlinked foreign function")` stub block and record `EffectTag::Ffi` so ownership/effect passes run uniformly without a Blowfish body.
   - **Deferred `mailbox_defaults`:** After checking all functions in an SCC, unresolved mailbox type vars default to their fallback (e.g., `Unit`) *unless* they alias an explicit generic type parameter of any function in the SCC.
   - **Generalization:** Calls `generalize_fn_if_polymorphic` for every function in the SCC.
   - **Unmatched Tag Warnings (`W_UNMATCHED_TAG` — [lib.rs](../../../crates/bf-types/src/lib.rs#L3080-L3105)):** Emits one warning per structural tag present in `constructed_tags` that never appears in `matched_tags` or any nominal ADT, with a built-in exemption for `#Done` when `#Next` is matched (iterator protocol).
6. **Pass 3 — Inter-Procedural Effect Propagation ([lib.rs](../../../crates/bf-types/src/lib.rs#L3107-L3161)):**
   - Fixed-point closure over `call_graph`, unioning callee `inferred_effects` into callers until quiescent.
   - Verifies both interface contract effect ceilings (`m.contract.effect`) and user `effect<...>` ceilings (`sig.effect_ceiling`), emitting `E_EFFECT_CEILING` on any violation.
7. **Pass 4 & Pass 5 — Monomorphization & Aliasing ([lib.rs](../../../crates/bf-types/src/lib.rs#L3163-L3187)):**
   - Appends `lifted_closures` (collected during Pass 2) onto `final_bodies` maintaining the invariant `final_bodies.len() == fn_sigs.len()`.
   - Invokes `mono::Monomorphizer::run(self, final_bodies, inferred_effects, raw_thunks)` (which specializes all polymorphic/row-polymorphic functions, verifies `deferred_const_eqs`, validates `main`, and lowers `TypedExpr` to `HirExpr`).
   - Runs `aliasing::check_program_aliasing(&program, self.diags)` on the concrete `HirProgram`.

---

## Core Data Structures

### HM Type Representation & Union-Find Tables

`Ty`, `RecordRowState`, `VariantRowState`, `EffectRowState`, and `TypeSubst` — [lib.rs](../../../crates/bf-types/src/lib.rs#L107-L243)

```python
@dataclass
class RecordFieldTy:
    ty: "Ty"          # For `port?: Int`, already flattened to `Nullable(Int)`
    optional: bool

class Ty(Enum):
    Concrete(hir_ty: HirType)
    Var(id: int)
    IntLit(id: int)                 # Unifies with any IntKind; defaults to i64 in Stage 3
    FloatLit(id: int)               # Unifies with f32/f64; defaults to f64 in Stage 3
    Vec(inner: Ty)
    Map(k: Ty, v: Ty)
    Weak(inner: Ty)
    Handle(kind: HandleKind, a: Ty, b: Ty)   # Thread[Msg, Ret], Inbox[Msg], Reply[T], OS handles
    RawVal(inner: Ty)
    Nullable(inner: Ty)             # Invariant: never Nullable(Nullable(_))
    Range(kind: RangeKind, elem: Optional[Ty])
    CheckedOverflow(inner: Ty)      # Closed `[#Ok(inner) | #Overflow]` fast-path
    Variant(arms: dict[str, list[Ty]], open_var: Optional[int])
    Record(fields: dict[str, RecordFieldTy], tail: Optional[int])
    Tuple(elems: list[Ty])
    Array(elem: Ty, length: ConstDim)
    Nominal(def_id: NominalDefId, args: list[Ty], const_args: list[ConstDim])
    Fn(inout: bool, params: list[Ty], ret: Ty, effect: int)

class RecordRowState(Enum):
    Open(lacks: set[str])
    Link(parent_id: int)
    Bound(fields: dict[str, RecordFieldTy], tail: Optional[int])
    Nominal(def_id: NominalDefId, args: list[Ty], const_args: list[ConstDim],
            fields: dict[str, RecordFieldTy])

class VariantRowState(Enum):
    Open(arms: dict[str, list[Ty]])
    Link(parent_id: int)
    Closed(arms: dict[str, list[Ty]])

class EffectRowState(Enum):
    Open(concrete: EffectSet)       # Polymorphic effect row `e` (pure if concrete is empty)
    Closed(effects: EffectSet)      # Fixed ceiling/row (`{}` = pure, `{Io}` = effect<io>)
    Link(parent_id: int)

@dataclass
class TypeSubst:
    next_var: int
    bindings: dict[int, Ty]
    const_bindings: dict[int, ConstDim]
    deferred_const_eqs: list[tuple[ConstDim, ConstDim, Span]]
    record_rows: dict[int, RecordRowState]
    variant_rows: dict[int, VariantRowState]
    effect_rows: dict[int, EffectRowState]
    # Narrowed open-variant rows from match fallback arms:
    # narrowed_root -> (parent_row_id, excluded_tags)
    variant_narrow_links: dict[int, tuple[int, set[str]]]
```

### Declarations, Schemes & Closures

`NominalDef`, `FnScheme`, `FnSig`, `CallInst`, `ClosureFrame` — [lib.rs](../../../crates/bf-types/src/lib.rs#L65-L98), [lib.rs](../../../crates/bf-types/src/lib.rs#L1614-L1623), [lib.rs](../../../crates/bf-types/src/lib.rs#L1905-L2020)

```python
class GenericParamSpec(Enum):
    Type(name: str, var: int)
    Const(name: str, var: int)
    Row(name: str, var: int, lacks: set[str])
    Effect(name: str, var: int)

@dataclass
class NominalDef:
    id: NominalDefId
    module_id: ModuleId
    name: str
    is_pub: bool
    is_opaque: bool
    type_params: list[str]
    type_param_vars: list[int]      # Ty::Var IDs inside body
    const_param_vars: list[int]     # ConstDim::Var IDs inside body
    explicit_params: list[GenericParamSpec]
    body: NominalBodyKind           # Record(list[(str, RecordFieldTy)]) | Adt(dict[str, list[Ty]]) | Newtype(Ty)
    span: Span

@dataclass
class FnScheme:
    type_vars: list[int]
    const_vars: list[int]
    record_rows: list[tuple[int, set[str]]]                      # (row_var, lacks)
    variant_rows: list[tuple[int, Optional[tuple[int, set[str]]]]] # (vrow, optional (parent, excluded))
    effect_rows: list[int]

@dataclass
class CallInst:
    type_vars: list[tuple[int, Ty]]
    const_vars: list[tuple[int, ConstDim]]
    record_rows: list[tuple[int, int]]
    variant_rows: list[tuple[int, int]]
    effect_rows: list[tuple[int, int]]

@dataclass
class ClosureFrame:
    scope_floor: int                # Scopes below this index belong to outer frames -> capture
    loop_floor: int                 # `break`/`continue` cannot cross closure boundary
    is_effectful: bool
    effect_ceiling: Optional[EffectSet]
    effect_row_id: int
    ret_ty: Ty
    captures: list[ClosureCapture]  # OuterLocal(LocalId, name) or OuterCapture(outer_cap_idx)
    capture_by_origin: dict[tuple[int, LocalId], int]
    direct_effects: EffectSet
    called_fns: list[tuple[FnId, Span]]
    prev_next_local_id: int
```

### Intermediate Typed AST (Pre-Monomorphization)

Between Pass 2 and Stage 3 (`mono`), every function and lifted closure body is stored as a `TypedBlock` ([lib.rs](../../../crates/bf-types/src/lib.rs#L1456-L1903)):

- **`TypedStmt`:** `Let`, `LetPat`, `Assign`, `FieldAssign` (with `Vec<TypedFieldStep>` for chained `.field`/`.0`/`[idx]` CoW paths), `IndexAssign`, `While`, `WhileLet`, `ForRange`, `ForCollection`, `Expr`.
- **`TypedPatternKind`:** `Wildcard`, `Binding { id, name, is_mut, narrow_to }` (carries narrowed open-variant type for catch-all arms), literals, `Some`, `Tag`, `NominalWrap`, `Record`, `Tuple`, `Array { elems, rest }`, `Or`.
- **`TypedExprKind` highlights:**
  - *Polymorphism & dispatch:* `Call { callee, args, call_inst }`, `Dispatch { interface, params, method, args }`, `BoxDyn`, `DynCall { mut_local, receiver, slot, args }`, `Reflect { op: Reflection, target, input }`, `Meta { target, value }`.
  - *Closures & HOFs:* `MakeClosure { fn_id, captures }`, `FnValue { target_fn, call_inst, display_name }`, `LoadCapture { index }`, `CallIndirect { mut_local, callee, args }`, `CollectionMap` / `CollectionFilter` / `CollectionFold`.
  - *Nullability & variants:* `UnwrapNullable` (inserted by smart-cast), `OptChain`, `Coalesce`, `MakeVariant`, `Try`, `MatchChecked` (Sprint 1 fast-path for `[#Ok(T) | #Overflow]`), `Match`.
  - *Records, arrays & constants:* `MakeRecord`, `RecordUpdate`, `MakeArray`, `MakeArrayRepeat`, `ConstParam(ConstDim)`, `ConstRef { const_id }`.
  - *Nominal & built-ins:* `WrapNominal`, `UnwrapNominal`, `CtorCall`, `MethodCall`, `MutMethodCall`, `TruncCast`, `TryCast`, `Testing*`.

---

## Resolution, Unification, Rows & Effect Solving

### Type Resolution & Row Flattening (`TypeSubst::resolve`)

`TypeSubst::resolve_depth` ([lib.rs](../../../crates/bf-types/src/lib.rs#L604-L799)) enforces a recursion depth cap of `64` and performs three key normalizations beyond basic union-find chasing:

1. **Nullable flattening:** Re-wraps resolved `Ty::Nullable` via `Ty::nullable` so `Nullable(Var(v))` where `v -> Nullable(T)` collapses immediately to `Nullable(T)`.
2. **Record row flattening & Nominal preservation:** Walks `tail -> Bound -> ...` chains, merging fields without overwriting already-present keys. If the chain hits `RecordRowState::Nominal { def_id, args, const_args, fields: nom_fields }`:
   - If *no* non-optional field outside `nom_fields` was added on top, resolution returns the original `Ty::Nominal { def_id, args, const_args }` — preserving nominal identity across row-polymorphic identity functions (`fn touch[r](x: { a: Int, ..r }) -> { a: Int, ..r }`)!
   - If a record extension (`{ ..x, extra: 1 }`) added a new non-optional field not in `nom_fields`, resolution flattens into an anonymous closed `Ty::Record` containing both sets of fields.
3. **Narrowed variant row merging:** When resolving `Ty::Variant { arms, open_var: Some(oid) }`, if `root = find_variant_row(oid)` is in `variant_narrow_links` with `(parent, excluded)`, it pulls all arms from `parent`'s root *except* tags in `excluded` before merging `root`'s own arms.

### Occurs Check & Exact Unification

- `TypeSubst::occurs` ([lib.rs](../../../crates/bf-types/src/lib.rs#L801-L824)) recursively checks whether variable `id` occurs anywhere inside `self.resolve(ty)` before binding `Var(id) -> other` in `unify_exact`, preventing infinite recursive types.
- `TypeSubst::unify_exact` ([lib.rs](../../../crates/bf-types/src/lib.rs#L872-L1063)) handles structural unification of variables, `IntLit`/`FloatLit` (which bind to any concrete `IntKind`/`FloatKind` or to each other, **not** crossing int↔float), containers, tuples, arrays (via `unify_const_dim`), nominals (same `def_id` + arities), function types (exact `unify_effect_rows` in invariant positions), variants, and records (`unify_records`).

### Rémy-Style Record Row & Nominal-to-Row Unification

`TypeSubst::unify_records` ([lib.rs](../../../crates/bf-types/src/lib.rs#L1066-L1242)) and `TypeChecker::unify_nominal_with_open_row` ([lib.rs](../../../crates/bf-types/src/lib.rs#L10222-L10275)):

```python
# `TypeSubst::unify_records` — crates/bf-types/src/lib.rs#L1066-L1242
def unify_records(subst, fa, ta, fb, tb) -> Ty:
    ra = subst.find_record_row(ta) if ta is not None else None
    rb = subst.find_record_row(tb) if tb is not None else None
    lacks_a = subst.record_row_lacks(ra) if ra is not None else set()
    lacks_b = subst.record_row_lacks(rb) if rb is not None else set()

    common, only_a, only_b = partition_fields(fa, fb)
    for k in common:
        # Optional + required allows `T?` to unify with non-null `T`
        common[k] = subst.unify_record_field(fa[k], fb[k])

    extra_for_b = {}
    for k, va in only_a.items():
        if rb is not None:
            if k in lacks_b: raise RowUnifyErr.LacksViolation(k)
            if not va.optional: extra_for_b[k] = va
            common[k] = va
        elif va.optional:
            common[k] = va          # Closed `b` omits optional field -> null
        else:
            raise RowUnifyErr.MissingField(k)

    extra_for_a = {}
    for k, vb in only_b.items():
        if ra is not None:
            if k in lacks_a: raise RowUnifyErr.LacksViolation(k)
            if not vb.optional: extra_for_a[k] = vb
            common[k] = vb
        elif vb.optional:
            common[k] = vb          # Closed `a` omits optional field -> null
        else:
            raise RowUnifyErr.MissingField(k)

    match (ra, rb):
        case (None, None):
            return Ty.Record(common, tail=None)
        case (a_id, None):
            # Snapshot exact concrete fields of closed `b` on `a_id` so Stage 3
            # specializes omitted vs present optional fields distinctly.
            subst.record_rows[a_id] = RecordRowState.Bound(concrete_snapshot(fb, common), tail=None)
            return Ty.Record(common, tail=None)
        case (None, b_id):
            subst.record_rows[b_id] = RecordRowState.Bound(concrete_snapshot(fa, common), tail=None)
            return Ty.Record(common, tail=None)
        case (a_id, b_id) if a_id == b_id:
            if extra_for_a or extra_for_b:
                raise RowUnifyErr.InfiniteRow()
            return Ty.Record(common, tail=a_id)
        case (a_id, b_id):
            combined_lacks = lacks_a | lacks_b | extra_for_a.keys() | extra_for_b.keys()
            if not extra_for_a and not extra_for_b:
                subst.record_rows[a_id] = RecordRowState.Open(combined_lacks)
                subst.record_rows[b_id] = RecordRowState.Link(a_id)
                return Ty.Record(common, tail=a_id)
            fresh = subst.fresh_record_row(combined_lacks)
            subst.record_rows[a_id] = RecordRowState.Bound(extra_for_a, tail=fresh)
            subst.record_rows[b_id] = RecordRowState.Bound(extra_for_b, tail=fresh)
            return Ty.Record(common, tail=fresh)
```

When `TypeChecker::unify_types` encounters `(Ty::Nominal, Ty::Record { tail: Some(rid) })`:
1. Calls `check_nominal_row_accessible` — **unconditionally rejects `opaque type`** (`E_OPAQUE_ACCESS`), even inside its own module.
2. Verifies the nominal body is `NominalBodyKind::Record` and checks that no non-matched nominal field violates `lacks` on `rid` (`E_ROW_LACKS`).
3. Unifies every field required by `row_fields` via `unify_record_field` (allowing omission only if `req_rf.optional`).
4. Binds `root = find_record_row(rid)` to `RecordRowState::Nominal { def_id, args, const_args, fields }`, preserving nominal identity when the row variable is resolved later.

```mermaid
stateDiagram-v2
    [*] --> Open: "fresh_record_row(lacks)"
    Open --> Open: "add_record_row_lacks / merge open rows"
    Open --> Link: "unified with another open row (no extras)"
    Open --> Bound: "unified with closed record or extras + fresh tail"
    Open --> Nominal: "unify_nominal_with_open_row (non-opaque record)"
    Bound --> Bound: "add_record_row_lacks forwards to tail"
```

### Site-Local Coercion & Type Joining (`coerce_or_error` / `join_types`)

- **`coerce_or_error(from, to, span)`** ([lib.rs](../../../crates/bf-types/src/lib.rs#L10306-L10443)) checks asymmetric site-local coercions in priority order:
  1. `Never -> T` always succeeds.
  2. `T -> T?` recurses to `coerce_or_error(T, inner)` when `from` is not already nullable.
  3. `Fn -> Fn` checks `inout` and arity equality, exact parameter unification (`unify_types`), covariant return coercion (`coerce_or_error`), and **effect subtyping** (`unify_effect_sub(fe, te)` — reporting `E_EFFECT_IN_PURE_FN` on failure).
  4. `Variant -> Variant` checks subset containment of arms (or inserts missing arms into `to`'s open variant row via `add_open_variant_arm`). `CheckedOverflow(T)` converts to closed `[#Ok(T) | #Overflow]` and recurses.
  5. `Concrete -> Concrete` succeeds if `widening::can_widen(hf, ht)`; otherwise emits `E_TYPE_MISMATCH`.
  6. Fallback: calls `unify_types(f, t, span)`, only emitting a generic `E_TYPE_MISMATCH` if `unify_types` did not already emit a more specific error (like `E_ROW_LACKS` or `E_OPAQUE_ACCESS`).
- **`join_types(a, b, span)`** ([lib.rs](../../../crates/bf-types/src/lib.rs#L10445-L10574)) computes symmetric branch joins (`if`/`else`, `match`, array elements, `break` values):
  - `Never` is the identity element.
  - `Nullable` lifts out: `join(T, U?) == join(T, U)?`.
  - Structural `Variant` unions tag sets and joins shared payloads. When both branches have open variant rows, **prefers keeping a narrowed variant row** (`variant_narrow_links.contains_key`) so patterns like `match res { #Empty => #Ok(8080), other => other }` preserve elimination of `#Empty`!
  - Two concrete numerics use `widening::numeric_join` (emitting `E_NO_LOSSLESS_JOIN` if none exists).
  - Fallback: `unify_types`.

---

## Generalization & Instantiation (`FnScheme`)

### Generalization (`generalize_fn_if_polymorphic` — [lib.rs](../../../crates/bf-types/src/lib.rs#L3707-L3808))

A function is generalized into `sig.is_polymorphic = true` with a `FnScheme` iff it has explicit `type_params` OR any free type, const, record-row, variant-row, or open effect-row variable in its parameter types. (Note: a free variable appearing *only* in `ret_ty` without explicit `type_params` does not trigger generalization by itself, preventing dangling unguided return polymorphism.)

When generalized:
1. Collects all free vars across explicit params (resolving through `subst` first), parameter types, and `ret_ty`.
2. **Narrowed variant closure:** For every narrowed variant row `vr` in `all_vrows`, also adds its parent row from `variant_narrow_links[vr]` so parent and child are instantiated together as a linked pair.
3. Snapshots each record row's current `lacks` set and each variant row's optional narrow link into `FnScheme`.

### Instantiation (`instantiate_fn_scheme` — [lib.rs](../../../crates/bf-types/src/lib.rs#L3976-L4135))

```python
# `TypeChecker::instantiate_fn_scheme` — crates/bf-types/src/lib.rs#L3976-L4135
def instantiate_fn_scheme(tc, callee_idx, explicit_type_args, span):
    sig = tc.fn_sigs[callee_idx]
    if not sig.is_polymorphic:
        if explicit_type_args:
            tc.diags.error("E_TYPE_ARITY", ...)
        return ([(is_mut, ty) for _, _, is_mut, ty in sig.params], sig.ret_ty, None)

    # 1. Allocate fresh vars for every quantified type, const, and effect-row var
    tv_map = {v: tc.subst.fresh_var() for v in sig.scheme.type_vars}
    cv_map = {c: tc.subst.fresh_const_var() for c in sig.scheme.const_vars}
    er_map = {e: fresh_copy_of_effect_row(tc.subst, e) for e in sig.scheme.effect_rows}

    # 2. Override explicit call-site args (`id[Int](42)`, `zeros[u8, 64]()`)
    #    Note: Row params are filtered out; only Type and Const accept explicit call-site args.
    non_row = [gp for gp in sig.explicit_params if gp.is_type_or_const()]
    if explicit_type_args:
        check_arity(len(explicit_type_args), len(non_row), "E_TYPE_ARITY")
        for gp, targ in zip(non_row, explicit_type_args):
            bind_override(gp, targ, tv_map, cv_map)

    # 3. Allocate fresh record rows preserving lacks constraints
    rr_map = {r: tc.subst.fresh_record_row(lacks.copy()) for r, lacks in sig.scheme.record_rows}

    # 4. Two-phase variant row instantiation:
    #    Phase A: unlinked (root) variant rows with substituted arm payload types
    vr_map = {}
    for v, link in sig.scheme.variant_rows:
        if link is None:
            inst_arms = subst_arms(tc.subst.variant_rows[v], tv_map, cv_map, rr_map, vr_map, er_map)
            vr_map[v] = tc.subst.insert_open_variant_row(inst_arms)
    #    Phase B: narrowed variant rows linked to the freshly instantiated parent
    for v, link in sig.scheme.variant_rows:
        if link is not None:
            parent, excluded = link
            mapped_parent = vr_map.get(parent, parent)
            vr_map[v] = tc.subst.fresh_narrowed_variant_row(mapped_parent, excluded.copy(), {})

    # 5. Substitute params & ret_ty and record CallInst for Stage 3 Monomorphizer
    inst_params = [(is_mut, apply_scheme_subst(ty, ...)) for _, _, is_mut, ty in sig.params]
    inst_ret = apply_scheme_subst(sig.ret_ty, ...)
    return (inst_params, inst_ret, CallInst(tv_map, cv_map, rr_map, vr_map, er_map))
```

---

## Nominal, Opaque, Alias Resolution & Visibility

- **Type resolution priority (`resolve_type_expr` — [lib.rs](../../../crates/bf-types/src/lib.rs#L5897-L6298)):**
  1. `Meta` (zero args) → `meta::meta_ty()`.
  2. Two-segment `T::Assoc` where `T` is in `type_param_scope.type_vars` → `self.projection(v, assoc)`.
  3. Active generic type parameter in `type_param_scope.type_vars`.
  4. Transparent `alias` (`lookup_alias_path` + `expand_alias` with `alias_expanding` stack detecting `E_CYCLIC_ALIAS`).
  5. Nominal `type` / `opaque type` (`lookup_nominal_path` + `split_nominal_type_args`).
  6. Built-in generic & primitive types (`Vec`, `Map`, `RawPtr` — requires concrete nominal or primitive target else `E_RAW_PTR`, OS handles, `Thread`/`Inbox`/`Reply`, `Weak` — validates target via `check_weak_target`, `RawVal`, `Range*`, integer/float/scalar primitives).
  7. Variant type expressions: closed 2-arm `[#Ok(T) | #Overflow]` is special-cased to `Ty::CheckedOverflow(T)`; explicit `| ..r` tails are recorded in `explicit_open_variant_rows` so Stage 3 keeps them open.
- **Visibility enforcement:** Cross-module qualified lookups (`mod::Type`, `mod::alias`, `mod::CONST`, `mod::fn`, `Type.assoc`) check `module_exports` first (honoring `pub use` re-exports), then fall back to private tables and emit `E_PRIVATE_ITEM` when `src_mod != cur_module_id`.
- **Opaque & function-type operator guards:**
  - `check_nominal_internals_accessible` ([lib.rs](../../../crates/bf-types/src/lib.rs#L5612-L5628)): rejects construction, field read/write, `.inner()`, and pattern destructuring of foreign `opaque type` (`E_OPAQUE_ACCESS`).
  - `check_not_foreign_opaque_for_op` ([lib.rs](../../../crates/bf-types/src/lib.rs#L5647-L5666)) & `find_foreign_opaque` ([lib.rs](../../../crates/bf-types/src/lib.rs#L5731-L5768)): walks composite types to reject `==`/`!=` (`E_OPAQUE_EQUALITY`) and `hash` (`E_OPAQUE_HASH`) on foreign opaques, **explicitly stopping at `Ty::Weak(_)`** because weak pointers compare/hash by identity only.
  - `check_not_fn_type_for_op` ([lib.rs](../../../crates/bf-types/src/lib.rs#L5669-L5679)) & `contains_fn_type_inner`: rejects `==`/`!=`/`hash` on any type transitively containing a function/closure, using a `seen: HashSet<NominalDefId>` set to terminate on recursive nominal ADTs/records while also exempting `Ty::Weak(_)`.

---

## Effect Row Inference, Closures & Purity Enforcement

```mermaid
stateDiagram-v2
    [*] --> Open: "effect fn / effect<e> fn"
    [*] --> Closed: "fn (empty) or effect<io> fn"
    Open --> Open: "add_effect_to_row / unify_effect_sub(closed, open)"
    Open --> Link: "unify_effect_sub(open, closed_superset) or unify_effect_rows"
    Closed --> Link: "unify_effect_rows(same_set)"
```

- **Exact vs Subtype Effect Solving:**
  - `TypeSubst::unify_effect_rows` ([lib.rs](../../../crates/bf-types/src/lib.rs#L317-L363)) enforces exact equality in invariant positions (e.g., `Vec[fn() -> Int]`).
  - `TypeSubst::unify_effect_sub(actual, expected)` ([lib.rs](../../../crates/bf-types/src/lib.rs#L367-L407)) enforces `actual <= expected` at call/coercion sites: a pure `fn` (`Closed({})`) can pass into `effect<io> fn` (`Closed({Io})`) or `effect<e> fn` (`Open(e)`), propagating `actual`'s concrete tags into `e` without forcing `e` closed. Conversely, passing an open `actual` into a closed `expected` links `actual -> expected` so `actual` can never accumulate forbidden effects later.
- **Pure-Capable Higher-Order Functions (`check_user_fn_call_inner` — [lib.rs](../../../crates/bf-types/src/lib.rs#L9386-L9544)):**
  - A callee marked `effect fn` is classified `is_pure_capable_hof` if `!sig.effect_param_vars.is_empty()` AND `fn_own_concrete_effects(callee_id).is_empty()`.
  - Pure callers may invoke a pure-capable HOF *provided* `collect_fn_arg_effects` finds no concrete effects and no open effect rows in any callback argument; any concrete callback effects are recorded directly onto the caller (`record_direct_effect`).
- **Closure Lifting & Capture Chaining (`check_closure_expr` — [lib.rs](../../../crates/bf-types/src/lib.rs#L6729-L6949)):**
  - Saves/restores `next_local_id`, `cur_ret_ty`, `smart_casts`, and shadow tracking so closure locals start cleanly at `LocalId(0)`.
  - `lookup_local_or_capture` ([lib.rs](../../../crates/bf-types/src/lib.rs#L6473-L6527)) checks `found_idx >= cur_scope_floor()`. If outer, walks every intervening `ClosureFrame`, appending `CaptureSource::OuterLocal` in the outermost closure and `CaptureSource::OuterCapture(prev_idx)` in nested closures (deduplicated via `capture_by_origin`).
  - Only parameter 0 of a closure may be `mut`, and *only* when bidirectional `expected` is `Ty::Fn { inout: true, .. }` (used internally for `IndexMut` callbacks); all other `mut` closure params fail with `E_INVALID_CLOSURE_PARAM`.
  - Lifts each closure into a synthetic `__closure_<id>` `FnSig` + `lifted_closures` entry and returns `TypedExprKind::MakeClosure`.
- **Shadowing Warnings (`register_shadow_check` / `emit_shadow_warnings` — [lib.rs](../../../crates/bf-types/src/lib.rs#L6402-L6434), [lib.rs](../../../crates/bf-types/src/lib.rs#L6951-L6963)):**
  - `W_SHADOW_IMPORT` fires immediately when a local shadows a non-`std` imported module alias.
  - `W_SHADOW_OUTER_MUT` is deferred until function exit: it only warns if an inner `let x` shadowed an outer `mut x` *and* the outer `mut x` is subsequently read/mutated after the inner block exits.

---

## Expression Checking & Method Dispatch Tiers

### `check_method_call` Multi-Tier Dispatch ([lib.rs](../../../crates/bf-types/src/lib.rs#L9546-L9906))

```mermaid
flowchart LR
    MC["receiver.method[T](args)"] --> T0{"TypeRef receiver\n(not const)?"}
    T0 -- "Yes" --> ASSOC["Interface qualified / From.from\n/ check_assoc_call"]
    T0 -- "No" --> MOD{"Unbound Ident\nmodule prefix?"}
    MOD -- "Yes" --> MODCALL["std::meta / std::__os / io / testing\n/ lookup_module_fns"]
    MOD -- "No" --> RECV["Check receiver ONCE\n(+ collection_hints & audit_receivers)"]
    RECV --> OS["os_call / concurrent_method"]
    OS --> IMUT{"receiver is Index\n+ mutating method?"}
    IMUT -- "Yes" --> CB["Desugar to index_modify(idx, fn(mut $slot) { ... })"]
    IMUT -- "No" --> F1["Tier 1: probe_callable_record_field -> CallIndirect"]
    F1 --> CAST["trunc_to_* / try_to_*"]
    CAST --> IFACE["interface_call"]
    IFACE --> BI["check_builtin_method"]
    BI --> UFCS["UFCS lookup_fn_candidates\n+ resolve_fn_overload"]
    UFCS --> ERR["E_UNKNOWN_METHOD"]
```

Non-obvious edge cases in expression & call checking:
- **Parser ambiguity `fns[i](arg)` (`check_call` — [lib.rs](../../../crates/bf-types/src/lib.rs#L9126-L9141), [lib.rs](../../../crates/bf-types/src/lib.rs#L9282-L9293)):** Because `[...]` before `(` parses as explicit `type_args`, when `callee` is a lexical variable or general expression with a single `type_arg`, `type_arg_as_index_expr` converts it back into `check_index_expr(callee, idx)` followed by `check_indirect_call`.
- **Nested `IndexMut` desugaring ([lib.rs](../../../crates/bf-types/src/lib.rs#L9695-L9775)):** Because user-defined `Index.index` returns a value, calling a mutating method (built-in mutator like `push`/`insert` or any interface method with `mut` first param) on `container[i].push(v)` synthesizes an in-out closure `fn(mut $slot) { $slot.push(v) }` and dispatches to `index_modify(i, callback)` (or emits `E_INDEX_MUT`).
- **Inbox escape & direct pass-through:** `check_expr` ([lib.rs](../../../crates/bf-types/src/lib.rs#L7146-L7175)) rejects any expression evaluating to `Ty::Handle(HandleKind::Inbox, ..)` with `E_INBOX_ESCAPE`, *except* `check_user_fn_call_inner` bypasses the wrapper (`check_expr_inner`) when passing a local inbox directly to an `Inbox` parameter (e.g., helper methods on the owning worker).
- **Dynamic trait object boxing (`BoxDyn`):** Whenever `expected` resolves to `Ty::Concrete(HirType::Dyn(_))` and the expression's type differs (and is not `Never`), `check_expr` automatically wraps it in `TypedExprKind::BoxDyn`.
- **Operator interface overrides (`check_binary` — [lib.rs](../../../crates/bf-types/src/lib.rs#L8598-L8721)):** Non-null `==`/`!=` probes `interface_call(..., "eq", ...)` before falling back to structural equality (inverting with `Not` for `!=`); `<`/`<=`/`>`/`>=` probes `interface_call(..., "cmp", ...)` and desugars the returned `#Less | #Equal | #Greater` variant into a 3-arm `TypedExprKind::Match` producing `Bool`.

---

## Key Call-Stacks

### 1. `check_modules` (End-to-End Multi-Module Pipeline)

```text
bf_types::check_modules(modules, diags)                         [lib.rs#L2201]
  └─ check_inputs(modules, diags, None, None)                   [lib.rs#L2237]
       ├─ check_pass(..., collection_hints={})                  [lib.rs#L2265]
       │    ├─ interfaces::expand_implementations(modules)      [interfaces.rs]
       │    └─ TypeChecker::run_modules(&inputs)                [lib.rs#L2476]
       │         ├─ seed_builtin_iter_defs()                    [lib.rs#L2377]
       │         ├─ Pass 0: collect items + bind assoc_fns      [lib.rs#L2480]
       │         ├─ Pass 0.5: resolve_all_uses(&use_asts)       [lib.rs#L3190]
       │         ├─ Pass 1: expand_alias / resolve_nominal_body [lib.rs#L2692]
       │         │          validate_repr / ensure_const_evaluated
       │         │          resolve fn sigs / validate_foreign
       │         │          validate_overload_collisions / check_impls
       │         ├─ Pass 2: compute_call_sccs(&fn_asts)         [lib.rs#L3593]
       │         │          check_block(&f_ast.body) per fn     [lib.rs#L7004]
       │         │          generalize_fn_if_polymorphic        [lib.rs#L3707]
       │         │          W_UNMATCHED_TAG scan                [lib.rs#L3080]
       │         ├─ Pass 3: effect fixed-point + ceiling check  [lib.rs#L3107]
       │         ├─ Pass 4: mono::Monomorphizer::run(...)       [lib.rs#L3179]
       │         └─ Pass 5: aliasing::check_program_aliasing    [lib.rs#L3185]
       └─ (if trial.has_errors() && !hints.is_empty())
            └─ check_pass(..., collection_hints=hints)          [lib.rs#L2261]
```

### 2. `unify_types` (Nominal-Row, Record-Row & Structural HM Unification)

```text
TypeChecker::unify_types(a, b, span)                            [lib.rs#L10173]
  ├─ subst.resolve(a), subst.resolve(b)                         [lib.rs#L600]
  ├─ [Nominal vs open Record]
  │    └─ unify_nominal_with_open_row(def_id, args, cargs, ...) [lib.rs#L10222]
  │         ├─ check_nominal_row_accessible(def_id)             [lib.rs#L5632]
  │         ├─ instantiate_nominal_body(def_id, args, cargs)    [lib.rs#L5551]
  │         ├─ check lacks & subst.unify_record_field(...)      [lib.rs#L1244]
  │         └─ subst.record_rows[root] = RecordRowState::Nominal
  ├─ [Record vs Record]
  │    └─ subst.unify_records(fa, ta, fb, tb)                   [lib.rs#L1066]
  │         └─ (on RowUnifyErr::LacksViolation -> E_ROW_LACKS)
  └─ [All other pairs]
       └─ subst.unify_exact(&ra, &rb)                           [lib.rs#L872]
            ├─ [Var] -> subst.occurs(id, &other)                [lib.rs#L801]
            ├─ [Array/Nominal consts] -> subst.unify_const_dim  [lib.rs#L414]
            ├─ [Fn] -> subst.unify_effect_rows(ea, eb)          [lib.rs#L317]
            └─ [Variant] -> merge arms + link/close variant_rows
```

### 3. `check_expr` (Bidirectional Checking, Smart-Cast, Dispatch & Boxing)

```text
TypeChecker::check_expr(expr, expected)                         [lib.rs#L7146]
  ├─ check_expr_inner(expr, expected)                           [lib.rs#L7177]
  │    ├─ os_reference(expr, expected)                          [os.rs]
  │    ├─ [Ident] -> lookup_local_or_capture -> maybe_apply_smart_cast
  │    ├─ [Binary] -> check_binary (And/Or refinements, eq/cmp interface, join_numeric)
  │    ├─ [Call] -> check_call                                  [lib.rs#L8985]
  │    │    ├─ TypeRef -> check_nominal_tuple_ctor              [lib.rs#L9298]
  │    │    ├─ std::* / Path -> os_call / meta_call / check_io_call / lookup_module_fns
  │    │    ├─ lexical var -> (fns[i](x) disambig) -> check_indirect_call [lib.rs#L8724]
  │    │    └─ user fn -> check_overloaded_call_candidates      [lib.rs#L8842]
  │    │         └─ check_user_fn_call_inner                    [lib.rs#L9386]
  │    │              ├─ instantiate_fn_scheme                  [lib.rs#L3976]
  │    │              ├─ coerce_or_error / unify_types          [lib.rs#L10306]
  │    │              └─ solve_projections + HOF effect propagation
  │    ├─ [MethodCall] -> check_method_call (multi-tier)        [lib.rs#L9546]
  │    └─ [If] -> analyze_cond_refinements_in_scope -> branch smart_casts -> join_types
  ├─ record_editor_type(expr.span, &value.ty)                   [lib.rs#L6436]
  ├─ (if resolved ty is Handle(Inbox) -> E_INBOX_ESCAPE)        [lib.rs#L7150]
  └─ (if expected is Concrete(Dyn) -> wrap TypedExprKind::BoxDyn) [lib.rs#L7161]
```
