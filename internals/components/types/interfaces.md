# Interfaces, Coherence & Dynamic Dispatch (`bf-types::interfaces`)

## Executive Brief

`crates/bf-types/src/interfaces.rs` implements Blowfish's interface (trait) system from syntactic expansion through coherence validation, generic bound resolution, associated type projection, static overload-style dispatch, and multi-bound dynamic dispatch (`dyn (A + B)`).

- **Responsibility:** Parse prelude interfaces, desugar `impl` blocks into synthetic top-level `$impl{head}_{method}` functions, enforce the RFC-2451 ordered orphan rule and specialization coherence, resolve associated type projections, select the most specific implementation (`select_impl`), defer open-receiver calls for post-monomorphization dispatch, and validate/lay out `dyn` object vtables.
- **Inputs:** Slice of parsed `ModuleInput` programs (before HM typechecking), `TypeChecker` state (`subst`, `nominal_defs`, `fn_sigs`, `overload::subsumes` / `overload::match_ty`).
- **Outputs:**
  - `Registry` holding interface definitions, expanded `Head` descriptors, synthetic `Method` bindings, per-function transitive `bounds`, `projections` table, and `dyn` `objects` vtable layouts.
  - Augmented `Vec<ast::Program>` containing synthetic `$impl{head}_{method}` `Item::Fn` items that subsequently flow through normal HM inference, borrow checking, monomorphization, and codegen.
  - `TypedExprKind::DynCall` (for `dyn` receivers), `TypedExprKind::Dispatch` (for deferred open receivers), or direct `TypedExprKind::Call` to `$impl{head}_{method}`.
- **Critical Invariants:**
  1. **Single global short-name namespace:** Interfaces are currently identified globally by short name; module load order is forbidden from shadowing an existing user or prelude interface (`E_DUPLICATE_TYPE`).
  2. **Default method lexical scoping:** A default method body retains its defining interface's lexical `ModuleId` (`Method.default_module`) even when instantiated for a target type in another module.
  3. **No associated-type override on specialization:** A more-specific `impl` may specialize a blanket `impl`, but every associated type must agree with the substituted parent associated type (`E_ASSOC_TYPE_OVERRIDE`).
  4. **Open receivers defer dispatch:** Calls on `Ty::Var(_)` or open record rows `Ty::Record { tail: Some(_), .. }` (except `From::to`) emit `TypedExprKind::Dispatch` rather than binding early to a blanket impl, preventing premature effect leakage and preserving post-monomorphization specialization.
  5. **Vtable slot 0 reserved:** `DynCall` emits 1-based slot indices (`slot + 1`) because slot 0 of every runtime vtable is reserved for object metadata/drop operations.

---

## Core Data Structures & Prelude Contracts

### Prelude Interfaces

Seven core interfaces are parsed directly from an embedded Blowfish snippet (`PRELUDE`, [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L6-L18)) into `Registry.defs` with owner `None` (marking them as built-in / foreign for orphan checks):

| Interface | Type Params | Super-Interfaces | Associated Types | Methods |
|---|---|---|---|---|
| `From[S]` | `S` | — | — | `fn from(src: S) -> Self` (also called via `.to[T]()` sugar) |
| `Eq` | — | — | — | `fn eq(self, other: Self) -> Bool` |
| `Ord` | — | — | — | `fn cmp(self, other: Self) -> [#Less \| #Equal \| #Greater]` |
| `Display` | — | — | — | `fn to_str(self) -> Str` |
| `Hashable` | — | — | — | `fn hash(self) -> u64` |
| `Index[Idx]` | `Idx` | — | `type Output` | `fn index(self, idx: Idx) -> Self::Output` |
| `IndexMut[Idx]` | `Idx` | `Index[Idx]` | — | `fn index_set(mut self, idx: Idx, val: Self::Output)`, `effect fn index_modify[R, e](mut self, idx: Idx, f: effect<e> fn(mut Self::Output) -> R) -> R` |

### Registry Layout

`Registry`, `ObjectMethod`, `Method`, `Head` — [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L20-L49)

