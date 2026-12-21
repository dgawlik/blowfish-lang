# Flow 03: Type Checking, Reflection & Monomorphization (Stages 2–3)

## Executive Brief

This document traces the complete cross-crate journey of a parsed Blowfish multi-module program (`&[ModuleInput]` from `bf-syntax`) through **Stage 2** (`bf-types` Hindley-Milner type, row, pattern, interface, and effect inference), **Stage 3** (`bf-types::mono` worklist monomorphization and compile-time `std::meta` reflection expansion), **layout finalization** (`bf-hir`), and **Pass 5** (`bf-types::aliasing` root-`LocalId` exclusivity verification).

- **Entry Point:** [`bf_types::check_modules`](../../crates/bf-types/src/lib.rs#L2201-L2203) (or [`analyze_modules`](../../crates/bf-types/src/lib.rs#L2213-L2217) for IDE hover / [`audit_receivers`](../../crates/bf-types/src/lib.rs#L2222-L2235) for capability auditing), all routing through [`check_inputs`](../../crates/bf-types/src/lib.rs#L2237-L2263).
- **Output:** A fully concrete, layout-finalized, aliasing-verified [`bf_hir::HirProgram`](../../crates/bf-hir/src/lib.rs#L510-L570) with **zero** remaining type variables, row variables, const generics, deferred interface dispatches, or `std::meta` reflection nodes.
- **Companion Component Docs:**
  - [Typechecker Core](../components/types/typechecker-core.md)
  - [Interfaces, Coherence & Dynamic Dispatch](../components/types/interfaces.md)
  - [Pattern Typing, Row Narrowing & Maranget Exhaustiveness](../components/types/patterns.md)
  - [Metadata & Monomorphized Reflection](../components/types/meta-and-reflection.md)
  - [Stage 3 Monomorphizer](../components/types/monomorphizer.md)
  - [Stage 3 Typed HIR & Hybrid Memory Layout](../components/types/bf-hir.md)
  - [Aliasing Verification & UFCS Overload Subsumption](../components/types/aliasing-and-overload.md)
  - [Strings, HTTP & JSON Stdlib](../components/stdlib/text-http-and-json.md)

> [!IMPORTANT]
> **Key Cross-Stage Invariants:**
> 1. **Interface impls become ordinary functions before HM runs:** `interfaces::expand_implementations` desugars every `impl` block into synthetic `$impl{head}_{method}` AST functions prior to Pass 0 so impl methods get standard Tarjan SCC generalization, monomorphization, borrow inference, and Perceus RC.
> 2. **Flat nullability (`T?? == T?`) across Stages 2 and 3:** `Ty::nullable` and `HirType::nullable` collapse nested optionals identically; generic optional fields `f?: T` instantiated with `U?` flatten silently.
> 3. **Tie-the-knot + whole-program layout patching:** `Monomorphizer::intern_nominal` caches a placeholder `HirTypeDef` *before* finalizing fields/arms to break recursive nominal cycles, and `bf_hir::finalize_program_layouts` runs a monotone fixed-point followed by `patch_type_refs` so every embedded `HirNominalRef` carries exact `size`, `align`, `is_boxed`, `has_rc`, and `uses_null_niche`.
> 4. **Zero reflection in HIR or IR:** Every `std::meta::*` structural operation (`dispatch`, `try_build_fields`, `visit_variant`, etc.) expands completely into ordinary `HirExpr` nodes during Stage 3, inheriting exact post-mono effect closure, aliasing checks, and Perceus RC.

---

## 1. End-to-End Stage 2 → Stage 3 Pipeline Architecture

```mermaid
flowchart TD
    AST["Parsed &[ModuleInput] (bf-syntax)"] --> CI["bf_types::check_inputs()"]
    CI --> CP["check_pass(modules, collection_hints={})"]
    CP --> EXP["interfaces::expand_implementations()\nParse PRELUDE, cycle-check supers, desugar $impl{h}_{m}"]
    EXP --> SEED["TypeChecker::seed_builtin_iter_defs()\n6 nominal iterators in ModuleId(0)"]

    SEED --> P0["Pass 0: Item Registration\nRegister interfaces, nominal stubs, aliases, consts, fn stubs\nPopulate module_exports & assoc_fns (fn Type.func)"]
    P0 --> P05["Pass 0.5: Fixed-Point resolve_all_uses()\nConverge pub use chains, seed io/testing, guard std::__os"]
    P05 --> P1["Pass 1: Declarations, Constants & Signatures\nEager alias cycle check, nominal bodies + validate_repr,\nconst DFS eval, fn sigs, validate_overload_collisions, check_impls"]
    P1 --> P2["Pass 2: Tarjan Call SCCs (compute_call_sccs)\nCallee-first check_block, HM/row/effect unification,\nMaranget exhaustiveness + open-variant narrowing,\ngeneralize_fn_if_polymorphic, W_UNMATCHED_TAG"]
    P2 --> P3["Pass 3: Inter-Procedural Effect Fixed-Point\nPropagate inferred_effects over call_graph, verify E_EFFECT_CEILING"]
    P3 --> P4["Pass 4: Stage 3 Monomorphizer::run()\nPhases 0-6: worklist spec, intern_nominal, mono/reflect.rs,\nselect_impl / dyn vtables, post-mono effects, FnId remap"]
    P4 --> FIN["bf_hir::finalize_program_layouts()\nInline-cycle DFS, 32B threshold, null niche, patch_type_refs"]
    FIN --> P5["Pass 5: aliasing::check_program_aliasing()\ncheck_place (E_MUT_REQUIRED), root-LocalId & sibling checks (E_MUT_ALIAS)"]

    P5 --> RETRY{"Speculative Pass 1 had errors\nAND pending_collections resolved\nto non-empty collection_hints?"}
    RETRY -- "Yes (once)" --> CP2["Discard trial diags & re-run check_pass(collection_hints)"]
    CP2 --> HIR["Concrete, Verified HirProgram"]
    RETRY -- "No" --> HIR
```

---

## 2. Stage 2: Multi-Module Type, Row, Pattern & Effect Inference (`bf-types`)

### 2.1 Speculative Two-Pass Collection-Shape Retry (`check_inputs`)

Source: [`check_inputs`](../../crates/bf-types/src/lib.rs#L2237-L2263), [`check_pass`](../../crates/bf-types/src/lib.rs#L2265-L2374)

A worker closure inside `spawn` may call `.map`, `.filter`, or `.fold` on an inbox payload whose type is still an unconstrained `Ty::Var` until a later `worker.send(...)` constrains it to `Vec[T]` or `[T; N]`. During Pass 1, `check_method_call` records each unresolved collection-combinator site in `pending_collections`. After `TypeChecker::run_modules` finishes Pass 1:
1. `check_pass` resolves every entry in `pending_collections` against the final `TypeSubst`, building `collection_hints: HashMap<Span, Option<usize>>` (`Some(n)` for `[T; n]`, `None` for `Vec[T]`).
2. If the trial `DiagnosticBag` has errors **and** `collection_hints` is non-empty, `check_inputs` discards the speculative trial diagnostics and re-runs `check_pass` once with `collection_hints` populated (allocating fresh element `Ty::Var`s so full bidirectional sender/callback unification still executes).

### 2.2 Pre-Check Interface Expansion & Passes 0–1

1. **`interfaces::expand_implementations`** ([`interfaces.rs#L119-L364`](../../crates/bf-types/src/interfaces.rs#L119-L364)):
   - Parses the embedded 7-interface `PRELUDE` (`From[S]`, `Eq`, `Ord`, `Display`, `Hashable`, `Index[Idx]`, `IndexMut[Idx]`) with `owner = None` (foreign for orphan checks).
   - Validates user `InterfaceDecl`s (no method `assoc_type`, no duplicate members, no cyclic super-interfaces via DFS, exact super-interface arities).
   - Desugars every `ImplDecl` into synthetic `Item::Fn` definitions named `$impl{head_id}_{method}`, prepending impl generic parameters onto method generics. Default methods record `Method.default_module = owner` so their bodies retain lexical visibility of their defining interface's module.
2. **Pass 0 — Item Registration** ([`lib.rs#L2480-L2690`](../../crates/bf-types/src/lib.rs#L2480-L2690)):
   - Seeds 6 built-in nominal iterators (`VecIter[T]`, `ArrayIter[T, const N]`, `BytesIter`, `StrIter`, `CharIndices`, `RangeIter[T]`) in `ModuleId(0)` and records `interfaces.builtin_count` (used later to distinguish built-in vs local user nominals in orphan checks).
   - Registers all `type` / `opaque type` placeholders (allocating fresh `Ty::Var`, `ConstDim::Var`, and `RecordRowState::Open` IDs for explicit generic params), `alias` ASTs, `const` ASTs, `fn` stubs, `module_exports` (merging overloaded `pub fn`s under `ResolvedImport::Fns(Vec<FnId>)`), and associated functions `fn Type.func` (rejecting foreign-module `Type` with `E_ASSOC_FOREIGN_TYPE`).
3. **Pass 0.5 — Fixed-Point `use` / `pub use` Resolution** ([`resolve_all_uses`](../../crates/bf-types/src/lib.rs#L3190-L3436)):
   - Pre-seeds `io -> ["std", "io"]` and `testing -> ["std", "testing"]` per module.
   - Iterates to a fixed point so multi-hop `pub use` re-export chains converge before reporting `E_PRIVATE_ITEM`, `E_UNKNOWN_IMPORT`, or `E_UNKNOWN_MODULE`.
   - Enforces the `std::__os` boundary (non-`std::*` modules receive `E_PRIVATE_ITEM`).
4. **Pass 1 — Declarations, Constants, Overloads & Coherence** ([`lib.rs#L2692-L2875`](../../crates/bf-types/src/lib.rs#L2692-L2875)):
   - Eagerly expands every `alias` with dummy arguments so unreferenced cycles still fail with `E_CYCLIC_ALIAS`.
   - Resolves `NominalBodyKind` (`Record`, `Adt`, `Newtype`) and validates FFI layouts (`ffi::validate_repr`).
   - Evaluates module `const`s in dependency DFS order (`ensure_const_evaluated`).
   - Resolves function signatures, dual-binding bare lowercase row params (`[e]`) into `effect_rows` so they work in `effect<e> fn(...)`, and recording `effect_ceiling` (`None` if open).
   - Runs `validate_overload_collisions` ([`lib.rs#L3492-L3557`](../../crates/bf-types/src/lib.rs#L3492-L3557)) via `overload::receiver_signatures_collide` (mutually subsuming first parameters collide with `E_DUPLICATE_FN` / `E_IMPORT_COLLISION`).
   - Runs [`TypeChecker::check_impls`](../../crates/bf-types/src/interfaces.rs#L534-L734):
     - **RFC-2451 ordered orphan rule:** For prelude/foreign interfaces, scans `[Self, arg_0, ...]` left-to-right stopping at the first uncovered `Ty::Var(_)`; rejects open record rows and requires a local nominal (`def_id >= builtin_count`) before any uncovered param (`E_ORPHAN_IMPL`).
     - **Specialization & coherence:** Compares impl head tuples using shared `(tv, cv)` maps in `bindings`/`includes`. Mutual subsumption fails with `E_DUPLICATE_IMPL`; specialization (`general` includes `special`) requires matching associated types (`E_ASSOC_TYPE_OVERRIDE`).
     - **Super-interface & associated-type bounds:** Checks every super-interface and associated-type bound against explicit `Head`s or `builtin_bound`, computes transitive `Registry.bounds[fn_idx]`, and verifies every `$impl` signature against `method.contract`.

### 2.3 Pass 2: Tarjan Call SCCs, HM + Row + Effect Unification & Maranget Exhaustiveness

Source: [`lib.rs#L2877-L3105`](../../crates/bf-types/src/lib.rs#L2877-L3105), [`compute_call_sccs`](../../crates/bf-types/src/lib.rs#L3593-L3705), [`unify_records`](../../crates/bf-types/src/lib.rs#L1066-L1242), [`patterns.rs`](../../crates/bf-types/src/patterns.rs)

1. **Callee-First Tarjan SCC Ordering (`compute_call_sccs`):**
   - Builds the static call graph over all functions and computes strongly connected components in reverse topological order so callees are generalized into `FnScheme` before callers instantiate them.
   - **Critical `std::meta` workaround ([`lib.rs#L10680-L10854`](../../crates/bf-types/src/lib.rs#L10680-L10854)):** `collect_called_refs_in_expr` queries `meta::reflection_arity` and skips static visitor-identifier operands to `std::meta::*` calls (e.g., `meta.try_build_fields[T](val, decode_field)`). Without this skip, `from_value` ↔ `decode_record` ↔ `decode_field` would collapse into one mutual-recursion SCC, preventing `from_value` from generalizing before `decode_field` calls `from_value[FieldTy]`!
   - **Const-generic pre-generalization:** Functions with explicit `const` parameters and full annotations are pre-generalized *before* checking their SCC so self-recursive dimension changes (`N + 1`) instantiate fresh const vars and surface cleanly as `E_POLY_RECURSION` in Stage 3.
2. **HM + Rémy Record Row/Lacks + Nominal-to-Row Unification:**
   - `TypeSubst::unify_exact` runs `occurs` checks and unifies concrete types, `IntLit`/`FloatLit` (which never cross int↔float), containers, const dims (`unify_const_dim`, deferring symbolic equalities to `deferred_const_eqs`), and invariant `Ty::Fn` effect rows (`unify_effect_rows`).
   - `TypeSubst::unify_records` partitions fields into `(common, only_a, only_b)`, checks `lacks` sets (`RowUnifyErr::LacksViolation` → `E_ROW_LACKS`), allows optional fields (`f?: T`, flattened to `Nullable(T)`) to unify with non-null `T` or be omitted on closed records, and snapshots exact concrete fields when binding an open row to a closed record so Stage 3 specializes omitted vs present optional fields distinctly.
   - `TypeChecker::unify_nominal_with_open_row` ([`lib.rs#L10222-L10275`](../../crates/bf-types/src/lib.rs#L10222-L10275)) unconditionally rejects `opaque type` (`E_OPAQUE_ACCESS`), verifies non-matched nominal fields against `lacks`, and binds the row root to `RecordRowState::Nominal { def_id, args, const_args, fields }` so `TypeSubst::resolve` preserves nominal identity across row-polymorphic identity functions.
3. **Effect Subtyping & Pure-Capable HOFs:**
   - `coerce_or_error` uses `TypeSubst::unify_effect_sub(actual, expected)` so pure `fn` (`Closed({})`) coerces into `effect<io> fn` or `effect<e> fn`, propagating concrete tags into open `e` without sealing it.
   - An `effect fn` whose own concrete effects are empty (`fn_own_concrete_effects == {}`) and that carries `effect_param_vars` is a **pure-capable HOF**: pure callers may invoke it when every callback argument is pure, inheriting only the callbacks' concrete effects.
4. **Maranget Pattern-Matrix Exhaustiveness & Open-Variant Row Narrowing (`patterns.rs`):**
   - `check_general_match` ([`patterns.rs#L1171-L1374`](../../crates/bf-types/src/patterns.rs#L1171-L1374)) checks each arm sequentially with `(matrix, null_handled, eliminated_tags)`. Only **unguarded** arms update `null_handled`, `eliminated_tags` (requiring every payload sub-pattern of `#Tag(...)` to be irrefutable), and `matrix`.
   - Or-pattern alternatives (`p1 | p2`) share identical `LocalId`s via `reuse_ids: Some(&id_map)` and must bind identical variable sets, mutability flags, and exact types (`E_OR_PATTERN_BINDINGS`).
   - When a catch-all binding `other` follows unguarded tag arms, `narrow_variant_ty` ([`patterns.rs#L1653-L1673`](../../crates/bf-types/src/patterns.rs#L1653-L1673)) allocates a linked narrowed row via `fresh_narrowed_variant_row(open_var, eliminated, rem)` and tags the binding with `narrow_to: Some(narrowed)`.
   - Before running `find_missing_witness`, matches without a catch-all automatically seal inferred open variants (`close_variant_row`) — both at the top level and inside `#Msg(open_variant)` mailbox protocols — unless the row was explicitly annotated `[..r]`.
   - `is_useful` (`W_UNREACHABLE_PATTERN`) and `find_witness_vec` (`E_NON_EXHAUSTIVE_MATCH`) run Maranget matrix specialization, halting expansion when column 0 is all `Wild` (preventing infinite recursion on recursive nominal ADTs) and capping fixed-array expansion at length 64.
5. **Generalization & Pass 3 Effect Closure:**
   - At the end of each SCC, unresolved `mailbox_defaults` default to `Unit` (unless aliased to an explicit generic param), and `generalize_fn_if_polymorphic` snapshots free type/const/record-row/variant-row (plus narrowed-variant parent links)/effect-row vars into `FnScheme`.
   - **Pass 3** ([`lib.rs#L3107-L3161`](../../crates/bf-types/src/lib.rs#L3107-L3161)) computes the fixed-point union of `inferred_effects` over `call_graph` and checks both interface contract ceilings and explicit `effect<...>` ceilings (`E_EFFECT_CEILING`).

### 2.4 `std::meta` Reflection Checking (`meta.rs`)

Source: [`meta::meta_call`](../../crates/bf-types/src/meta.rs#L155-L508), [`meta::field_info`](../../crates/bf-types/src/meta.rs#L509-L608)

- **Metadata queries (`info`, `name`, `type_name`, `doc`, `module_info`, `field_info`):** Static targets (module, interface, alias, non-overloaded fn) intern a `Descriptor` into `rodata_consts` (`$meta{id}`) immediately as `TypedExprKind::ConstRef`. Type/value queries defer to `TypedExprKind::Meta { target, value }` for post-mono resolution (handling generics and `dyn` slot-0 lookups). `field_info` enforces the opaque guard (`!is_opaque || defn.module_id == cur_module_id`) and constant-folds literal keys so unused field descriptors never enter `.rodata`.
- **Structural reflection ops (`dispatch`, `try_build_fields`, `try_map_fields`, `fold_fields`, `visit_variant`, `build_variant`, etc.):**
  - Validates closure restrictions (`try_*` and 1-arg `dispatch[T]` forbidden inside closures), verifies enclosing function return type is a closed `>= 2`-arm variant with `#Ok(val)` for `try_*`, validates `dispatch` literal table keys (`via`/`lift` mutually exclusive), rejects `mut` args, records `reflection_modules.insert(cur_module_id)`, and emits `TypedExprKind::Reflect { op, target, input }`.

---

## 3. Stage 3: Monomorphization, Reflection Expansion & Layout Finalization

### 3.1 Six-Phase `Monomorphizer::run` Pipeline

Source: [`Monomorphizer::run`](../../crates/bf-types/src/mono.rs#L125-L391)

1. **Phase 0:** Finalize Stage 2 `.rodata` constants (`const_count` offset).
2. **Phase 1 (Seeding):** Enqueue every non-polymorphic, non-closure function — **skipping** private functions inside `reflection_modules` (non-root) so unused codec helpers (like `encode_i128` when no `i128` is serialized) are never emitted.
3. **Phase 2 (Worklist Drain):** Pop `PendingMono(orig_idx, fn_id, name, subst, depth)` and run [`specialize_function`](../../crates/bf-types/src/mono.rs#L776-L870):
   - Enforces polymorphic recursion & type-size safety budgets in [`enqueue_specialization`](../../crates/bf-types/src/mono.rs#L413-L460): `MAX_MONO_DEPTH = 64`, `MAX_TYPE_NODES = 1024`, `MAX_TYPE_DEPTH = 256` → `E_POLY_RECURSION`.
   - Naming convention: first specialization (`spec_num == 0`) keeps exact `base_name`; subsequent specializations use `{base_name}$mono{k}`.
   - Checks all transitive generic bounds (`tc.interfaces.bounds[orig_idx]`) against `select_impl` / `builtin_bound` (`E_UNSATISFIED_BOUND`) and evaluates all `deferred_const_eqs` under `subst.const_vars` (`E_TYPE_MISMATCH`).
   - Finalizes types (`finalize_ty`), calling [`intern_nominal`](../../crates/bf-types/src/mono.rs#L875-L989) with tie-the-knot memoization (`nominal_cache[key] = new_id` + placeholder `HirTypeDef` *before* recursing into fields/arms).
   - Expands `TypedExprKind::Reflect` via [`mono/reflect.rs`](../../crates/bf-types/src/mono/reflect.rs#L607-L790), resolves deferred `TypedExprKind::Dispatch` via `select_impl` / builtin fallbacks, and builds `FnValue` and `dyn` vtable adapters (`dyn_adapter`, `builtin_adapter`, and two-phase `finish_mut_adapter` for `mut self` reboxing).
4. **Phase 2.5 (Post-Mono Effect Closure):** Fixed-point propagates `HirFunction.effects` across all concrete `edges: Vec<(FnId, FnId)>` (which now include resolved `Dispatch` targets, reflection visitors, and spawned closures) and enforces pure-fn, interface-tag, and explicit `effect_ceiling` rules ([`mono.rs#L206-L265`](../../crates/bf-types/src/mono.rs#L206-L265)).
5. **Phase 3 (Deterministic `FnId` Remapping):** Orders functions deterministically as `[orig_to_out_ids[0]..., orig_to_out_ids[1]..., ..., adapter_out_ids...]` and rewrites every `Call.callee`, `MakeClosure.fn_id`, `MakeClosure.vtable`, and `FnValue.fn_id` via [`remap_fn_ids_in_block`](../../crates/bf-types/src/mono.rs#L3069-L3438).
6. **Phase 4–6:** Specializes `testing.expect_exit` thunks (draining any newly triggered worklist items), validates `main` signature (`0` params or `args: Vec[Str]`; return `Unit`, `Never`, `i32`, `i64`, or `#Ok(())`-armed variant), appends post-mono `$meta{id}` descriptors to `rodata_consts`, and calls [`bf_hir::finalize_program_layouts`](../../crates/bf-hir/src/lib.rs#L1244-L1265).

### 3.2 Hybrid Layout Finalization (`bf_hir::finalize_program_layouts`)

Source: [`finalize_nominal_layouts`](../../crates/bf-hir/src/layout.rs#L354-L490), [`finalize_program_layouts`](../../crates/bf-hir/src/lib.rs#L1244-L1265)

1. Builds a direct inline-containment graph across `type_defs` (traversing `Nominal`, `Nullable`, `CheckedOverflow`, `Array`, `Range`, `Record`, `Tuple`, `Variant`; **skipping** already heap-indirected `Vec`, `Map`, `RawVal`, `Weak`, `Fn`, `Handle`).
2. Runs per-node DFS self-reachability (`start ->+ start`). Every cyclic nominal is marked `is_recursive = is_boxed = has_rc = uses_null_niche = true, size = align = 8`.
3. Iterates a monotone fixed-point (`<= N + 4` iterations):
   - Computes field offsets and total size (`inline_layout` for `#[repr(C)]` flat arrays/records; `compute_composite_layout` / `compute_variant_layout` otherwise).
   - Applies the **32-byte hybrid threshold (`UNBOXED_MAX_BYTES = 32`)**: composites `<= 32B` and non-recursive stay unboxed inline; anything `> 32B` or recursive becomes a Perceus heap box (`size = 8, align = 8, is_boxed = true, has_rc = true, uses_null_niche = true`, `payload_offset = align_up(8, max_align)` or `align_up(9, max_align.max(8))` for variants).
   - Transparent non-recursive `Newtype` inherits its inner type's exact `size`, `align`, `has_rc`, and `uses_null_niche`.
4. Runs [`patch_type_refs`](../../crates/bf-hir/src/layout.rs#L519-L572) over every `rodata_consts`, `functions`, and `expect_exit_thunks` node so every cached `HirNominalRef` matches the converged `type_defs`.
5. **Pass 5 ([`aliasing::check_program_aliasing`](../../crates/bf-types/src/aliasing.rs#L17-L26)):** Walks every concrete function and thunk body to enforce writable projection chains (`check_place` → `E_MUT_REQUIRED`), root-`LocalId` exclusivity on `mut` parameters (`E_MUT_ALIAS`), and absence of sibling mutations inside call arguments or assignment RHS/index sub-expressions (`E_MUT_ALIAS`).

---

## 4. Concrete End-to-End Trace: `std::json::decode[User](raw_text)`

Consider a recursive nominal record with an optional field, decoded via [`std::json::decode[User]`](../../stdlib/json.bf#L662-L665) (which calls [`from_value`](../../stdlib/json.bf#L641-L654) → [`decode_record`](../../stdlib/json.bf#L713-L716) → [`decode_field`](../../stdlib/json.bf#L767-L776) and [`decode_nullable`](../../stdlib/json.bf#L782-L785)):

```blowfish
use std::json

type User = {
    id: i64,
    name: Str,
    tag?: Str,      // optional field -> flattened to Nullable(Str)
    next: User?,    // recursive self-reference via 0x0 null-niche!
}

fn load(raw: Str) -> [#Ok(User) | #JsonError(Str)] {
    json.decode[User](raw)
}
```

### Sequence Diagram Across Stage 2, `mono/reflect.rs`, and `bf-hir`

```mermaid
sequenceDiagram
    participant TC as "TypeChecker (Stage 2)"
    participant Mono as "Monomorphizer (Stage 3)"
    participant Refl as "mono/reflect.rs"
    participant HIR as "bf-hir layout.rs"

    TC->>TC: "Pass 1: Register NominalDef(User) { id: i64, name: Str, tag?: Str?, next: User? }"
    TC->>TC: "Pass 2: compute_call_sccs skips meta.dispatch/try_build_fields visitor args"
    TC->>TC: "Pass 2: Generalize json::from_value[T], decode_record[T], decode_field[T], decode[T]"
    TC->>TC: "Pass 2: Check load() -> instantiate decode[User] with CallInst { T -> Nominal(User) }"
    TC->>Mono: "Pass 4: Monomorphizer::run(typed_bodies, inferred_effects)"

    Mono->>Mono: "Seed load() -> enqueue decode$User -> enqueue from_value$User"
    Mono->>Mono: "intern_nominal(User): cache[User] = HirNominalId(6), push placeholder"
    Mono->>Mono: "finalize User.next = Nullable(Nominal(HirNominalId(6))) [cache hit!]"
    Mono->>Refl: "expand_reflection(Dispatch, target=User, cases={via: FromJson, record: decode_record, ...})"
    Refl->>Refl: "1. via=FromJson: select_impl(FromJson, [User]) -> None"
    Refl->>Refl: "2. shape_name(User) -> 'record' (transparent nominal)"
    Refl->>Mono: "3. visitor_call('decode_record', generic=User) -> enqueue decode_record$User"

    Mono->>Refl: "expand_reflection(TryBuildFields, target=User, visitor='decode_field')"
    Refl->>Mono: "Unroll 4 fields -> visitor_call('decode_field', ...):"
    Note over Refl,Mono: "idx 0: i64 (opt=false) -> decode_field$i64 -> from_value$i64 -> decode_i64\nidx 1: Str (opt=false) -> decode_field$Str -> from_value$Str -> decode_str\nidx 2: Str? (opt=true) -> decode_field$Str? -> from_value$Str? -> decode_nullable$Str\nidx 3: User? (opt=true) -> decode_field$User? -> from_value$User? -> decode_nullable$User\n   -> from_value$User [WORKLIST CACHE HIT! Terminates recursion!]"
    Refl-->>Mono: "Emit HirExpr::MakeRecord { id, name, tag, next } wrapped in Try(?)"

    Mono->>Mono: "Phase 2.5: Post-mono effect closure (all pure -> effects = {})"
    Mono->>Mono: "Phase 3: Deterministic FnId remap"
    Mono->>HIR: "Phase 6: finalize_program_layouts(&mut program)"
    HIR->>HIR: "DFS cycle: User -> Nullable(User) -> User => is_recursive=true, is_boxed=true, size=8, niche=true"
    HIR->>HIR: "patch_type_refs: User? -> size=8, align=8, uses_null_niche=true (zero tag byte!)"
    HIR-->>TC: "Pass 5: check_program_aliasing(&program) -> OK"
```

### Typed Pseudo-Python Trace of Data Transformations

```python
# Source trace spanning:
#   stdlib/json.bf#L641-L665, L713-L716, L767-L776
#   crates/bf-types/src/meta.rs#L172-L391
#   crates/bf-types/src/mono.rs#L776-L989
#   crates/bf-types/src/mono/reflect.rs#L115-L265, L482-L678
#   crates/bf-hir/src/layout.rs#L354-L490

# ── STAGE 2 (bf-types): Pass 1 & Pass 2 ────────────────────────────────────────
# 1. NominalDef(User) has body Record([
#      ("id",   RecordFieldTy(Concrete(I64), optional=False)),
#      ("name", RecordFieldTy(Concrete(Str), optional=False)),
#      ("tag",  RecordFieldTy(Nullable(Concrete(Str)), optional=True)),  # flattened!
#      ("next", RecordFieldTy(Nullable(Nominal(User)), optional=False)),
#    ])
#
# 2. In stdlib/json.bf, `from_value[T](value: Json) -> Result[T]` contains:
#      meta.dispatch[T](value, { via: FromJson, record: decode_record, nullable: decode_nullable, ... })
#    meta::meta_call records:
#      - reflection_modules.insert(json_mod_id)
#      - TypedExprKind.Reflect(op=Dispatch(cases), target=Ty.Var(T), input=[value])
#    And `decode_record[T](value: Json) -> Result[T]` contains:
#      #Ok(meta.try_build_fields[T](value, decode_field))
#    which emits:
#      - TypedExprKind.Reflect(op=TryBuildFields(visitor="decode_field"), target=Ty.Var(T), input=[value])
#
# 3. Because compute_call_sccs skipped visitor idents (`decode_record`, `decode_field`, ...),
#    `from_value`, `decode_record`, `decode_field`, and `decode` each generalize into FnScheme([T]).
#
# 4. Checking `load(raw)` instantiates `json::decode[User](raw)` with:
#      CallInst(type_vars=[(T_decode, Ty.Nominal(User, [], []))])

# ── STAGE 3 (bf-types::mono): Tie-the-Knot Interning & Reflection Expansion ───
def trace_stage3_decode_user(mono: Monomorphizer):
    # A. Finalize Ty.Nominal(User) via tie-the-knot intern_nominal (mono.rs#L875-L989):
    #    1. key = (NominalDefId(User), (), ())
    #    2. nominal_cache[key] = HirNominalId(6)
    #    3. Push placeholder HirTypeDef(id=6, size=8, align=8, is_boxed=False, kind=Newtype(Unit))
    #    4. Finalize fields:
    #         id   -> HirType.Int(I64)
    #         name -> HirType.Str
    #         tag  -> HirType.Nullable(HirType.Str)
    #         next -> HirType.Nullable(HirType.Nominal(placeholder_ref(6)))  # hits nominal_cache!
    #    5. Overwrite type_defs[6].kind = Record([id, name, tag, next])

    # B. Specialize `from_value[User]` -> expand_reflection(Dispatch) (mono/reflect.rs#L482-L513):
    #    Bind input once: `let reflected_100000: Json = value;`
    #    1. Check `via: FromJson` (defined in json_mod_id):
    #         tc.select_impl("FromJson", [Ty.Nominal(User)]) -> None
    #    2. shape_name(HirType.Nominal(6)) -> "record" (User is NOT opaque)
    #    3. Lookup cases["record"] -> "decode_record"
    #    4. visitor_call("decode_record", generic=Nominal(6), args=[reflected_100000], ret=Result[User]):
    #         - Verifies decode_record is pure, non-closure, 0 row vars, exact finalized HIR param/ret types
    #         - Enqueues decode_record$User (depth=2), records edge (from_value$User -> decode_record$User)
    #         - Emits: HirExpr.Call(callee=decode_record$User, args=[reflected_100000])

    # C. Specialize `decode_record[User]` -> expand_reflection(TryBuildFields) (mono/reflect.rs#L533-L605):
    #    Bind input once: `let reflected_100001: Json = value;`
    #    Unroll over type_defs[6].fields in canonical order, calling apply_visitor(fallible=True):
    #      let f0: i64   = decode_field$i64(reflected_100001, "id",   0usize, False)?
    #      let f1: Str   = decode_field$Str(reflected_100001, "name", 1usize, False)?
    #      let f2: Str?  = decode_field$Str?(reflected_100001, "tag",  2usize, True)?   # is_nullable=True!
    #      let f3: User? = decode_field$User?(reflected_100001, "next", 3usize, True)?  # is_nullable=True!
    #      MakeRecord(ty=Nominal(6), fields=[f0, f1, f2, f3])
    #    Notice the cycle termination on field 3:
    #      decode_field$User? -> from_value$User? -> dispatch("nullable", generic=User)
    #        -> decode_nullable$User -> from_value$User  <-- fn_cache HIT! Zero infinite recursion!

    # D. Phase 6: bf_hir::finalize_program_layouts (bf-hir/src/layout.rs#L354-L490):
    #    1. Direct inline-containment edge: User(6) -> Nullable(User(6)) -> User(6)
    #    2. DFS detects cycle -> User(6) gets:
    #         is_recursive=True, is_boxed=True, has_rc=True, uses_null_niche=True
    #         size=8, align=8, payload_offset=8
    #         fields: id @ +0 (8B), name @ +8 (8B), tag @ +16 (8B niche), next @ +24 (8B niche)
    #         alloc_size = 8 (header) + 32 (payload) = 40 bytes
    #    3. patch_type_refs updates every HirNominalRef(6) in all specialized json functions,
    #       so `User?` lowers with `uses_null_niche = true` (plain 8B pointer, 0x0 == null).
    pass
```

---

## 5. Cross-Crate Indented Call-Stack (`bf run` / `bf build` Stages 2–3)

- `bf_types::check_modules(modules: &[ModuleInput], diags: &mut DiagnosticBag) -> HirProgram` — [lib.rs](../../crates/bf-types/src/lib.rs#L2201-L2203)
  - `bf_types::check_inputs(modules, diags, None, None)` *(speculative two-pass collection-shape retry)* — [lib.rs](../../crates/bf-types/src/lib.rs#L2237-L2263)
    - `bf_types::check_pass(modules, diags, &collection_hints, ...)` — [lib.rs](../../crates/bf-types/src/lib.rs#L2265-L2374)
      - `interfaces::expand_implementations(modules, diags) -> (Registry, Vec<ast::Program>)` *(parses `PRELUDE`, cycle-checks supers, desugars `$impl{h}_{m}`)* — [interfaces.rs](../../crates/bf-types/src/interfaces.rs#L119-L364)
      - `TypeChecker::run_modules(&expanded_inputs) -> HirProgram` — [lib.rs](../../crates/bf-types/src/lib.rs#L2476-L3188)
        - `seed_builtin_iter_defs()` *(6 built-in nominal iterators in `ModuleId(0)`)* — [lib.rs](../../crates/bf-types/src/lib.rs#L2377-L2474)
        - **Pass 0:** Collect interfaces, nominals, aliases, consts, fn stubs, `module_exports`, `assoc_fns` — [lib.rs](../../crates/bf-types/src/lib.rs#L2480-L2690)
        - **Pass 0.5:** `resolve_all_uses(&use_asts)` *(fixed-point `use`/`pub use` chains; `std::__os` guard)* — [lib.rs](../../crates/bf-types/src/lib.rs#L3190-L3436)
        - **Pass 1:** Alias cycle check, nominal bodies + `validate_repr`, const DFS eval, fn sigs — [lib.rs](../../crates/bf-types/src/lib.rs#L2692-L2875)
          - `validate_overload_collisions()` → `overload::receiver_signatures_collide` — [lib.rs](../../crates/bf-types/src/lib.rs#L3492-L3557), [overload.rs](../../crates/bf-types/src/overload.rs#L613-L626)
          - `interfaces::check_impls(&fn_asts)` *(RFC-2451 orphan check, specialization coherence, super/assoc bounds, `check_contract`)* — [interfaces.rs](../../crates/bf-types/src/interfaces.rs#L534-L734)
        - **Pass 2:** `compute_call_sccs(&fn_asts)` *(Tarjan callee-first SCCs; skips `std::meta` visitor idents)* — [lib.rs](../../crates/bf-types/src/lib.rs#L3593-L3705)
          - `check_block(&f_ast.body)` → `check_expr` *(bidirectional typing → `TypedBlock` / `TypedExpr`)* — [lib.rs](../../crates/bf-types/src/lib.rs#L7004), [lib.rs](../../crates/bf-types/src/lib.rs#L7146)
            - `check_method_call` *(assoc → mod → OS → `IndexMut` desugar → callable field → interface → builtin → UFCS)* — [lib.rs](../../crates/bf-types/src/lib.rs#L9546-L9906)
              - `interfaces::resolve_method` → `select_impl` / `deferred_call` (`Dispatch`) / `dynamic_call` (`DynCall`) — [interfaces.rs](../../crates/bf-types/src/interfaces.rs#L873-L1242)
              - `overload::resolve_overload` *(`subsumes` on open rows; `match_ty` + `strictly_more_specific`)* — [overload.rs](../../crates/bf-types/src/overload.rs#L629-L677)
            - `meta::meta_call` *(validates `std::meta::*`, emits `TypedExprKind::Reflect` / `Meta` / `ConstRef`)* — [meta.rs](../../crates/bf-types/src/meta.rs#L155-L608)
            - `patterns::check_general_match` *(implicit `T?` unwrap, `narrow_variant_ty`, open-variant & `#Msg` sealing)* — [patterns.rs](../../crates/bf-types/src/patterns.rs#L1171-L1374)
              - `is_useful` *(`W_UNREACHABLE_PATTERN`)* — [patterns.rs](../../crates/bf-types/src/patterns.rs#L1917-L1972)
              - `find_missing_witness` → `find_witness_vec` *(`E_NON_EXHAUSTIVE_MATCH`)* — [patterns.rs](../../crates/bf-types/src/patterns.rs#L1974-L2089)
            - `coerce_or_error` / `unify_types` / `unify_records` / `unify_nominal_with_open_row` — [lib.rs](../../crates/bf-types/src/lib.rs#L1066-L1242), [lib.rs](../../crates/bf-types/src/lib.rs#L10173-L10443)
          - `instantiate_fn_scheme` → `interfaces::solve_projections` — [lib.rs](../../crates/bf-types/src/lib.rs#L3976-L4135), [interfaces.rs](../../crates/bf-types/src/interfaces.rs#L473-L532)
          - `generalize_fn_if_polymorphic` *(builds `FnScheme`)* — [lib.rs](../../crates/bf-types/src/lib.rs#L3707-L3808)
        - **Pass 3:** Inter-procedural `inferred_effects` fixed-point & `E_EFFECT_CEILING` check — [lib.rs](../../crates/bf-types/src/lib.rs#L3107-L3161)
        - **Pass 4 (Stage 3):** `mono::Monomorphizer::run(tc, bodies, inferred_effects, raw_thunks) -> HirProgram` — [mono.rs](../../crates/bf-types/src/mono.rs#L125-L391)
          - `enqueue_specialization` *(worklist memoization; `MAX_MONO_DEPTH=64`, `MAX_TYPE_NODES=1024`, `MAX_TYPE_DEPTH=256`)* — [mono.rs](../../crates/bf-types/src/mono.rs#L413-L460)
          - `specialize_function` → `finalize_ty` → `intern_nominal` *(tie-the-knot recursive nominal interning)* — [mono.rs](../../crates/bf-types/src/mono.rs#L776-L989)
          - `reflect::expand_reflection` *(structural expansion for [`std::json::from_value`](../../stdlib/json.bf#L641-L654) / [`decode_record`](../../stdlib/json.bf#L713-L716) / [`decode_field`](../../stdlib/json.bf#L767-L776))* → `dispatch` / `interface_call` / `visitor_call` — [reflect.rs](../../crates/bf-types/src/mono/reflect.rs#L115-L265), [reflect.rs](../../crates/bf-types/src/mono/reflect.rs#L482-L790)
          - `Dispatch` → `select_impl` / `builtin_cmp`; `BoxDyn` → `dyn_adapter` + `finish_mut_adapter` — [mono.rs](../../crates/bf-types/src/mono.rs#L536-L717), [mono.rs](../../crates/bf-types/src/mono.rs#L2697-L2827)
          - Post-mono effect fixed-point over concrete `edges` & ceiling verification — [mono.rs](../../crates/bf-types/src/mono.rs#L206-L265)
          - Deterministic `FnId` reorder (`orig_to_out_ids ++ adapter_out_ids`) + `remap_fn_ids_in_block` — [mono.rs](../../crates/bf-types/src/mono.rs#L267-L295), [mono.rs](../../crates/bf-types/src/mono.rs#L3069-L3438)
          - `bf_hir::finalize_program_layouts(&mut program)` — [bf-hir/src/lib.rs](../../crates/bf-hir/src/lib.rs#L1244-L1265)
            - `bf_hir::layout::finalize_nominal_layouts(&mut type_defs)` *(inline-cycle DFS, 32B inline vs boxed, `0x0` niche, `repr(C)`)* — [layout.rs](../../crates/bf-hir/src/layout.rs#L354-L490)
            - `bf_hir::layout::patch_type_refs` *(rewrites all cached `HirNominalRef`s in rodata, fns, thunks)* — [layout.rs](../../crates/bf-hir/src/layout.rs#L519-L572)
        - **Pass 5:** `aliasing::check_program_aliasing(&program, diags)` — [aliasing.rs](../../crates/bf-types/src/aliasing.rs#L17-L748)
          - `check_place` *(`E_MUT_REQUIRED`)* — [aliasing.rs](../../crates/bf-types/src/aliasing.rs#L28-L45)
          - `collect_mutated_in_expr` / `collect_mutated_in_block` *(`E_MUT_ALIAS`)* — [aliasing.rs](../../crates/bf-types/src/aliasing.rs#L457-L748)
