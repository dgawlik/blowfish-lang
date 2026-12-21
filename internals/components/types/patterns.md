# Pattern Typing, Row Narrowing & Maranget Exhaustiveness (`bf-types::patterns`)

> **Source:** [`crates/bf-types/src/patterns.rs`](../../../crates/bf-types/src/patterns.rs) (2,182 lines)

## Executive Brief

`bf-types::patterns` implements Blowfish's entire pattern-matching static semantics (`LANGUAGE.md §3.5`): bidirectional pattern typechecking across `match`, `if let`, `while let`, `let`, and `for` headers; or-pattern binding consistency with shared `LocalId` reuse; implicit nullable unwrapping; flow-sensitive open-variant row narrowing; inferred open-variant sealing (including nested mailbox `#Msg(...)` protocols); and a full Maranget pattern-matrix usefulness/exhaustiveness checker with concrete counterexample witness generation.

- **Inputs:** Untyped `ast::Pattern`, `ast::MatchArm`, expected scrutinee `Ty`, accumulated `null_already_handled: bool` and `eliminated_tags: &BTreeSet<String>`, plus active `TypeSubst` and `SmartCastState`.
- **Outputs:** `TypedPattern`, `TypedMatchArm`, `TypedExpr` (`Match`), `TypedStmt` (`Let`, `LetPat`, `WhileLet`), `PatBindings`, and diagnostics (`E_NON_EXHAUSTIVE_MATCH`, `W_UNREACHABLE_PATTERN`, `E_OR_PATTERN_BINDINGS`, `E_DUPLICATE_BINDING`, `E_REFUTABLE_LET_PATTERN`, `E_PATTERN_ARITY`, `E_UNKNOWN_TAG`, `E_MISSING_PATTERN_FIELD`, `E_UNSIGNED_NEG`, `E_UNSUPPORTED_PATTERN`).
- **Upstream / Downstream Boundaries:**
  - *Upstream:* `TypeChecker` expression/statement checking (`lib.rs`, `builtins.rs`).
  - *Downstream:* `mono.rs` lowers `TypedPattern` into HIR patterns; `bf-ir` compiles `HirExprKind::Match` decision logic using the shared `LocalId`s assigned to or-pattern bindings and the `narrow_to` annotations on narrowed variant bindings.

### Critical Invariants

1. **Guarded arms never narrow, cover `null`, or enter the exhaustiveness matrix.** Because a guard `if cond` may evaluate to `false` at runtime, only arms with `arm.guard.is_none()` update `null_handled`, `eliminated_tags`, and the Maranget `matrix`.
2. **Variant tag elimination requires irrefutable payloads.** `collect_covered_variant_tags` only adds `#Tag` to `eliminated_tags` if *every* payload sub-pattern of `#Tag(...)` is irrefutable. Thus `#Err(404)` does **not** strip `#Err` from a subsequent catch-all binding `other`.
3. **Or-pattern alternatives share identical `LocalId`s.** The first alternative allocates `LocalId`s; subsequent alternatives receive `reuse_ids: Some(&id_map)` and must bind the exact same variable set with identical `is_mut` flags and unifiable types (`unify_exact`).
4. **Wildcard-only column 0 halts expansion for recursive types.** In `find_witness_vec`, if `seen_ctors.is_empty()`, column 0 is *never* expanded into constructors — preventing infinite recursion on self-referential nominal ADTs (`List`, `Tree`, `Node`).
5. **Array exhaustiveness expansion is capped at length 64.** `type_constructors` treats arrays with concrete length `> 64` (or symbolic length) as incomplete domains to avoid exponential matrix blowup on large byte buffers like `[u8; 4096]`.

---

## Core Data Structures

```python
# crates/bf-types/src/patterns.rs#L15
PatBindings = dict[str, tuple[LocalId, bool, Ty, Span]]  # name -> (id, is_mut, ty, span)

# crates/bf-types/src/patterns.rs#L2161-L2178
class ExhCtor(Enum):
    UNIT = "Unit"
    BOOL = "Bool(bool)"
    NULL = "Null"
    SOME = "Some"
    TAG = "Tag(tag: str, arity: int)"
    PRODUCT = "Product(arity: int)"   # Tuple, Record, Array, NominalWrap/Newtype/Adt
    INT = "Int(neg: bool, val: int)"
    FLOAT = "Float(bits: u64)"        # IEEE-754 bit pattern for Eq
    CHAR = "Char(char)"
    STR = "Str(str)"

class ExhPat(Enum):
    WILD = "Wild"
    CTOR = "Ctor(ctor: ExhCtor, sub: list[ExhPat])"
```