```python
@dataclass
class ObjectMethod:
    interface: str           # Defining interface name (may be a super-interface)
    arguments: list[Ty]      # Resolved interface type arguments
    signature: ast.FnDecl    # Instantiated method signature (with interface args substituted)

@dataclass
class Method:
    default_module: ModuleId | None  # Some(interface_owner) when body came from a default method
    name: str                        # Source method name (e.g., "to_str")
    head: int                        # Index into Registry.heads
    contract: ast.FnDecl             # Interface signature instantiated with impl's Self & args

@dataclass
class Head:
    interface: str                         # Interface short name
    module: ModuleId                       # Module containing the `impl` block
    decl: ast.ImplDecl                     # Original AST node
    tuple: list[Ty]                        # [Self_ty, InterfaceArg_0, ...] (populated in check_impls)
    associated: dict[str, Ty]              # AssocName -> resolved Ty
    requirements: list[tuple[str, list[Ty]]]  # Required super-interface & assoc-type bounds

@dataclass
class Registry:
    projections: dict[tuple[VarId, str], Ty]         # (type_var_id, assoc_name) -> shared fresh Ty::Var
    objects: dict[str, list[ObjectMethod]]           # Canonical "A + B" key -> ordered vtable slots
    builtin_count: int                               # Boundary separating builtin vs user NominalDefId
    defs: dict[str, tuple[ModuleId | None, ast.InterfaceDecl]]  # None owner == prelude interface
    methods: dict[FnIdx, Method]                     # Flat FnIdx of `$impl{head}_{method}` -> Method
    heads: list[Head]                                # All impl heads in registration order
    bounds: dict[FnIdx, list[tuple[Ty, str, list[Ty]]]]  # FnIdx -> transitive (Ty::Var, iface, args)
```

---

## Interface Pipeline Overview

```mermaid
flowchart TD
    A["ModuleInput programs + PRELUDE"] --> B["expand_implementations()"]
    B --> C["Collect & validate InterfaceDecl graph\n(cycles, arity, duplicate members)"]
    C --> D["Desugar each ImplDecl into synthetic\n$impl{head}_{method} Item::Fn"]
    D --> E["Normal HM signature collection"]
    E --> F["TypeChecker::check_impls()"]
    F --> G["Resolve Head tuples + RFC-2451 orphan check\n+ coherence/specialization + super bounds"]
    G --> H["Transitive register_bounds() +\ncheck_contract() on synthetic impl fns"]
    H --> I["Expression typechecking"]
    I --> J{"Receiver type at call site"}
    J -- "Concrete Ty" --> K["select_impl() -> direct call to $impl{head}_{method}"]
    J -- "Ty::Var or Open Row" --> L["deferred_call() -> TypedExprKind::Dispatch\n(resolved during monomorphization)"]
    J -- "HirType::Dyn(key)" --> M["dynamic_call() -> TypedExprKind::DynCall\n(vtable slot = idx + 1)"]
```

---

## Phase 1: Syntactic Expansion (`expand_implementations`)

`expand_implementations` — [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L119-L364)

Expansion runs **before** HM typechecking so that every implementation method participates in standard function signature collection, mutual recursion, borrow checking, and monomorphization.

