# Numeric Widening, Smart-Casts & Const Evaluation

## Executive Brief

This document covers three self-contained helper modules inside `crates/bf-types/src/` and how `TypeChecker` ([lib.rs](../../../crates/bf-types/src/lib.rs)) integrates them across Stage 2 inference and Stage 3 monomorphization:

1. **`widening.rs`** ([widening.rs](../../../crates/bf-types/src/widening.rs#L1-L91)) — Site-local lossless numeric widening (`can_widen`) and integer-first deterministic join (`numeric_join`), consumed by `coerce_or_error`, `join_types`, `eval_const_expr`, and `wrap_widen`.
2. **`smart_cast.rs`** ([smart_cast.rs](../../../crates/bf-types/src/smart_cast.rs#L1-L406)) — Flow-sensitive nullability narrowing (`T? -> T`) on statically addressable places (`x`, `cfg.port`, `t.0`), boolean refinement algebra (`not`/`and`/`or`), early-divergence propagation, and sound `mut`-write / loop-body invalidation.
3. **`const_eval.rs`** ([const_eval.rs](../../../crates/bf-types/src/const_eval.rs#L1-L419)) — Symbolic `ConstDim` normalization and checked `usize` evaluation for const generics (`[T; N + 1]`), plus checked fixed-width integer range/arithmetic helpers powering dependency-ordered `const` evaluation and immortal `.rodata` lowering (`header == 0`).

---

## 1. Lossless Numeric Widening & Integer-First Join (`widening.rs`)

### Widening Lattice

`can_widen(from, to)` ([widening.rs](../../../crates/bf-types/src/widening.rs#L16-L52)) defines a strict partial order (reflexive when `from == to`) containing only **value-preserving** conversions:

- **Signed chain:** `i8 -> i16 -> i32 -> i64 -> i128`, plus `i8/i16/i32 -> isize`.
- **Unsigned chain:** `u8 -> u16 -> u32 -> u64 -> u128`, plus `u8/u16/u32 -> usize`.
- **Unsigned to strictly wider signed:** `u8 -> i16..i128`, `u16 -> i32..i128`, `u32 -> i64..i128`, `u64 -> i128`.
- **Float chain:** `f32 -> f64`.
- **Exact IEEE-754 integer-to-float:** `i8/u8/i16/u16 -> f32 | f64` (fit exactly in `f32`'s 24-bit mantissa) and `i32/u32 -> f64` (fit exactly in `f64`'s 53-bit mantissa). `i64`/`u64` never widen implicitly to `f64`.

```mermaid
flowchart LR
    u8["u8"] --> u16["u16"] --> u32["u32"] --> u64["u64"] --> u128["u128"]
    i8["i8"] --> i16["i16"] --> i32["i32"] --> i64["i64"] --> i128["i128"]

    u8 --> i16
    u16 --> i32
    u32 --> i64
    u64 --> i128

    u8 --> usize["usize"]
    u16 --> usize
    u32 --> usize
    i8 --> isize["isize"]
    i16 --> isize
    i32 --> isize

    u8 --> f32["f32"]
    i8 --> f32
    u16 --> f32
    i16 --> f32
    f32 --> f64["f64"]
    u32 --> f64
    i32 --> f64
```

> [!IMPORTANT]
> **`isize` / `usize` Asymmetry (`widening.rs#L24-L34` vs `numeric_join`):** Although the doc comment notes preserving platform-width explicitness, `can_widen` *does* allow lossless 8/16/32-bit widening into `isize`/`usize` (`i8/i16/i32 -> isize` and `u8/u16/u32 -> usize`, which are lossless on all 32-bit and 64-bit targets). Conversely, `i64 -> isize`, `u64 -> usize`, and *all* widening out of `isize`/`usize` to fixed-width types are forbidden. Furthermore, `INT_CANDIDATES` in `numeric_join` intentionally excludes `isize`/`usize`, so mixed-sign joins like `join(u16, isize)` return `None` (`E_NO_LOSSLESS_JOIN`).

### Integer-First Deterministic Join (`numeric_join`)

`numeric_join` — [widening.rs](../../../crates/bf-types/src/widening.rs#L59-L91)

```python
INT_CANDIDATES = [I16, U16, I32, U32, I64, U64, I128, U128]

def numeric_join(a: HirType, b: HirType) -> Optional[HirType]:
    if a == b and a.is_numeric():
        return a
    if can_widen(a, b):
        return b
    if can_widen(b, a):
        return a

    # Integer-to-integer LUB: strictly prefers an integer over float promotion.
    # e.g. join(u16, i16) = i32, join(u32, i32) = i64, join(u64, i64) = i128.
    # Mixing int + float ONLY succeeds via direct `can_widen` above, so
    # `i32 + f32` returns None (never silently double-jumps to `f64`).
    if a.is_int() and b.is_int():
        for cand in INT_CANDIDATES:
            if can_widen(a, cand) and can_widen(b, cand):
                return cand
    return None
```

### Compiler Integration (`lib.rs`)

- **Checking:** `TypeChecker::coerce_or_error` ([lib.rs](../../../crates/bf-types/src/lib.rs#L10421-L10430)) uses `can_widen` for site-local coercion; `TypeChecker::join_types` ([lib.rs](../../../crates/bf-types/src/lib.rs#L10539-L10554)) uses `numeric_join` for binary arithmetic, `if`/`else`, `match`, and array elements (emitting `E_NO_LOSSLESS_JOIN` on `None`).
- **HIR Lowering (`wrap_widen` — [lib.rs](../../../crates/bf-types/src/lib.rs#L10582-L10620)):** During Stage 3 lowering, wraps concrete values in `HirExprKind::Widen { from, to, expr }` (and recursively applies numeric widening inside `T -> T?` via `HirExprKind::MakeSome`).

---

## 2. Flow-Sensitive Smart-Casts & `mut` Invalidation (`smart_cast.rs`)

### Data Structures & Path Overlap Invariant

`SmartPlace`, `SmartCastState`, `CondRefinements` — [smart_cast.rs](../../../crates/bf-types/src/smart_cast.rs#L21-L97)

```python
@dataclass(frozen=True)
class SmartPlace:
    root: LocalId
    fields: tuple[str, ...]   # Field names ("port") or tuple indices (".0")

    def overlaps(self, written: "SmartPlace") -> bool:
        """True if `written` is a prefix of `self` OR `self` is a prefix of `written`."""
        if self.root != written.root:
            return False
        n = min(len(self.fields), len(written.fields))
        return self.fields[:n] == written.fields[:n]

@dataclass
class SmartCastState:
    non_null: set[SmartPlace]  # Places currently proven non-null (narrowed T? -> T)

    def invalidate_place(self, written: SmartPlace):
        self.non_null = {p for p in self.non_null if not p.overlaps(written)}

    def invalidate_local(self, root: LocalId):
        self.non_null = {p for p in self.non_null if p.root != root}

    def intersect(self, other: "SmartCastState") -> "SmartCastState":
        return SmartCastState(self.non_null & other.non_null)

@dataclass
class CondRefinements:
    when_true: set[SmartPlace]
    when_false: set[SmartPlace]
```

**Place Extraction Rules:**
- `extract_ast_smart_place` ([smart_cast.rs](../../../crates/bf-types/src/smart_cast.rs#L100-L122)) walks pure chains of `Ident`, `FieldAccess`, and `TupleIndex` (encoding tuple index `k` as `".k"`). Any dynamic indexing `[i]`, call, or expression returns `None` and is ineligible for smart-casting.
- `extract_place_prefix` ([smart_cast.rs](../../../crates/bf-types/src/smart_cast.rs#L125-L140)) extracts the static prefix of an assignment target `Place` up to the first dynamic `PlaceProj::Index(_)`. Because `overlaps` matches prefixes in both directions, mutating `a.items[i] = v` invalidates `a.items`, `a.items.*`, and `a` safely.

### Boolean Condition Refinement Algebra

`analyze_cond_refinements` — [smart_cast.rs](../../../crates/bf-types/src/smart_cast.rs#L143-L221)

```python
def analyze_cond_refinements(cond: Expr, lookup) -> CondRefinements:
    match cond.kind:
        case Unary(Not, inner):
            r = analyze_cond_refinements(inner, lookup)
            return CondRefinements(when_true=r.when_false, when_false=r.when_true)
        case Binary(Ne, lhs, rhs):      # `p != null` or `null != p`
            p = extract_non_null_side(lhs, rhs, lookup)
            return CondRefinements(when_true={p} if p else set(), when_false=set())
        case Binary(Eq, lhs, rhs):      # `p == null` or `null == p`
            p = extract_non_null_side(lhs, rhs, lookup)
            return CondRefinements(when_true=set(), when_false={p} if p else set())
        case Binary(And, lhs, rhs):
            # True iff BOTH true -> union; False if EITHER false -> intersection
            ra, rb = analyze_cond_refinements(lhs, lookup), analyze_cond_refinements(rhs, lookup)
            return CondRefinements(
                when_true=ra.when_true | rb.when_true,
                when_false=ra.when_false & rb.when_false,
            )
        case Binary(Or, lhs, rhs):
            # True if EITHER true -> intersection; False iff BOTH false -> union
            ra, rb = analyze_cond_refinements(lhs, lookup), analyze_cond_refinements(rhs, lookup)
            return CondRefinements(
                when_true=ra.when_true & rb.when_true,
                when_false=ra.when_false | rb.when_false,
            )
        case _:
            return CondRefinements(set(), set())
```

### Smart-Cast Lifecycle & Control-Flow Integration (`lib.rs`)

```mermaid
stateDiagram-v2
    [*] --> Nullable: "Binding x: T?"
    Nullable --> Narrowed: "Enter if/while/match-guard/short-circuit proving x != null"
    Nullable --> Narrowed: "Survive diverging branch (if x == null { return/panic })"
    Narrowed --> Narrowed: "Read x / x.f -> wraps TypedExprKind::UnwrapNullable"
    Narrowed --> Suppressed: "Inside `x == null`, `x != null`, or `mut x` arg"
    Suppressed --> Narrowed: "Restore suppress_smart_cast"
    Narrowed --> Nullable: "Assign x = ... / x.f = ... / f(mut x) / loop pre-invalidation"
    Narrowed --> Nullable: "Branch join (intersect) where sibling does not prove non-null"
```

Key integration points in `lib.rs` (plus `patterns.rs` for `match` guards):
- **Insertion (`maybe_apply_smart_cast` — [lib.rs](../../../crates/bf-types/src/lib.rs#L6972-L6995)):** Called on `Ident`, `FieldAccess`, and `TupleIndex` reads. Unless `self.suppress_smart_cast` is `true`, if the AST place is in `self.smart_casts.non_null` and its type is `Nullable(inner)`, wraps the expression in `TypedExprKind::UnwrapNullable(expr)` with type `inner`.
- **Suppression (`suppress_smart_cast`):** Temporarily enabled when checking `lhs`/`rhs` of `== null` / `!= null` ([lib.rs](../../../crates/bf-types/src/lib.rs#L8600-L8606)) and when checking a `mut` call argument ([lib.rs](../../../crates/bf-types/src/lib.rs#L9481-L9495)), preventing an already-narrowed `x` from unwrapping to `T` when the expression needs the original `T?` storage type.
- **Short-circuit `and` / `or` (`check_binary` — [lib.rs](../../../crates/bf-types/src/lib.rs#L8516-L8539)):** Applies `lhs`'s `when_true` before checking `rhs` of `and` (`x != null and x.len() > 0`), and `lhs`'s `when_false` before checking `rhs` of `or` (`x == null or x.len() == 0`), restoring `smart_casts` afterwards.
- **`If` & early divergence ([lib.rs](../../../crates/bf-types/src/lib.rs#L7599-L7650)):**
  - Checks `then` with `when_true`, `else` with `when_false`.
  - If `then` diverges (`is_never(&then_t.ty)`), the post-`if` state becomes `else_sc` (so `if x == null { return }` leaves `x` narrowed to `T` for the rest of the block!). Symmetrically if `else` diverges, `then_sc` survives. Otherwise `then_sc.intersect(&else_sc)`.
- **Loop pre-invalidation (`collect_mutated_var_names_in_block` — [smart_cast.rs](../../../crates/bf-types/src/smart_cast.rs#L226-L388), `invalidate_mutated_in_loop` — [lib.rs](../../../crates/bf-types/src/lib.rs#L6997-L7014)):**
  - Before entering `while`, `for`, or `loop`, walks the entire AST body (and loop header) collecting every variable name mutated by `Assign`, `mut` call args, or **any `MethodCall`/`OptMethodCall` receiver root** (conservatively assuming any method call might take `mut self`, because method dispatch has not run yet).
  - Invalidates every matching `LocalId` in `smart_casts` *before* checking the loop condition/body so a pre-loop non-null proof cannot unsoundly leak into iteration 2+.
- **Closure isolation (`check_closure_expr` — [lib.rs](../../../crates/bf-types/src/lib.rs#L6830-L6835)):** Saves and clears `smart_casts` on entry to a closure body so outer `LocalId`s cannot collide with closure-local `LocalId(0..)` slots.

### Call-Stack: Smart-Cast Refinement & Mutation Invalidation

```text
TypeChecker::check_expr_inner(If { cond, then_block, else_branch }) [lib.rs#L7599]
  ├─ check_expr(cond, Some(Bool))                                   [lib.rs#L7146]
  │    └─ check_binary(Ne, x, null)                                 [lib.rs#L8598]
  │         ├─ suppress_smart_cast = true                           [lib.rs#L8604]
  │         └─ check_expr(x) -> returns T? (no unwrap)
  ├─ analyze_cond_refinements_in_scope(cond)                        [lib.rs#L6965]
  │    └─ smart_cast::analyze_cond_refinements(cond, lookup)        [smart_cast.rs#L143]
  │         └─ extract_ast_smart_place(x) -> SmartPlace(root, [])   [smart_cast.rs#L100]
  ├─ smart_casts.apply_refinements(&refinements.when_true)          [smart_cast.rs#L65]
  ├─ check_block(then_block)                                        [lib.rs#L7004]
  │    ├─ Read `x`: maybe_apply_smart_cast -> UnwrapNullable(x): T  [lib.rs#L6972]
  │    └─ Assign `x = null`: check_stmt(Assign)                     [lib.rs#L7042]
  │         └─ smart_casts.invalidate_local(id)                     [smart_cast.rs#L76]
  └─ post-if merge: diverge check or then_sc.intersect(&else_sc)    [smart_cast.rs#L81]
```

---

## 3. Const Dimension Algebra, Checked Const Eval & `.rodata` Lowering (`const_eval.rs`)

### `ConstDim` Symbolic Algebra

`ConstDim` ([const_eval.rs](../../../crates/bf-types/src/const_eval.rs#L9-L266)) represents compile-time `usize` array lengths and const generic arguments (`[T; N]`, `[T; N + 1]`, `Matrix[Int, R, C]`):

```python
class ConstDim(Enum):
    Concrete(n: int)           # usize
    Var(id: int)               # Const generic variable ?N<id>
    Add(a: ConstDim, b: ConstDim)
    Sub(a: ConstDim, b: ConstDim)
    Mul(a: ConstDim, b: ConstDim)
    Div(a: ConstDim, b: ConstDim)
    Mod(a: ConstDim, b: ConstDim)
```

**Algebraic Normalization (`resolve_and_simplify` — [const_eval.rs](../../../crates/bf-types/src/const_eval.rs#L22-L163)):**
- Caps substitution recursion depth at `64` (`"const expression evaluation depth exceeded"`).
- Evaluates concrete pairs with checked `usize` arithmetic (`checked_add`, `checked_sub`, `checked_mul`, `checked_div`, `checked_rem`), returning descriptive error strings on overflow, negative underflow, or division/remainder by zero.
- Canonicalizes symbolic expressions so syntactically different but equivalent dimensions unify cleanly during Stage 2:
  - **Identities:** `0 + X -> X`, `X + 0 -> X`, `X - 0 -> X`, `0 * X -> 0`, `1 * X -> X`, `X / 1 -> X`.
  - **Constant-right & associative folding:** `k + X -> X + k`, `(X + k1) + k2 -> X + (k1 + k2)`, `(X + k1) - k2 -> X | X + (k1 - k2) | X - (k2 - k1)`, `(X - k1) - k2 -> X - (k1 + k2)`, `k * X -> X * k`.
  - **Variable ordering:** `Var(x) + Var(y)` and `Var(x) * Var(y)` sort to `min(x, y)` on the left when `x > y`.
  - **Division/mod by zero:** `X / 0` and `X % 0` fail eagerly even when `X` is symbolic!

> [!WARNING]
> **Deferred Underflow Check on Symbolic Cancellation:** Notice `fold_sub` cancels `(X + k) - k -> X` symbolically, whereas `fold_add` intentionally does *not* cancel `(X - k) + k` blindly because `X - k` could underflow when `X < k`. Exact bounds/underflow checking for all compound symbolic expressions happens at Stage 3 monomorphization via `ConstDim::eval_concrete` ([const_eval.rs](../../../crates/bf-types/src/const_eval.rs#L225-L266)).

### Const Dimension Unification (`TypeSubst::unify_const_dim` — [lib.rs](../../../crates/bf-types/src/lib.rs#L414-L469))

1. Simplifies both sides via `resolve_and_simplify(&self.const_bindings)`.
2. Binds `Var(id)` to `other` after an occurs check (`other.contains_var(id)`).
3. Performs **linear affine solving** against concrete targets:
   - `Var(v) + k == Concrete(c)` ⇒ `v = c.checked_sub(k)?`
   - `Var(v) - k == Concrete(c)` ⇒ `v = c.checked_add(k)?`
4. **Deferred compound equality:** If both sides remain symbolic compound expressions (e.g., `N + 1` vs `M + 1`, or `(A + B)` vs `(B + A)`), records `(ra, rb, span)` in `self.deferred_const_eqs` and succeeds optimistically; Stage 3 monomorphization re-evaluates both sides with `eval_concrete` once all const vars are concrete.

### Checked Integer Arithmetic & Range Validation

- `check_signed_range(v: i128, k: IntKind)` ([const_eval.rs](../../../crates/bf-types/src/const_eval.rs#L283-L298)) and `check_unsigned_range(v: u128, k: IntKind)` ([const_eval.rs](../../../crates/bf-types/src/const_eval.rs#L301-L315)) enforce exact bit-width bounds (`Isize` uses `i64::MIN..=i64::MAX`, `Usize` uses `0..=u64::MAX`).
- `eval_const_int_binop(op, lhs, rhs, k)` ([const_eval.rs](../../../crates/bf-types/src/const_eval.rs#L318-L419)) evaluates `+`, `-`, `*`, `/`, `%`, and comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`) on same-`IntKind` `HirConstVal::Int`/`Uint` operands using checked `i128`/`u128` ops (catching `i128::MIN / -1` and `% -1` overflow via `checked_div`/`checked_rem`), then validates the result fits in `k`.

### Dependency-Ordered `const` Evaluation & Immortal `.rodata` Lowering (`lib.rs`)

```mermaid
flowchart TD
    P1["Pass 1: Iterate const_order"] --> ENS["ensure_const_evaluated(mod, name)"]
    ENS --> ST{"const_eval_state?"}
    ST -- "InProgress" --> CYC["Error: E_CONST_EVAL (cyclic dependency)"]
    ST -- "Done" --> CACHED["Return cached ConstEntry"]
    ST -- "None" --> MARK["Mark InProgress, switch cur_module_id"]
    MARK --> EVAL["eval_const_expr(&cd.value, &resolved_ty)"]
    EVAL --> REF{"References another const?"}
    REF -- "Yes" --> ENS
    EVAL --> DONE["Mark Done"]
    DONE --> CLASS{"Scalar primitive\n(Int/Uint/Float/Bool/Char/Unit)?"}
    CLASS -- "Yes" --> INLINE["rodata_id = None\n(const_to_typed_expr inlines literal)"]
    CLASS -- "No (Str/Bytes/Array/Tuple/Record/Variant/Nullable)" --> RODATA["Push to rodata_consts -> rodata_id = Some(id)\n(const_to_typed_expr emits ConstRef { const_id },\nimmortal header == 0 in .rodata)"]
```

Non-obvious details in `ensure_const_evaluated` ([lib.rs](../../../crates/bf-types/src/lib.rs#L4532-L4606)) and `eval_const_expr` ([lib.rs](../../../crates/bf-types/src/lib.rs#L4608-L5277)):
- **Exact `MIN` signed literal negation ([lib.rs](../../../crates/bf-types/src/lib.rs#L4855-L4880)):** `Unary(Neg, IntLit(v))` special-cases `v == k.min_signed().unsigned_abs()` before converting to `i128`, so `-128` (`i8`) and `-170141183460469231731687303715884105728` (`i128`) evaluate without intermediate positive-range overflow.
- **Supported compile-time expressions:** Scalars, `null`/`T -> T?` wrapping, checked int/float arithmetic, `Str + Str` concatenation, `and`/`or`/`not`, `[e1, e2]`, `[elem; count]`, tuples, structural & nominal records (with optional fields auto-filled as `HirConstVal::Null` and `check_nominal_internals_accessible` enforced), nominal newtype/ADT constructors (`UserId(42)`), structural `#Tag(...)`, and references to other `const` items (`Ident`, `Path`, `TypeRef`, `mod.CONST`). Arbitrary function calls fail with `E_CONST_EVAL`.
- **Widening quirk on const references:** `TypeRef`/`Path` const references ([lib.rs](../../../crates/bf-types/src/lib.rs#L4752-L4774)) permit lossless integer widening (`can_widen`) into the target const type, whereas single-segment `Ident` and `mod.CONST` references require exact type equality with `res_ty`.
- **Scalar vs `.rodata` lowering (`const_to_typed_expr` — [lib.rs](../../../crates/bf-types/src/lib.rs#L6622-L6655)):** Scalar constants (`rodata_id == None`) materialize directly as inline `TypedExprKind::IntLit`/`FloatLit`/`BoolLit`/`CharLit`/`UnitLit` expressions; all heap/composite constants (`Str`, `Bytes`, `Array`, `Tuple`, `Record`, `Variant`, `Nullable`) allocate an entry in `self.rodata_consts` (`format!("{module}_{name}")`) and materialize as `TypedExprKind::ConstRef { const_id }`, which Stage 3 and codegen emit into immutable `.rodata` with an immortal RC header (`header == 0`).