---

## 1. Pattern Typechecking & Flow Narrowing (`check_pattern`)

`TypeChecker::check_pattern` ([`patterns.rs#L68-L1139`](../../../crates/bf-types/src/patterns.rs#L68-L1139)) checks a pattern against `expected_ty` while threading `bindings`, `reuse_ids`, `null_already_handled`, and `eliminated_tags`.

### Implicit Nullable Unwrapping & Top-Level Binding Narrowing

Blowfish omits an explicit `Some(...)` wrapper in source syntax. `check_pattern` handles `T?` scrutinees through two coordinated rules:

1. **Bare binding after `null => ...`** ([`patterns.rs#L97-L115`](../../../crates/bf-types/src/patterns.rs#L97-L115)): If `null_already_handled` is `true` and `resolved_ty` unwraps to `inner` (`unwrap_nullable_ty`), a bare binding `x` is automatically wrapped as `TypedPatternKind::Some(Binding { id, name: "x", ty: inner })`.
2. **Any non-null structural/literal/tag/nominal pattern on `T?`** ([`patterns.rs#L244-L260`](../../../crates/bf-types/src/patterns.rs#L244-L260)): Matches the catch-all arm `_ if self.unwrap_nullable_ty(&resolved_ty).is_some()` (placed *after* `Wildcard`, `Binding`, `NullLit`, and `Or`), recursively checking `pat` against `inner_ty` (with `null_already_handled = false`, `eliminated_tags = {}`) and wrapping the result in `TypedPatternKind::Some(...)`.

### Open-Variant Row Narrowing (`narrow_variant_ty`)

When an arm's bare binding `other` follows earlier unguarded arms that irrefutably matched specific `#Tag` constructors, `eliminated_tags` is non-empty ([`patterns.rs#L118-L133`](../../../crates/bf-types/src/patterns.rs#L118-L133)):

```python
# TypeChecker::narrow_variant_ty — patterns.rs#L1653-L1673
def narrow_variant_ty(self, ty: Ty, eliminated: set[str]) -> Optional[Ty]:
    match self.subst.resolve(ty):
        case Ty.Variant(arms=arms, open_var=open_var):
            rem = {k: v for k, v in arms.items() if k not in eliminated}
            # If the variant is open, allocate a linked narrowed row variable that
            # tracks `eliminated` relative to parent `oid` so future unifications stay synced!
            narrowed_open = (
                self.subst.fresh_narrowed_variant_row(open_var, set(eliminated), dict(rem))
                if open_var is not None else None
            )
            return Ty.Variant(arms=rem, open_var=narrowed_open)
        case _:
            return None
```

The binding is recorded with `narrow_to: Some(narrowed)` in `TypedPatternKind::Binding`, while the pattern's outer `ty` remains the scrutinee's original `resolved_ty`. Downstream HIR lowering converts the scrutinee value to the narrowed variant layout when binding `other`, enabling residual error forwarding such as `other => return other`.

### Or-Patterns (`|`) with Shared `LocalId`s

In `ast::PatternKind::Or(alts)` ([`patterns.rs#L163-L241`](../../../crates/bf-types/src/patterns.rs#L163-L241)):
1. Checks `alts[0]` with outer `reuse_ids`, collecting `first_bindings`.
2. Builds `id_map = { name: id for name, (id, _, _, _) in first_bindings }`.
3. Checks every `alt` in `alts[1..]` with `reuse_ids = Some(&id_map)` so every branch writes to the **exact same `LocalId`** slot in the IR.
4. Validates across all alternatives:
   - Exact same bound identifier set (`first_keys == alt_keys`)
   - Identical `is_mut` mutability for each binding
   - Exact type unification (`subst.unify_exact(t1, t2)`)
   - Violations emit `E_OR_PATTERN_BINDINGS`.
5. Merges `first_bindings` into outer `bindings`, catching cross-sibling duplicates (`E_DUPLICATE_BINDING`).

### Nominal, Structural Record, Constant & Array Rest Patterns

- **Constants (`ConstPath`, [`patterns.rs#L341-L393`](../../../crates/bf-types/src/patterns.rs#L341-L393)):** Resolves via `resolve_const_path`, unifies with `resolved_ty`, and lowers scalar `HirConstVal`s (`Int`, `Uint`, `Float`, `Bool`, `Char`, `Str`, `Unit`, `Null`) directly into literal `TypedPatternKind`s. Composite constants emit `E_UNSUPPORTED_PATTERN`.
- **Negative integer literals (`IntLit`, [`patterns.rs#L293-L323`](../../../crates/bf-types/src/patterns.rs#L293-L323)):** Unifies with `fresh_int_lit()`; if `neg` is true and the resolved type is an unsigned `IntKind`, emits `E_UNSIGNED_NEG`.
- **Tag patterns (`Tag`, [`patterns.rs#L394-L552`](../../../crates/bf-types/src/patterns.rs#L394-L552)):** Records `name` in `self.matched_tags`. Handles `CheckedOverflow` (`#Ok(1)`, `#Overflow(0)`), `Ty::Variant` (existing arm, or extends open row via `add_open_variant_arm`, else `E_UNKNOWN_TAG`), and `Ty::Var` (allocates `fresh_open_variant` and unifies).
- **Nominal Tuple & Nominal Record (`NominalTuple` / `NominalRecord`, [`patterns.rs#L553-L765`](../../../crates/bf-types/src/patterns.rs#L553-L765)):** Enforces encapsulation via `check_nominal_internals_accessible(def_id, span, "destructure")`. Allocates fresh type/const args, unifies `Ty::Nominal`, and instantiates the nominal body. `NominalTuple` requires arity 1 and accepts `Newtype` or `Adt` (rejecting `Record`). `NominalRecord` checks duplicate fields, unknown fields (`E_UNKNOWN_FIELD`), and missing fields when `!has_rest` (`E_MISSING_PATTERN_FIELD`).
- **Structural Record (`Record`, [`patterns.rs#L766-L976`](../../../crates/bf-types/src/patterns.rs#L766-L976)):**
  - Matches **non-opaque nominal records** (checked via `check_nominal_row_accessible`).
  - Matches **anonymous `Ty::Record`**: if a field is absent from `rec_fields` but `tail` is `Some(rv)`, extends the open row by unifying `{ ..rv }` with `{ fname: fresh_var, ..fresh_tail }`.
  - Matches **`Ty::Var`**: constructs a closed record (or open record with lacks set `{ matched fields }` when `has_rest`) and unifies.
- **Array & Array Rest Patterns (`Array`, [`patterns.rs#L1028-L1138`](../../../crates/bf-types/src/patterns.rs#L1028-L1138)):**
  - Supports exact `[a, b]`, wildcard rest `[a, b, ..]`, and named rest `[a, b, ..rest]`.
  - Concrete length `len`: requires `elems.len() == len` when `rest.is_none()`, or `elems.len() <= len` when `rest.is_some()` (`E_PATTERN_ARITY`).
  - Symbolic length `len_dim`: when `rest.is_none()`, unifies `len_dim` with `ConstDim::Concrete(elems.len())`.
  - Named rest `..rest`: computes remaining length `Concrete(len.saturating_sub(elems.len()))` or symbolic `resolve_const_dim_lossy(ConstDim::Sub(len_dim, Concrete(elems.len())))`, binding `rest` as **immutable** `Ty::Array(elem_ty, rem_dim)`.

---

## 2. `match`, `if let`, `while let`, and `let` Orchestration

### `check_general_match` ([`patterns.rs#L1171-L1374`](../../../crates/bf-types/src/patterns.rs#L1171-L1374))

```mermaid
flowchart TD
    A["check_general_match(scrut_t, arms)"] --> B{"CheckedOverflow & 2 simple unguarded tag arms?"}
    B -- "Yes" --> C["Fast path: check_checked_overflow_match (MatchChecked)"]
    B -- "No" --> D["Loop over arms with (matrix, null_handled, eliminated_tags)"]
    D --> E["Restore saved_sc; check_pattern(...)"]
    E --> F["lower_exh_pat -> is_useful(matrix, row) -> W_UNREACHABLE_PATTERN?"]
    F --> G["Push bindings; check guard (apply when_true smart casts); check body"]
    G --> H{"arm.guard is None?"}
    H -- "Yes" --> I["Update null_handled, eliminated_tags; append rows to matrix"]
    H -- "No" --> J["Skip narrowing & matrix update"]
    I --> K["End of arms: join smart casts"]
    J --> K
    K --> L["Inferred open-variant sealing (top-level & mailbox #Msg)"]
    L --> M["find_missing_witness(matrix, scrut_ty) -> E_NON_EXHAUSTIVE_MATCH?"]
    M --> N["Return TypedExprKind::Match"]
```

#### Inferred Open-Variant & Mailbox `#Msg(...)` Sealing ([`patterns.rs#L1314-L1354`](../../../crates/bf-types/src/patterns.rs#L1314-L1354))

When a `match` has **no** unguarded catch-all arm (`Wildcard` or `Binding`), Blowfish performs two automatic row-sealing steps *before* running the final exhaustiveness check:

1. **Top-level inferred variant sealing:** If the scrutinee is `Ty::Variant { open_var: Some(oid) }` and `find_variant_row(oid)` is **not** in `self.explicit_open_variant_rows` (i.e., the user did not annotate `[..r]`), `subst.close_variant_row(oid)` seals the variant to the matched tags. This lets unannotated functions like `fn describe(res) { match res { #Ok(v) => ..., #Err(e) => ... } }` infer a closed exhaustive parameter variant.
2. **Nested mailbox `#Msg(...)` protocol sealing:** If `!has_catch_all`, `find_missing_witness` still reports a missing witness, and the scrutinee has an arm `"Msg"` whose single payload is an inferred open `Ty::Variant { open_var: Some(row) }` not in `explicit_open_variant_rows`, `subst.close_variant_row(row)` closes the inner protocol variant. This allows actor receive loops (`match inbox.recv() { #Msg(#Ping) => ..., #Msg(#Stop) => ..., #Closed => ... }`) to infer their message protocol without requiring a dead `_` arm.

### `if let`, `while let`, and `let`

- **`check_general_if_let`** ([`patterns.rs#L1377-L1476`](../../../crates/bf-types/src/patterns.rs#L1377-L1476)): Checks pattern + `then_block` + optional `else_branch`, performs `Never`-aware smart-cast joining, and lowers directly into a 2-arm `TypedExprKind::Match` (`[typed_pat => then_block, _ => else_t]`).
- **`check_while_let_stmt`** ([`patterns.rs#L1479-L1535`](../../../crates/bf-types/src/patterns.rs#L1479-L1535)): Invalidates locals mutated in the loop (`invalidate_mutated_in_loop`), checks pattern and body, rejects non-`Unit` `break` values (`E_TYPE_MISMATCH`), and emits `TypedStmt::WhileLet`.
- **`check_let_stmt`** ([`patterns.rs#L1538-L1641`](../../../crates/bf-types/src/patterns.rs#L1538-L1641)):
  - **Thread-confined `Inbox` bypass** ([`patterns.rs#L1547-L1557`](../../../crates/bf-types/src/patterns.rs#L1547-L1557)): If `self.local_inbox(value)` is true and the pattern is a simple binding with no conflicting type annotation, calls `check_expr_inner` instead of `check_expr` so binding the local `Inbox` handle doesn't trigger thread-confinement escape errors.
  - Simple `Binding` and `Wildcard` fast-path to `TypedStmt::Let`.
  - Structured patterns check `is_pattern_irrefutable` (`E_REFUTABLE_LET_PATTERN`), propagate outer `let mut` onto all inner bindings (`b_mut || is_mut`), and emit `TypedStmt::LetPat`.

---

## 3. Maranget Pattern-Matrix Usefulness & Witness Engine

Blowfish implements Luc Maranget's classic pattern-matrix decomposition algorithm ([`patterns.rs#L1679-L2158`](../../../crates/bf-types/src/patterns.rs#L1679-L2158)) for both **arm reachability** (`is_useful` -> `W_UNREACHABLE_PATTERN`) and **exhaustiveness checking with witness synthesis** (`find_missing_witness` -> `E_NON_EXHAUSTIVE_MATCH`).

### Step 1: Lowering Typed Patterns to Matrix Rows (`lower_exh_pat`)

`lower_exh_pat` ([`patterns.rs#L1679-L1762`](../../../crates/bf-types/src/patterns.rs#L1679-L1762)) translates a `TypedPattern` into `Vec<ExhPat>` (multiple rows when `Or` patterns expand via Cartesian product in `expand_exh_tuple`):
- `Wildcard` / `Binding` -> `[ExhPat::Wild]`.
- `Or(alts)` -> flat-map union of all alternatives.
- `Some(inner)` -> `Ctor(Some, [p])`.
- `NominalWrap(inner)` -> `Ctor(Product(1), [p])`.
- `Tuple(elems)` -> `Ctor(Product(n), elems)`.
- `Array { elems, .. }` -> pads prefix `elems` with trailing `ExhPat::Wild` up to concrete `len` (`Ctor(Product(len), padded)`).
- `Record { fields }` -> aligns fields into canonical `record_field_order(&pat.ty)` (`BTreeMap` key order for anonymous records, declaration order for nominal records), inserting `ExhPat::Wild` for omitted fields (`..`).

### Step 2: Type Constructor Enumeration (`type_constructors`)

`type_constructors` ([`patterns.rs#L1796-L1879`](../../../crates/bf-types/src/patterns.rs#L1796-L1879)) maps a `Ty` to `(constructors, is_complete_finite_set)`:

| Type | Constructors `(ExhCtor, sub_tys)` | `is_complete` |
|---|---|---|
| `Unit` | `[(Unit, [])]` | `true` |
| `Bool` | `[(Bool(true), []), (Bool(false), [])]` | `true` |
| `T?` (`Nullable`) | `[(Null, []), (Some, [T])]` | `true` |
| `CheckedOverflow(T)` | `[(Tag("Ok", 1), [T]), (Tag("Overflow", 0), [])]` | `true` |
| `Variant { arms, open_var }` | `[(Tag(k, len(ps)), ps) for k, ps in arms]` | `open_var is None` |
| `Tuple(es)` | `[(Product(len(es)), es)]` | `true` |
| `Array(T, Concrete(n))` (`n <= 64`) | `[(Product(n), [T] * n)]` | `true` |
| `Array(T, Concrete(n))` (`n > 64` or symbolic) | `[]` | `false` |
| `Record { fields, .. }` | `[(Product(n), field_tys)]` | `true` |
| `Nominal` (`Record` / `Newtype` / `Adt`) | `[(Product(n), ...)]` (`Adt` wraps closed `Variant` in `Product(1)`) | `true` |
| `Int`, `Float`, `Char`, `Str`, `Var`, others | `[]` | `false` |

### Step 3: Matrix Specialization, Usefulness & Recursive-Safe Witness Search

```python
# TypeChecker::specialize_matrix — patterns.rs#L1881-L1905
# TypeChecker::default_matrix    — patterns.rs#L1907-L1915
# TypeChecker::is_useful         — patterns.rs#L1917-L1972
def specialize_matrix(matrix: list[list[ExhPat]], ctor: ExhCtor, arity: int) -> list[list[ExhPat]]:
    out = []
    for row in matrix:
        match row[0]:
            case ExhPat.Wild:
                out.append([ExhPat.Wild] * arity + row[1:])
            case ExhPat.Ctor(c, sub) if c == ctor:
                padded = sub + [ExhPat.Wild] * max(0, arity - len(sub))
                out.append(padded + row[1:])
    return out

def default_matrix(matrix: list[list[ExhPat]]) -> list[list[ExhPat]]:
    return [row[1:] for row in matrix if row and row[0] == ExhPat.Wild]

def is_useful(self, matrix: list[list[ExhPat]], row: list[ExhPat], tys: list[Ty]) -> bool:
    if not row:
        return len(matrix) == 0
    if not matrix:
        return True
    match row[0]:
        case ExhPat.Ctor(ctor, sub):
            ctors, _ = self.type_constructors(tys[0])
            sub_tys = lookup_sub_tys(ctors, ctor, default=[Ty.unit()] * len(sub))
            spec_m = specialize_matrix(matrix, ctor, len(sub_tys))
            spec_r = pad(sub, len(sub_tys)) + row[1:]
            return self.is_useful(spec_m, spec_r, sub_tys + tys[1:])
        case ExhPat.Wild:
            ctors, is_complete = self.type_constructors(tys[0])
            seen = {r[0].ctor for r in matrix if isinstance(r[0], ExhPat.Ctor)}
            if is_complete and all(c in seen for c, _ in ctors):
                return any(
                    self.is_useful(
                        specialize_matrix(matrix, c, len(st)),
                        [ExhPat.Wild] * len(st) + row[1:],
                        st + tys[1:],
                    )
                    for c, st in ctors
                )
            return self.is_useful(default_matrix(matrix), row[1:], tys[1:])
```

```python
# TypeChecker::find_witness_vec — patterns.rs#L1979-L2089
def find_witness_vec(self, matrix: list[list[ExhPat]], tys: list[Ty]) -> Optional[list[str]]:
    if not tys:
        return [] if not matrix else None
    if not matrix:
        return [self.default_witness_for_ty(t) for t in tys]

    ctors, is_complete = self.type_constructors(tys[0])
    seen = {r[0].ctor for r in matrix if isinstance(r[0], ExhPat.Ctor)}

    # CRITICAL TERMINATION GUARD for recursive nominal ADTs (List / Tree / Node):
    # If every row in column 0 is Wild, NEVER expand tys[0] into constructors.
    if not seen:
        rest_w = self.find_witness_vec(default_matrix(matrix), tys[1:])
        return None if rest_w is None else [self.default_witness_for_ty(tys[0])] + rest_w

    if is_complete and ctors:
        missing = next(((c, st) for c, st in ctors if c not in seen), None)
        if missing is not None:
            miss_c, miss_st = missing
            # Case A: Missing constructor isn't covered by Wild rows -> synthesize witness immediately
            if (rest_w := self.find_witness_vec(default_matrix(matrix), tys[1:])) is not None:
                sub_ws = [self.default_witness_for_ty(t) for t in miss_st]
                return [self.format_witness_ctor(tys[0], miss_c, sub_ws)] + rest_w
            # Case B: Wild rows cover missing ctors -> only recurse into ctors actually refined in matrix
            for c, st in ctors:
                if c in seen:
                    if (sub_w := self.find_witness_vec(specialize_matrix(matrix, c, len(st)), st + tys[1:])) is not None:
                        return [self.format_witness_ctor(tys[0], c, sub_w[:len(st)])] + sub_w[len(st):]
            return None
        # Complete signature: all finite constructors appear in `seen` -> check each
        for c, st in ctors:
            if (sub_w := self.find_witness_vec(specialize_matrix(matrix, c, len(st)), st + tys[1:])) is not None:
                return [self.format_witness_ctor(tys[0], c, sub_w[:len(st)])] + sub_w[len(st):]
        return None
    else:
        # Incomplete / infinite domain (scalars, >64-elem arrays, open variants)
        rest_w = self.find_witness_vec(default_matrix(matrix), tys[1:])
        if rest_w is None:
            return None
        # For open variants, prefer naming an uncovered known tag before falling back to `_ (open variant tail)`
        head_w = format_uncovered_open_variant_or_wild(tys[0], seen)
        return [head_w] + rest_w
```

### Call Stack: Checking a `match` with Row Narrowing & Exhaustiveness

```text
TypeChecker::check_expr (ast::ExprKind::Match) (lib.rs)
 └─ TypeChecker::check_general_match (patterns.rs#L1171)
     ├─ [per arm] TypeChecker::check_pattern (patterns.rs#L68)
     │   ├─ [Binding + eliminated_tags] TypeChecker::narrow_variant_ty (patterns.rs#L1653)
     │   │   └─ TypeSubst::fresh_narrowed_variant_row
     │   └─ [Or] recursively checks alts with reuse_ids: Some(&id_map) (patterns.rs#L163)
     ├─ [per arm] TypeChecker::lower_exh_pat (patterns.rs#L1679)
     ├─ [per arm] TypeChecker::is_useful -> W_UNREACHABLE_PATTERN if false (patterns.rs#L1917)
     ├─ [unguarded arm] collect_covered_variant_tags / pattern_covers_null / matrix.push
     ├─ [post-arms] close_variant_row (inferred top-level or mailbox #Msg open row) (patterns.rs#L1314-L1354)
     └─ TypeChecker::find_missing_witness (patterns.rs#L1974)
         └─ TypeChecker::find_witness_vec (patterns.rs#L1979)
             ├─ TypeChecker::type_constructors (patterns.rs#L1796)
             ├─ TypeChecker::specialize_matrix / default_matrix (patterns.rs#L1881-L1915)
             └─ TypeChecker::format_witness_ctor (patterns.rs#L2098)
```