```python
def expand_implementations(mods: list[ModuleInput], diags: DiagnosticBag) -> tuple[Registry, list[ast.Program]]:
    reg = Registry()
    # 1. Parse embedded PRELUDE interfaces with owner = None
    for item in parse_source(PRELUDE).items:
        if isinstance(item, ast.InterfaceDecl):
            reg.defs[item.name] = (None, item)

    # 2. Register user interfaces & validate declarations
    for mod_idx, module in enumerate(mods):
        local_names = set()
        for item in module.program.items:
            if isinstance(item, ast.InterfaceDecl):
                validate_interface_methods(item, diags)
                # - Reject assoc_type on methods or unannotated non-self params (E_INTERFACE_SIGNATURE)
                # - Validate explicit effect tags against EffectTag or method's Row params (E_UNKNOWN_EFFECT)
                # - Reject duplicate member names across methods + associated types (E_DUPLICATE_MEMBER)
                if item.name in reg.defs:
                    diags.error("E_DUPLICATE_TYPE", "already defined in loaded modules or prelude")
                    continue
                reg.defs[item.name] = (ModuleId(mod_idx), item)
            elif isinstance(item, (ast.TypeDecl, ast.AliasDecl)):
                pass
            else:
                continue
            if not local_names.add(item.name):
                diags.error("E_DUPLICATE_TYPE", "duplicate type or interface")

    # 3. Validate super-interface DAG even for unimplemented interfaces
    for key, (_, defn) in reg.defs.items():
        todo = list(defn.supers)
        visited = set()
        while todo:
            sup_expr = todo.pop()
            parent, args = named(sup_expr)
            if parent == key:
                diags.error("E_INTERFACE_CYCLE", "cyclic super-interface requirement")
                break
            if parent in visited:
                continue
            visited.add(parent)
            if parent in reg.defs:
                _, sup_def = reg.defs[parent]
                if len(args) != len(sup_def.type_params):
                    diags.error("E_TYPE_ARITY", "wrong super-interface argument count")
                todo.extend(sup_def.supers)
            else:
                diags.error("E_UNKNOWN_INTERFACE", f"unknown super-interface {parent}")

    # 4. Desugar every ImplDecl into synthetic Item::Fn definitions
    programs = []
    fn_idx = 0
    for mod_idx, module in enumerate(mods):
        prog = module.program.clone()
        fn_idx += count_fn_items(prog.items)
        for item in module.program.items:
            if not isinstance(item, ast.ImplDecl):
                continue
            key, args = named(item.interface)
            owner, defn = reg.defs.get(key)  # E_UNKNOWN_INTERFACE if missing
            if owner is not None and owner != ModuleId(mod_idx) and not defn.is_pub:
                diags.error("E_PRIVATE_ITEM", "private interface")
            if len(args) != len(defn.type_params):
                diags.error("E_TYPE_ARITY", "wrong interface argument count")
                continue

            # Build AST substitution env: Self, type params, Self::Assoc, and super Self::Assoc
            env = {"Self": item.target}
            bind_type_params(env, defn.type_params, args, diags)
            bind_and_validate_associated_types(env, defn.associated, item.associated, diags)
            inherit_super_associated_types(env, mods, defn.supers, item.target)

            head_id = len(reg.heads)
            reg.heads.append(Head(interface=key, module=ModuleId(mod_idx), decl=item))
            validate_no_unknown_or_duplicate_impl_methods(item, defn, diags)

            for sig in defn.methods:
                contract = instantiate_signature(sig.clone(), env)
                if body := find_method(item.methods, sig.name):
                    # Explicit impl method: validate param annotations, default missing ret_type to contract
                    fn = prepare_explicit_method(body, contract, env, diags)
                    default_mod = None
                elif not sig.signature_only:
                    # Default method body from interface definition
                    fn = contract.clone()
                    default_mod = owner
                else:
                    diags.error("E_MISSING_METHOD", f"missing method `{sig.name}`")
                    continue

                if fn.effect is not None and sig.effect is None:
                    diags.error("E_IMPL_EFFECT", "effectful implementation of a pure method")
                if shape_mismatch(fn, sig):  # assoc_type, type_params len, params len, is_mut parity
                    diags.error("E_IMPL_SIGNATURE", "method signature mismatch")

                reg.methods[fn_idx] = Method(default_module=default_mod, name=sig.name, head=head_id, contract=contract)
                fn.type_params = item.type_params + fn.type_params  # Prepend impl generics
                fn.name = f"$impl{head_id}_{sig.name}"
                fn.assoc_type = None
                prog.items.append(ast.Item.Fn(fn))
                fn_idx += 1
        programs.append(prog)
    return reg, programs
```

> [!NOTE]
> **Super-interface associated type lookup during syntactic expansion:** To expand signatures like `IndexMut::index_set(mut self, idx: Idx, val: Self::Output)` before type resolution, `expand_implementations` ([interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L276-L287)) scans all modules for an `ImplDecl` matching `named(s.interface).0 == named(sup).0` and textual `spelling(s.target) == spelling(i.target)` and injects its `Self::{assoc}` entries into `env`.

---

## Phase 2: Coherence, Orphan Rule, Super-Interfaces & Bounds (`check_impls`)

`TypeChecker::check_impls` — [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L534-L734)

After all nominal types and function signatures have been resolved into `Ty`, `check_impls` validates every `Head` and every generic function's interface bounds.

### RFC-2451 Ordered Orphan Rule

[interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L571-L585)

For each `Head`, Blowfish constructs the ordered head tuple `tuple = [Self_ty, arg_0, arg_1, ...]`. If the interface is foreign/prelude (`reg.defs[key].owner is None`):

```python
# Scan tuple left-to-right stopping at the first uncovered type parameter `Ty::Var(_)`.
# A parameter covered inside a type constructor (e.g. `Vec[T]`) is NOT `Ty::Var(_)` and does not stop the scan.
local_before_uncovered = any(
    isinstance(ty, Ty.Nominal) and ty.def_id >= reg.builtin_count
    for ty in take_while(lambda ty: not isinstance(ty, Ty.Var), tuple)
)
open_row = isinstance(tuple[0], Ty.Record) and tuple[0].tail is not None

if reg.defs[key].owner is None and (open_row or not local_before_uncovered):
    diags.error("E_ORPHAN_IMPL", "foreign interface requires a local nominal before any uncovered parameter")
```

- **Why `open_row` is rejected:** An open record row `{ x: i64 | r }` matches arbitrary records from any module, which would violate global coherence for foreign interfaces.
- **Why `def_id >= builtin_count`:** Built-in nominals registered prior to user modules do not count as local types.

### Subsumption, Overlap & Associated-Type Stability

`bindings`, `includes`, `assoc_matches` — [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L653-L680), [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L833-L872)

Subsumption compares head tuples component-by-component using `overload::subsumes` and `overload::match_ty` while **sharing a single substitution map `(tv, cv)` across all components**. Sharing `(tv, cv)` enforces relational constraints like `(T, T) < (T, U)`.

```python
def bindings(pattern: list[Ty], actual: list[Ty]) -> tuple[dict[VarId, Ty], dict[VarId, ConstDim]] | None:
    if len(pattern) != len(actual):
        return None
    tv, cv = {}, {}
    for p, a in zip(pattern, actual):
        if a != p and not overload.subsumes(subst, nominal_defs, a, p):
            return None
        if not overload.match_ty(subst, nominal_defs, a, p, tv, cv) and a != p:
            return None
    return (tv, cv)
```

For every pair of prior and current heads `(other, head)` implementing the same interface:
1. **Equivalent heads (`includes(other, head) and includes(head, other)`):** Rejected with `E_DUPLICATE_IMPL`.
2. **Specialization (`includes(general, special)`):** `assoc_matches` substitutes `bindings(general.tuple, special.tuple)` into `general.associated` and verifies exact equality with `special.associated`; any divergence raises `E_ASSOC_TYPE_OVERRIDE`.

### Super-Interface & Associated-Type Requirements

[interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L636-L699)

For every `Head`, `requirements` collects:
1. Every super-interface bound `S[args...]` from `def.supers` applied to `tuple[0]` (`Self`).
2. Every interface bound attached to each associated type declaration `type Assoc: B1 + B2` applied to the impl's concrete `associated[Assoc]`.

Every requirement `(name, req_tuple)` must be satisfied either by an explicit `Head` (`includes(s.tuple, req_tuple)`) or by `builtin_bound(name, req_tuple)` ([interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L803-L829)):

| Prelude Interface | `builtin_bound` Condition |
|---|---|
| `Eq`, `Hashable` | `!contains_fn_type(t)` and `find_foreign_opaque(t).is_none()` |
| `Display` | Always `true` |
| `Ord` | `t` is `Char`, `Str`, `Int(_)`, or `Float(_)` |
| `Index`, `IndexMut` | `(Vec \| Array \| Bytes, usize)` or `(Map[K, _], K)` |

### Transitive Bounds & Contract Checking

- `register_bounds` ([interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L737-L775)): Walks each generic function parameter's `bounds` transitively through `def.supers`, substituting interface type parameters on every edge so reordered/fixed super-interface arguments are preserved in `Registry.bounds[fn_idx]`.
- `check_contract` ([interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L777-L802)): Verifies every synthetic `$impl{head}_{method}` function's resolved parameter and return types match `method.contract`. Accepts structural equivalence for `Ty::Fn` (comparing `effect_row_info`) and mutually subsuming open `Ty::Record` rows; otherwise emits `E_IMPL_SIGNATURE`.

---

## Associated Type Projections (`projection` & `solve_projections`)

`TypeChecker::projection`, `TypeChecker::solve_projections` — [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L466-L532)

Every occurrence of `T::Assoc` inside a generic function signature and body shares a single fresh `Ty::Var` stored in `Registry.projections[(var_id, assoc_name)]`. When a generic function is called with instantiation `inst`:

```python
def solve_projections(fn_idx: int, inst: CallInst, span: Span):
    for (bound_ty, iface_key, bound_args) in reg.bounds.get(fn_idx, []):
        if not isinstance(bound_ty, Ty.Var):
            continue
        recv = subst.resolve(inst.type_vars[bound_ty.id])
        tuple_args = [recv] + [subst.resolve(apply_scheme_subst(a, inst)) for a in bound_args]
        for assoc_name in reg.defs[iface_key].associated_names:
            proj = reg.projections.get((bound_ty.id, assoc_name))
            if proj is None:
                continue
            expected_out = apply_scheme_subst(proj, inst)
            if isinstance(recv, Ty.Var):
                # Forwarding: caller's type parameter is still abstract
                actual = self.projection(recv.id, assoc_name)
            elif (head := self.select_impl(iface_key, tuple_args, span)) is not None:
                tv, cv = self.bindings(reg.heads[head].tuple, tuple_args)
                actual = apply_scheme_subst(reg.heads[head].associated[assoc_name], tv, cv)
            elif iface_key == "Index":
                actual = builtin_index_output(recv)  # Vec/Array/Map -> elem, Bytes -> u8
            else:
                actual = None
            if actual is not None:
                unify_types(actual, expected_out, span)  # E_ASSOC_TYPE on mismatch
```

---

## Most-Specific Impl Selection & Method Resolution

### `select_impl`

`TypeChecker::select_impl` — [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L873-L890)

```python
def select_impl(key: str, tuple: list[Ty], span: Span) -> int | None:
    matching = [(i, h) for i, h in enumerate(reg.heads)
                if h.interface == key and includes(h.tuple, tuple)]
    # Keep only minimal (strictly most specific) elements in the subsumption partial order
    best = [
        (i, h) for (i, h) in matching
        if not any(
            includes(h.tuple, other.tuple) and not includes(other.tuple, h.tuple)
            for _, other in matching
        )
    ]
    if not best:
        return None
    if len(best) > 1:
        diags.error("E_AMBIGUOUS_CALL", f"incomparable implementations of {key}", span)
    return best[0][0]
```

### `resolve_method` & Deferred Open-Receiver Dispatch

`TypeChecker::resolve_method`, `TypeChecker::deferred_call` — [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L922-L1089), [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L1149-L1242)

1. **Literal defaulting:** Receiver `Ty::IntLit(_)` defaults to `i64`; `Ty::FloatLit(_)` defaults to `f64`.
2. **Dynamic dispatch short-circuit:** If receiver is `Ty::Concrete(HirType::Dyn(key))`, jumps directly to `dynamic_call`.
3. **Candidate visibility filter:** Cross-module interfaces are only considered if `def.is_pub` and imported in `imported_items[cur_module]`, **or** if the caller is itself a method of that interface (so default methods can call sibling methods).
4. **`.to[T]()` conversion sugar:** Calling `.to[Target]()` on `x: Src` rewrites to `From[Src]::from(x)` with `tuple = [Target, Src]`.
5. **Generic interface argument inference:** When a parameterized interface (e.g., `Index[Idx]`) is invoked without explicit `type_args`, `resolve_method` infers each interface type parameter from the corresponding call argument. For unsuffixed integer literals, if every matching `Head` for the receiver agrees on a single concrete `IntKind` (e.g., `usize`), that type is chosen instead of `i64`.
6. **Open receiver deferral:** If `ty` is `Ty::Var(_)` or an open `Ty::Record { tail: Some(_), .. }` and `key != "From"`, and either a local generic bound exists or a general blanket impl matches, resolution produces `TypedExprKind::Dispatch { interface, params, method, args }` instead of calling the blanket `$impl` directly. During `deferred_call`, `Self::Assoc` resolves via the matching general head's associated type if available, or via `self.projection(var_id, assoc_name)` for type variables.
7. **Ambiguity detection:** Multiple matching interfaces or combinations of `selected` + `deferred` trigger `E_AMBIGUOUS_CALL`.

---

## Dynamic Dispatch (`dyn` & Multi-Bound `dyn (A + B)`)

`TypeChecker::dynamic_type`, `TypeChecker::dynamic_call` — [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L376-L462), [interfaces.rs](../../../crates/bf-types/src/interfaces.rs#L1091-L1147)

### Vtable Construction & Object-Safety Rules

`dynamic_type` builds a deterministic, flat method table stored in `Registry.objects[key]` where `key = bounds.map(spelling).join(" + ")`:

```python
def dynamic_type(bounds: list[ast.TypeExpr], span: Span) -> Ty:
    key = " + ".join(spelling(b) for b in bounds)
    queue = list(bounds)   # BFS order preserves declared bound order, then super-interfaces
    visited = set()        # Diamond deduplication: common super-interface added once
    methods = []
    seen_method_names = set()

    for bound_ty in queue:
        name, args = named(bound_ty)
        if name in visited:
            continue
        visited.add(name)
        owner, defn = reg.defs.get(name)  # E_UNKNOWN_INTERFACE if missing
        check_privacy(owner, defn)        # E_PRIVATE_ITEM if cross-module private

        # Object safety rule 1: exact type arg arity & NO associated types
        if len(args) != len(defn.type_params) or len(defn.associated) > 0:
            diags.error("E_DYN_OBJECT_SAFETY", "requires fully determined args and no associated types")
            continue

        env = bind_type_args(defn.type_params, args)
        resolved_args = [resolve_type_arg_as_type(a) for a in args]

        for method in defn.methods:
            m = instantiate_signature(method.clone(), env)
            # Object safety rule 2: unique method names across all bounds & supers
            if m.name in seen_method_names:
                diags.error("E_AMBIGUOUS_CALL", "ambiguous dynamic method")
            seen_method_names.add(m.name)

            # Object safety rule 3: effectful methods MUST declare a closed concrete effect ceiling
            if m.effect is not None and (
                m.effect.explicit_tags is None or
                any(EffectTag.from_name(t) is None for t in m.effect.explicit_tags)
            ):
                diags.error("E_DYN_EFFECT_CEILING", "dynamic methods require closed effect ceilings")

            # Object safety rule 4: receiver `self`, no `mut` non-self params, no method generics, no `Self` in args/ret
            if (not m.params or m.params[0].name != "self"
                or any(p.is_mut for p in m.params[1:])
                or len(m.type_params) > 0
                or any("Self" in spelling(t) for t in non_self_param_and_ret_types(m))):
                diags.error("E_DYN_OBJECT_SAFETY", "requires receiver, fixed types and by-value args")

            methods.append(ObjectMethod(interface=name, arguments=resolved_args, signature=m))

        for sup in defn.supers:
            queue.append(substitute_type(sup.clone(), env))

    if not methods:
        diags.error("E_DYN_OBJECT_SAFETY", "no object-safe methods")
    reg.objects[key] = methods
    return Ty.Concrete(HirType.Dyn(key))
```

### Dynamic Call Checking (`dynamic_call`)

When invoking `obj.m(args...)` on `dyn (A + B)`:
1. Looks up `m` linearly in `Registry.objects[key]` to get its 0-based index `slot`.
2. If the method signature has an `effect` ceiling: verifies `cur_is_effectful()` (`E_EFFECT_IN_PURE_FN`) and records each concrete `EffectTag` directly on the caller.
3. Validates arity and coerces each argument against the fixed signature.
4. If `self` is `mut`, verifies mutable receiver ownership via `require_mut_receiver`.
5. Emits `TypedExprKind::DynCall { receiver, slot: slot + 1, args, mut_local }`.

---

## Key Call-Stack Trace

```text
bf_types::check_modules
 └─ interfaces::expand_implementations(mods, diags)            [interfaces.rs:119]
     ├─ parse_source(PRELUDE)                                  [interfaces.rs:125]
     ├─ super-interface cycle/arity walk                       [interfaces.rs:186]
     └─ desugar ImplDecl -> synthetic Item::Fn `$impl{h}_{m}`  [interfaces.rs:231]
 └─ TypeChecker::check_impls(asts)                             [interfaces.rs:534]
     ├─ RFC-2451 orphan check (local_before_uncovered)         [interfaces.rs:571]
     ├─ coherence overlap + assoc_matches                      [interfaces.rs:653]
     ├─ super-interface & assoc bound verification             [interfaces.rs:684]
     ├─ register_bounds() (transitive super closure)           [interfaces.rs:737]
     └─ check_contract() on every synthetic impl method        [interfaces.rs:777]
 └─ TypeChecker::check_expr (method call)
     └─ TypeChecker::interface_call / qualified_method         [interfaces.rs:891, 907]
         └─ TypeChecker::resolve_method                        [interfaces.rs:922]
             ├─ (dyn receiver) -> TypeChecker::dynamic_call    [interfaces.rs:1091]
             ├─ (open receiver) -> TypeChecker::deferred_call  [interfaces.rs:1149]
             └─ (concrete) -> TypeChecker::select_impl         [interfaces.rs:873]
                 └─ check_user_fn_call_inner -> solve_projections [interfaces.rs:473]
```
