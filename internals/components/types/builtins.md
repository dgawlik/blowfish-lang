# Built-in Types, Desugarings, Collections & `std::testing` (`bf-types::builtins`)

> **Source:** [`crates/bf-types/src/builtins.rs`](../../../crates/bf-types/src/builtins.rs) (3,643 lines)

## Executive Brief

`bf-types::builtins` implements typechecking and early HIR-level desugaring for Blowfish's built-in language constructs, core value-semantic collections, iterator protocols, error propagation, and testing intrinsics. Every method here is an `impl<'a> TypeChecker<'a>` extension invoked by the core expression/statement checker in [`crates/bf-types/src/lib.rs`](../../../crates/bf-types/src/lib.rs).

- **Inputs:** Untyped `bf_syntax::ast` nodes (`Expr`, `Stmt`, `Place`, `Pattern`, `CallArg`, `InterpPart`, `TypeArg`), active `TypeSubst` inference state, lexical scopes, `SmartCastState`, and `BuiltInIterDefs` nominal definitions (`VecIter`, `ArrayIter`, `BytesIter`, `StrIter`, `CharIndices`).
- **Outputs:** `TypedExpr` and `TypedStmt` nodes (containing `CtorOp`, `ReadMethodOp`, `MutMethodOp`, `CollectionMap`/`Filter`/`Fold`, `ForRange`/`ForCollection`, `Try`, `ToStr`, `Hash`, `Testing*`), plus lifted `expect_exit_thunks` entries stored on `TypeChecker` for subprocess test execution.
- **Upstream / Downstream Boundaries:**
  - *Upstream:* [`TypeChecker::check_method_call`](../../../crates/bf-types/src/lib.rs#L9544-L9915), statement checking (`for`, indexed/projected assignment), and expression checking (`#Tag`, `?`, `??`, `..`, `"..."` interpolation, `a[i]`, `a.b`).
  - *Downstream:* Monomorphizer (`mono.rs`), post-mono aliasing pass ([`aliasing.rs`](../../../crates/bf-types/src/aliasing.rs)), and Perceus IR lowering (`bf-ir`).

### Critical Invariants

1. **Snapshot-based UTF-8 iterators use byte offsets, not scalar indices.** `StrIter` and `CharIndices` store `{ data: Str, idx: usize }` where `idx` is a UTF-8 byte offset. `.next()` decodes one scalar in $O(1)$ via `ReadMethodOp::StrDecode(data, idx)` and advances by `ReadMethodOp::CharUtf8Len(val)` rather than rescanning from byte 0.
2. **Protocol iterators desugar to `WhileLet` before monomorphization.** User `Iterable`/`Iterator` `for` loops and iterator `.map`/`.filter`/`.fold` combinators are lowered directly into `TypedStmt::WhileLet` blocks during typechecking so downstream monomorphization and Perceus IR lowering need no special protocol-iterator IR nodes.
3. **Higher-order callbacks are effect-polymorphic.** Built-in `.map`/`.filter`/`.fold` bind the callback's effect row to a fresh open effect row (`fresh_effect_row_open`), check caller purity via `enforce_callback_effects`, and propagate every concrete callback effect into the enclosing function.
4. **`expect_exit` thunks are strictly isolated.** `testing.expect_exit(code, effect fn() { ... })` clears lexical scopes, loops, and `next_local_id` while typechecking the thunk so no enclosing locals can be captured; each thunk runs as a standalone entry point in a spawned child subprocess.
5. **Mutating built-in methods preserve nested `Place` trees.** When `recv` is not a direct `Local`, `MutMethodCall.place` carries `Some(Box::new(recv))` so downstream `aliasing.rs` (`check_place`) and `bf-ir` split/restore can verify and update nested mutable containers (e.g. `s.items.push(x)`).

---

## Core Internal Data Structures

```python
# crates/bf-types/src/builtins.rs#L7-L24
class BuiltinIterKind(Enum):
    VEC = "Vec"
    ARRAY = "Array(ConstDim)"
    BYTES = "Bytes"
    STR = "Str"
    CHAR_INDICES = "CharIndices"

class ResolvedIterStep(Enum):
    BUILTIN = "Builtin(BuiltinIterKind)"
    USER_FN = "UserFn(fn_id: FnId, param_ty: Ty, ret_ty: Ty, call_inst: Optional[CallInst])"
```

---

## 1. `for` Loops & UFCS Iterator Protocol Lowering

Blowfish's `for pat in iter { body }` statement (`check_for_stmt`, [`builtins.rs#L47-L133`](../../../crates/bf-types/src/builtins.rs#L47-L133)) classifies the iterable into three progressively more general tiers so hot counter loops and CoW collection scans avoid iterator-struct overhead while user-defined iterators work seamlessly through UFCS.

```mermaid
flowchart TD
    A["check_for_stmt(pat, iter, body)"] --> B{"AST is Range literal with both start & end?"}
    B -- "Yes" --> C["TypedStmt::ForRange (zero-overhead counter loop)"]
    B -- "No" --> D["check_expr(iter) -> resolved"]
    D --> E{"Vec[T], [T; N], Bytes, or bounded Range[T]?"}
    E -- "Yes" --> F["TypedStmt::ForCollection"]
    E -- "No" --> G["try_desugar_protocol_for_loop"]
    G --> H{"resolve_protocol_iterator"}
    H -- "Str" --> I["Wrap in StrIter { data, idx: 0 }"]
    H -- "Builtin *Iter or UFCS next(mut self)" --> J["Use src directly"]
    H -- "UFCS iter(self) unique match" --> K["Synthesize Call(iter, [src])"]
    I --> L["Resolve .next(): Builtin or UserFn -> [#Next(T) | #Done]"]
    J --> L
    K --> L
    L --> M["TypedBlock: let mut __for_it = init; while let #Next(pat) = step { body }"]
    H -- "None" --> N["Emit E_NOT_ITERABLE"]
```

> [!IMPORTANT]
> **`Str` intentionally skips Tier 2 (`ForCollection`).** Unlike `Vec[T]`, `[T; N]`, and `Bytes`, `Str` is not fixed-stride addressable per scalar. `check_for_stmt` lets `Str` fall through to Tier 3, where `resolve_protocol_iterator` ([`builtins.rs#L478-L575`](../../../crates/bf-types/src/builtins.rs#L478-L575)) wraps it into a `StrIter` so UTF-8 byte-offset advancement happens uniformly inside `build_builtin_iter_next_expr`.

### Algorithm: `check_for_stmt` & Protocol Iterator Resolution

```python
# TypeChecker::check_for_stmt — builtins.rs#L47-L133
# TypeChecker::resolve_protocol_iterator — builtins.rs#L478-L575
# TypeChecker::try_desugar_protocol_for_loop — builtins.rs#L639-L726
def check_for_stmt(self, pattern: Pattern, iter_ast: Expr, body: Block, span: Span) -> TypedStmt:
    # Tier 1: Direct range literal `a..b` or `a..=b`
    if isinstance(iter_ast.kind, ExprKind.Range) and iter_ast.start and iter_ast.end:
        s_t = self.check_expr(iter_ast.start, None)
        e_t = self.check_expr(iter_ast.end, expected=s_t.ty)
        var_ty = self.join_types(s_t.ty, e_t.ty, iter_ast.span)
        self.ensure_int(var_ty, iter_ast.span)
        var_id, var_name, body_block = self.check_for_body_with_pattern(pattern, var_ty, body)
        return TypedStmt.ForRange(var_id, var_name, var_ty, s_t, e_t, iter_ast.inclusive, body_block)

    # Tier 2: Direct CoW collections & first-class bounded Range[T]
    iter_t = self.check_expr(iter_ast, None)
    resolved = self.subst.resolve(iter_t.ty)
    elem_ty = match resolved:
        case Ty.Vec(inner) | Ty.Array(inner, _): inner
        case Ty.Concrete(HirType.Bytes): Ty.u8()
        case Ty.Range(HalfOpen | Inclusive, Some(elem)): elem
        case _: None
    if elem_ty is not None:
        var_id, var_name, body_block = self.check_for_body_with_pattern(pattern, elem_ty, body)
        return TypedStmt.ForCollection(var_id, var_name, elem_ty, iter_t, body_block)

    # Tier 3: Built-in iterators (`Str`, `*Iter`) and user UFCS `iter(self)` / `next(mut self)`
    if desugared := self.try_desugar_protocol_for_loop(pattern, iter_t, body, span):
        return desugared

    self.diags.error("E_NOT_ITERABLE", ..., iter_ast.span)
    return fallback_for_collection(pattern, body, span)
```

### Irrefutable Pattern Destructuring in `for` Headers

In `check_for_body_with_pattern` ([`builtins.rs#L135-L208`](../../../crates/bf-types/src/builtins.rs#L135-L208)):
- Simple `Binding` or `Wildcard` patterns bind directly to the loop variable `var_id`.
- Any structured pattern (e.g., `for (k, v) in ...`, `for { x, y } in ...`) allocates a synthetic local `__for_elem_<id>`, runs `check_pattern`, enforces `is_pattern_irrefutable` (emitting `E_REFUTABLE_LET_PATTERN` on refutable patterns), inserts all bound variables into the loop scope, and prepends `TypedStmt::LetPat { pattern, value: Local(__for_elem_<id>) }` at index `0` of `body_block.stmts`.
- All `for` loops push `LoopContext { break_ty: Some(Ty::unit()), saw_break: false }`, forbidding value-carrying `break expr`.

### Synthesizing Built-in Iterator `.next()`

`build_builtin_iter_next_expr` ([`builtins.rs#L245-L473`](../../../crates/bf-types/src/builtins.rs#L245-L473)) lowers `.next()` on `VecIter`, `ArrayIter`, `BytesIter`, `StrIter`, and `CharIndices` into an inline `TypedExprKind::Block` returning `[#Next(elem_ty) | #Done]`:

```python
# TypeChecker::build_builtin_iter_next_expr — builtins.rs#L245-L473
def build_builtin_iter_next_expr(it_id, it_name, it_ty, kind, elem_ty) -> TypedExpr:
    # Synthesized Blowfish AST/HIR equivalent:
    # {
    #     let __iter_idx = it.idx
    #     if __iter_idx < len(it.data) {
    #         let __iter_val = decode_or_index(it.data, __iter_idx)
    #         it.idx = __iter_idx + step(__iter_val)   # FieldAssign on it.idx
    #         #Next(item(__iter_idx, __iter_val))
    #     } else {
    #         #Done
    #     }
    # }
    # Where:
    #   Vec         -> len = VecLen,      elem = data[idx],         step = 1,                 item = val
    #   Array(dim)  -> len = ConstParam,  elem = data[idx],         step = 1,                 item = val
    #   Bytes       -> len = BytesLen,    elem = data[idx],         step = 1,                 item = val
    #   Str         -> len = StrByteLen,  elem = StrDecode(idx),    step = CharUtf8Len(val),  item = val
    #   CharIndices -> len = StrByteLen,  elem = StrDecode(idx),    step = CharUtf8Len(val),  item = (idx, val)
```

Notice that for `CharIndices`, `idx` is snapshotted into `__iter_idx` *before* `it.idx` is incremented, so the yielded tuple `(__iter_idx, __iter_val)` always reports the starting byte offset of the decoded Unicode scalar.

### Call Stack: Desugaring `for (i, ch) in s.char_indices() { ... }`

```text
TypeChecker::check_stmt (lib.rs)
 └─ TypeChecker::check_for_stmt (builtins.rs#L47)
     ├─ TypeChecker::check_expr (iter = s.char_indices())
     │   └─ TypeChecker::check_builtin_method (builtins.rs#L2303)
     │       └─ TypeChecker::buffer_iterator(s, CharIndices) (builtins.rs#L2913)
     │           └─ MakeRecord { data: s, idx: 0usize } : Nominal(CharIndices)
     └─ TypeChecker::try_desugar_protocol_for_loop (builtins.rs#L639)
         ├─ TypeChecker::resolve_protocol_iterator (builtins.rs#L478)
         │   └─ TypeChecker::builtin_iter_elem_ty -> (CharIndices, (usize, Char)) (builtins.rs#L211)
         ├─ TypeChecker::build_iter_step_call (builtins.rs#L595)
         │   └─ TypeChecker::build_builtin_iter_next_expr (builtins.rs#L245)
         ├─ TypeChecker::check_pattern (pat = (i, ch), elem_ty = (usize, Char)) (patterns.rs#L68)
         ├─ TypeChecker::is_pattern_irrefutable -> true (patterns.rs#L19)
         └─ Emits Block([Let mut __for_it, WhileLet(#Next((i, ch)), next_expr, body)])
```

---

## 2. Projected Place Assignment, Indexing & Field Access

### Nested Place Assignment (`check_index_assign`, [`builtins.rs#L732-L868`](../../../crates/bf-types/src/builtins.rs#L732-L868))

Handles both single-level indexing (`a[i] = v`) and arbitrarily nested projection chains (`r.f = v`, `a[i][j] = v`, `s.arr[i] = v`, `arr[i].f = v`):

1. Looks up `target.base` via `lookup_local_for_mutation`, rejecting immutable roots (`E_IMMUTABLE_ASSIGN`) or unknown identifiers (`E_UNKNOWN_IDENT`).
2. **Single-step `[idx] = val` fast path** ([`builtins.rs#L761-L810`](../../../crates/bf-types/src/builtins.rs#L761-L810)):
   - If `target_ty` is `Ty::Nominal` or `Ty::Var`, attempts interface dispatch to `index_set` (`self.interface_call(..., "index_set", ...)`) first so user-defined `IndexMut` containers work with `c[k] = v` syntax.
   - Otherwise calls `resolve_index_elem_ty`, checks & coerces `idx` and `val`, invalidates smart casts on `target_id`, and returns `TypedStmt::IndexAssign`.
3. **General projection chain** ([`builtins.rs#L812-L868`](../../../crates/bf-types/src/builtins.rs#L812-L868)):
   - Walks `target.projections` (`PlaceProj::Field`, `TupleIndex`, `Index`), updating `cur_ty` at every step and recording `TypedFieldStep` entries.
   - Smart-cast invalidation: if **any** step in the chain is `PlaceProj::Index`, invalidates the entire root `target_id` (since dynamic indices may alias); if purely field/tuple steps, invalidates only the specific place prefix (`smart_casts.invalidate_place`).
   - Emits `TypedStmt::FieldAssign`.

### Indexed Read (`check_index_expr`, [`builtins.rs#L891-L937`](../../../crates/bf-types/src/builtins.rs#L891-L937))

Resolution priority for `receiver[index]`:
1. **`Str[usize]`** -> `ReadMethodOp::StrIndex` returning `Char` (scalar index).
2. **User `Index` interface** -> `interface_call(receiver, &recv_t, "index", ...)`.
3. **Built-in indexable containers** (`resolve_index_elem_ty`, [`builtins.rs#L870-L888`](../../../crates/bf-types/src/builtins.rs#L870-L888)):
   - `Vec[T]` or `[T; N]` -> index `usize`, elem `T`
   - `Bytes` -> index `usize`, elem `u8`
   - `Map[K, V]` -> index `K`, elem `V`
   - Anything else -> `E_TYPE_MISMATCH`.

### Field Access & Qualified Values (`check_field_access`, [`builtins.rs#L942-L1001`](../../../crates/bf-types/src/builtins.rs#L942-L1001))

Before performing record field lookup, `check_field_access` resolves two value-producing dot-forms:
1. **Associated function value** (`Type.func` where receiver is `ast::ExprKind::TypeRef`) -> `build_fn_value_expr`.
2. **Module-qualified constant or function value** (`mod.CONST` / `mod.func` when `mod` is not shadowed by a lexical binding) -> `resolve_const_path`, else `lookup_module_fns` (taking `cands[0]`), else `E_UNKNOWN_STD_OP` if `mod` resolves to a `std::*` module.
3. **Record / `RcStats` field access** -> `resolve_field_ty` -> `TypedExprKind::FieldAccess` followed by `maybe_apply_smart_cast`.

---

## 3. String Interpolation, Ranges & Null-Coalescing

### String Interpolation (`check_interp_str`, [`builtins.rs#L1004-L1049`](../../../crates/bf-types/src/builtins.rs#L1004-L1049))

Lowers `"{a} + {b}"` left-to-right into a chain of `TypedExprKind::StrConcat`:
- Empty `parts` yields `StrLit("")`.
- For each interpolated `InterpPart::Expr(e)`:
  1. First attempts `self.interface_call(e, &te, "to_str", &[], &[], span)` so user-implemented `to_str` interfaces override the built-in structural formatter.
  2. If `te.ty` resolves to `Str`, uses `te` directly with zero conversion.
  3. Otherwise wraps in universal `TypedExprKind::ToStr(Box::new(te))`.

### Ranges (`check_range_expr`, [`builtins.rs#L1052-L1111`](../../../crates/bf-types/src/builtins.rs#L1052-L1111))

Typechecks all six range forms (`HalfOpen` `a..b`, `Inclusive` `a..=b`, `From` `a..`, `To` `..b`, `ToInclusive` `..=b`, `Full` `..`). Propagates expected element type down from `expected: Option<&Ty>`, joins start/end types for bounded ranges, enforces integer bounds via `ensure_int`, and produces `Ty::Range(kind, elem_ty)`.

### Null-Coalescing `??` (`check_coalesce_expr`, [`builtins.rs#L1114-L1165`](../../../crates/bf-types/src/builtins.rs#L1114-L1165))

- Checks `lhs` with expected `expected.map(Ty::nullable)`. Unwraps `Ty::Nullable(inner)` (or binds `Ty::Var` to `Ty::nullable(fresh)`; otherwise emits `E_TYPE_MISMATCH`).
- Checks `rhs` with `Some(&inner_ty)`.
- Output type joining rules:
  - If `rhs` is `Never` (e.g., `x ?? return ...`) -> `inner_ty`.
  - If `rhs` is `U?` -> `Ty::nullable(join(inner_ty, U))` (preserving right-associative chaining `a ?? b ?? c`).
  - Otherwise -> `join(inner_ty, rhs.ty)`.

---

## 4. `#Tag` Construction & `?` Error Propagation

### Variant Construction (`check_tag_ctor`, [`builtins.rs#L1168-L1287`](../../../crates/bf-types/src/builtins.rs#L1168-L1287))

- **Unused-tag tracking:** If the current function is private (`!is_pub && name != "main" && !name.starts_with("test_")`) and `tag != "Ok"`, pushes `(tag, span)` into `self.constructed_tags` so the checker can later warn on tags constructed but never matched.
- **Bidirectional payload checking:** Extracts expected payload types from `expected` when it is `Ty::Variant` or `Ty::CheckedOverflow` (`#Ok` / `#Overflow`), checks each argument against its expected payload type, and coerces.
- **Result variant row handling:**
  - `expected = CheckedOverflow(inner)` with matching `#Ok(1)` / `#Overflow(0)` -> stays `CheckedOverflow(inner)`.
  - `expected = Variant { open_var: Some(oid) }` -> calls `subst.add_open_variant_arm(oid, name, payload_tys)` (checking arity/type consistency) and returns the merged open variant.
  - `expected = Variant { open_var: None }` -> enforces tag presence, exact arity, and payload coercibility against the closed variant.
  - Otherwise -> allocates a fresh open variant `subst.fresh_open_variant({ name: payload_tys })`.

### Postfix `?` Propagation (`check_try_expr`, [`builtins.rs#L1290-L1451`](../../../crates/bf-types/src/builtins.rs#L1290-L1451))

`?` operates exclusively on `[#Ok(T) | ..]` variants and `CheckedOverflow(T)` — **not** on nullable `T?` (which uses `??`/`?.`).

```python
# TypeChecker::check_try_expr — builtins.rs#L1290-L1451
def check_try_expr(self, inner: Expr, span: Span) -> TypedExpr:
    scrut = self.check_expr(inner, None)
    match self.subst.resolve(scrut.ty):
        case Ty.CheckedOverflow(ok):
            ok_ty, err_arms = ok, {"Overflow": []}
        case Ty.Variant(arms=arms) if "Ok" in arms and len(arms["Ok"]) == 1:
            ok_ty = arms["Ok"][0]
            err_arms = {k: v for k, v in arms.items() if k != "Ok"}
        case _:
            self.diags.error("E_INVALID_TRY", ..., span)
            return error_placeholder()

    # Forward every error arm into enclosing function's `self.cur_ret_ty`
    match self.subst.resolve(self.cur_ret_ty):
        case Ty.Var(ret_id):
            self.subst.bindings[ret_id] = self.subst.fresh_open_variant(err_arms)
        case Ty.Variant(open_var=Some(oid)):
            for tag, payload in err_arms.items():
                self.subst.add_open_variant_arm(oid, tag, payload)  # E_TYPE_MISMATCH on conflict
        case Ty.Variant(arms=ret_arms, open_var=None):
            for tag, payload in err_arms.items():
                assert tag in ret_arms and len(payload) == len(ret_arms[tag])
                for p1, p2 in zip(payload, ret_arms[tag]):
                    self.coerce_or_error(p1, p2, span)
        case Ty.CheckedOverflow(_):
            assert all(tag == "Overflow" and payload == [] for tag, payload in err_arms.items())
        case _:
            self.diags.error("E_INVALID_TRY", ..., span)

    return TypedExpr(TypedExprKind.Try(scrut, ok_ty, self.cur_ret_ty), ty=ok_ty, span=span)
```

---

## 5. Associated Constructors & Weak Target Validation

### `check_weak_target` ([`builtins.rs#L28-L43`](../../../crates/bf-types/src/builtins.rs#L28-L43))

`Weak[T]` is only valid for heap-allocated RC-managed reference types that support Blowfish's sidecar weak-table indirection:
- **Allowed:** `Ty::Var(_)` (deferred), `RawVal[T]`, `Vec[T]`, `Map[K, V]`, `Handle(Thread)`, `Str`, `Bytes`, `Dyn(_)`.
- **Rejected (`E_WEAK_TARGET`):** Primitives, inline records/tuples/arrays, nullable `T?`, and non-`Thread` OS/concurrency handles.

### Associated Constructors (`check_assoc_call`, [`builtins.rs#L1455-L1757`](../../../crates/bf-types/src/builtins.rs#L1455-L1757))

1. **User-defined flat associated functions** (`fn Type.func(...)` / `Type[Args].func(...)`): checked first via `lookup_nominal_path` + `lookup_assoc_fn` -> `check_user_fn_call`.
2. **Built-in associated constructors** (all reject `mut` arguments via `reject_mut_args`):

| Call | Type Args | Arg Types | Return Type | HIR `CtorOp` |
|---|---|---|---|---|
| `Bytes.new()` | 0 | — | `Bytes` | `BytesNew` |
| `Bytes.with_capacity(n)` | 0 | `usize` | `Bytes` | `BytesWithCapacity` |
| `Bytes.from(src)` | 0 | `Str` \| `Vec[u8]` \| `[u8; N]` | `Bytes` | `BytesFromStr` / `BytesFromVecU8` / `BytesFromArrayU8` |
| `Str.from_utf8(b)` | 0 | `Bytes` | `[#Ok(Str) \| #InvalidUtf8(usize)]` | `StrFromUtf8` |
| `Int.parse(s)` | 0 | `Str` | `[#Ok(i64) \| #InvalidInt(Str)]` | `IntParse` |
| `Float.parse(s)` | 0 | `Str` | `[#Ok(f64) \| #InvalidFloat(Str)]` | `FloatParse` |
| `Vec.new[T]()` | 0 or 1 | — | `Vec[T]` | `VecNew` |
| `Vec.with_capacity[T](n)` | 0 or 1 | `usize` | `Vec[T]` | `VecWithCapacity` |
| `Map.new[K, V]()` | 0 or 2 | — | `Map[K, V]` | `MapNew` |
| `Weak.new[T](v)` | 0 or 1 | `T` (validated by `check_weak_target`) | `Weak[T]` | `WeakNew` |
| `RawVal.alloc[T](v)` | 0 or 1 | `T` | `RawVal[T]` | `RawValAlloc` |

---

## 6. Built-in Methods & Effect-Polymorphic Combinators

`check_builtin_method` ([`builtins.rs#L2303-L2873`](../../../crates/bf-types/src/builtins.rs#L2303-L2873)) dispatches universal operations, explicit conversions, collection methods, and higher-order combinators.

### Universal Operations & Bitwise Note

- **`.to_str() -> Str`** ([`builtins.rs#L2315-L2324`](../../../crates/bf-types/src/builtins.rs#L2315-L2324)): Available on every type; lowers to `TypedExprKind::ToStr`. (Note: in `check_method_call`, user `interface_call` runs *before* `check_builtin_method`, so an explicit interface impl of `to_str` takes precedence.)
- **`.hash() -> u64`** ([`builtins.rs#L2325-L2336`](../../../crates/bf-types/src/builtins.rs#L2325-L2336)): Available on every hashable value; explicitly rejects foreign opaque types (`E_OPAQUE_HASH` via `check_not_foreign_opaque_for_op`) and function types (`check_not_fn_type_for_op`).
- *(Note: Bitwise operators `&`, `|`, `^`, `<<`, `>>`, `~` are binary/unary expression operators checked in `crates/bf-types/src/lib.rs`, not built-in methods in `builtins.rs`.)*

### Effect-Polymorphic `.map` / `.filter` / `.fold`

Both collection combinators (`check_collection_hof`, [`builtins.rs#L1778-L1901`](../../../crates/bf-types/src/builtins.rs#L1778-L1901)) and iterator combinators (`check_iterator_hof`, [`builtins.rs#L1905-L2298`](../../../crates/bf-types/src/builtins.rs#L1905-L2298)) share the same effect-polymorphism contract via `enforce_callback_effects` ([`builtins.rs#L1760-L1776`](../../../crates/bf-types/src/builtins.rs#L1760-L1776)):

```python
# TypeChecker::enforce_callback_effects — builtins.rs#L1760-L1776
def enforce_callback_effects(self, fn_expr: TypedExpr, method_name: str, span: Span):
    concrete, has_open = EffectSet(), False
    self.collect_fn_arg_effects(fn_expr.ty, concrete, has_open)
    if not self.cur_is_effectful() and (len(concrete) > 0 or has_open):
        self.diags.error("E_EFFECT_IN_PURE_FN",
            f"calling `.{method_name}` with an effectful callback requires an `effect fn` caller", span)
    for tag in concrete:
        self.record_direct_effect(tag)  # Propagate concrete callback effects into caller's effect set
```

**Lowering & Return-Type Differences:**

| Receiver | Lowering Mechanism | `.map(f)` Return | `.filter(p)` Return | `.fold(init, f)` Return |
|---|---|---|---|---|
| `[T; N]` | `TypedExprKind::CollectionMap`/`Filter`/`Fold` | **`[U; N]`** (preserves const `dim`) | `Vec[T]` | `Acc` |
| `Vec[T]` | `TypedExprKind::CollectionMap`/`Filter`/`Fold` | `Vec[U]` | `Vec[T]` | `Acc` |
| `Bytes` | `TypedExprKind::CollectionMap`/`Filter`/`Fold` (`elem = u8`) | `Vec[U]` | `Vec[u8]` | `Acc` |
| Bounded `Range[T]` | `TypedExprKind::CollectionMap`/`Filter`/`Fold` | `Vec[U]` | `Vec[T]` | `Acc` |
| Built-in `*Iter` / user `Iterator` | Desugared `TypedBlock` with `let mut __hof_it`, `let __hof_fn`, `WhileLet(#Next(__hof_el))` + `CallIndirect` | `Vec[U]` | `Vec[T]` | `Acc` |

> [!WARNING]
> **User UFCS fallback guard ([`builtins.rs#L2861-L2871`](../../../crates/bf-types/src/builtins.rs#L2861-L2871)):** For arbitrary user `Iterable`/`Iterator` types, `check_builtin_method` only falls back to `check_iterator_hof` if `self.lookup_fn_candidates(m).is_empty()`. If *any* free function named `map`, `filter`, or `fold` is in scope, `check_builtin_method` returns `None` so UFCS overload resolution in `check_method_call` handles it instead.

### Built-in Type Method Matrix

- **Index protocol methods on `Vec`, `[T; N]`, `Map`, `Bytes`** ([`builtins.rs#L2340-L2409`](../../../crates/bf-types/src/builtins.rs#L2340-L2409)):
  - `.index(i)` -> delegates to `check_index_expr`.
  - `.index_set(i, v)` -> requires direct `Local` `mut` receiver (rejects nested receiver with `E_MUT_REQUIRED`, directing user to `a.b[i] = v`), emits `Block([IndexAssign])`.
  - `.index_modify(i, f)` -> checks `f` against `Ty::Fn { inout: true, params: [elem], ret: fresh, effect: open }`, then synthesizes `check_indirect_call(cb, [CallArg { expr: receiver[i], is_mut: true }])`.
- **Nominal unwrap `.inner()`** ([`builtins.rs#L2412-L2457`](../../../crates/bf-types/src/builtins.rs#L2412-L2457)): Unwraps non-opaque `NominalBodyKind::Newtype` or `Adt` via `TypedExprKind::UnwrapNominal`; rejects opaque types (`check_nominal_internals_accessible`) and nominal records (`E_UNKNOWN_METHOD`).
- **Explicit conversions:**
  - `Bytes.try_to_array[N]()` ([`builtins.rs#L2459-L2481`](../../../crates/bf-types/src/builtins.rs#L2459-L2481)) -> `[#Ok([u8; N]) | #LengthMismatch]` (`ReadMethodOp::BytesTryToArray`).
  - `Str.to[Bytes]()` / `[u8; N].to[Bytes]()` ([`builtins.rs#L2485-L2508`](../../../crates/bf-types/src/builtins.rs#L2485-L2508)) -> reuses `CtorOp::BytesFromStr` / `BytesFromArrayU8`.
  - `Str.parse[Int|Float]()` ([`builtins.rs#L2579-L2619`](../../../crates/bf-types/src/builtins.rs#L2579-L2619)) -> reuses `CtorOp::IntParse` / `FloatParse` with identical `#InvalidInt(Str)` / `#InvalidFloat(Str)` variants.
- **`Char`**: `.is_whitespace() -> Bool`.
- **`Str`** ([`builtins.rs#L2558-L2675`](../../../crates/bf-types/src/builtins.rs#L2558-L2675)): `.iter()`/`.chars()` -> `StrIter`, `.char_indices()` -> `CharIndices`, `.bytes()` -> `BytesIter` (via `BytesFromStr`), `.slice(range) -> [#Ok(Str) | #OutOfBounds]`, `.len()`/`.char_count() -> usize`, `.byte_len() -> usize`, `.is_empty() -> Bool`, `.is_char_boundary(usize) -> Bool`, `.get(usize) -> Char?`, `.to_lowercase() -> Str`, `.to_uppercase() -> Str`.
- **`Bytes`** ([`builtins.rs#L2676-L2700`](../../../crates/bf-types/src/builtins.rs#L2676-L2700), [`L2984-L3140`](../../../crates/bf-types/src/builtins.rs#L2984-L3140)): `.iter()`, `.slice(range)`, `.map`/`.filter`/`.fold`; reads: `.len()`, `.is_empty()`, `.compact()`, `.get(usize) -> u8?`, `.read_{u16,u32,u64,f32,f64}_{be,le}(usize) -> [#Ok(T) | #OutOfBounds]`; `mut` writes: `.push(u8)`, `.append(Bytes)`, `.clear()`, `.truncate(usize)`, `.write_{u16,u32,u64}_{be,le}(T)`.
- **`Vec[T]`** ([`builtins.rs#L2701-L2734`](../../../crates/bf-types/src/builtins.rs#L2701-L2734), [`L3142-L3227`](../../../crates/bf-types/src/builtins.rs#L3142-L3227)): `.iter()`, `.map`/`.filter`/`.fold`; reads: `.len()`, `.cap()`, `.is_empty()`, `.get(usize) -> T?`, `.try_get(usize) -> [#Ok(T) | #OutOfBounds]`; `mut` ops: `.push(T)`, `.pop() -> [#Ok(T) | #Empty]`, `.swap_remove(usize) -> [#Ok(T) | #OutOfBounds]`, `.clear()`, `.shrink_to_fit()`.
- **`Map[K, V]`** ([`builtins.rs#L3229-L3313`](../../../crates/bf-types/src/builtins.rs#L3229-L3313)): reads: `.len()`, `.is_empty()`, `.contains_key(K) -> Bool`, `.get(K) -> V?`, `.try_get(K) -> [#Ok(V) | #Missing]`; `mut` ops: `.insert(K, V)`, `.remove(K) -> [#Ok(V) | #Missing]`, `.clear()`.
- **`Weak[T]`** ([`builtins.rs#L2738-L2762`](../../../crates/bf-types/src/builtins.rs#L2738-L2762)): `.upgrade() -> T?`, `.is_alive() -> Bool`.
- **`RawVal[T]`** ([`builtins.rs#L3315-L3388`](../../../crates/bf-types/src/builtins.rs#L3315-L3388)): `.read() -> T`, `.into_inner() -> T`, `.clone() -> RawVal[T]`, `mut` `.write(T) -> Unit`.
- **`[T; N]`** ([`builtins.rs#L2766-L2857`](../../../crates/bf-types/src/builtins.rs#L2766-L2857)): `.len()` (folded to `TypedExprKind::ConstParam(dim)`!), `.is_empty()`, `.get(usize) -> T?`, `.try_get(usize) -> [#Ok(T) | #OutOfBounds]`, `.iter()` -> `ArrayIter[T, N]`, `.map`/`.filter`/`.fold`.

### Mutable Receiver Root Extraction (`require_mut_receiver`, [`builtins.rs#L2875-L2911`](../../../crates/bf-types/src/builtins.rs#L2875-L2911))

Strips `FieldAccess`, `Index`, and `TupleIndex` AST wrappers to locate the root `Ident`, looks it up via `lookup_local_for_mutation`, requires `b.is_mut` (`E_IMMUTABLE_MUT_METHOD`), and invalidates smart casts on `b.id`. Non-local temporary expressions emit `E_IMMUTABLE_MUT_METHOD` and return sentinel `(LocalId(u32::MAX), "<temp>")`.

---

## 7. `std::testing` Intrinsics & `expect_exit` Thunk Lifting

`check_testing_call` ([`builtins.rs#L3391-L3620`](../../../crates/bf-types/src/builtins.rs#L3391-L3620)) typechecks calls qualified with an imported `std::testing` module alias:

| Intrinsic | Arguments | Return Type | Key Checks & Lowering |
|---|---|---|---|
| `testing.assert(cond[, msg])` | `Bool`, optional `Str` | `TestingResult` | Emits `TestingAssert` |
| `testing.assert_eq(a, b)` / `assert_ne(a, b)` | Any joined `T` | `TestingResult` | Joins `a` & `b`; rejects foreign opaque (`E_OPAQUE_EQUALITY`) and function types; emits `TestingAssertEq { negate }` |
| `testing.fail(msg)` | `Str` | `TestingResult` | Emits `TestingFail` |
| `testing.rc_stats(fn() { ... })` | Syntactic 0-arg closure literal | `RcStats` | Requires literal `ExprKind::Closure` with 0 params; if `effect fn()`, requires enclosing `effect fn` (`E_EFFECT_IN_PURE_FN`); inlines checked `TypedBlock` into `TestingRcStats` |
| `testing.assert_no_leaks(fn() { ... })` | Syntactic 0-arg closure literal | `TestingResult` | Same closure/effect rules; inlines checked `TypedBlock` into `TestingAssertNoLeaks` |
| `testing.expect_exit(code, effect fn() { ... })` | `i32`, syntactic 0-arg closure literal | `TestingResult` | **Lifts thunk into isolated subprocess entry point** (`expect_exit_thunks`) |

### Algorithm: `expect_exit` Subprocess Thunk Lifting

```python
# TypeChecker::check_testing_call ("expect_exit") — builtins.rs#L3544-L3607
def check_expect_exit(self, code_ast: Expr, closure_ast: Expr, span: Span) -> TypedExpr:
    code = self.check_expr(code_ast, expected=Ty.i32())
    self.coerce_or_error(code.ty, Ty.i32(), code_ast.span)
    assert isinstance(closure_ast.kind, ExprKind.Closure) and len(closure_ast.params) == 0

    # Save and isolate all function-local checker state so the thunk CANNOT capture outer locals
    saved = (self.scopes, self.loops, self.next_local_id, self.cur_ret_ty, self.cur_fn_is_effectful)
    self.scopes, self.loops = [], []
    self.next_local_id = 0
    self.cur_ret_ty = self.subst.fresh_var()
    self.cur_fn_is_effectful = True  # Subprocess thunk is always permitted to perform effects

    self.push_scope()
    tbody = self.check_block(closure_ast.body, None)
    self.pop_scope()

    # Restore outer function state
    self.scopes, self.loops, self.next_local_id, self.cur_ret_ty, self.cur_fn_is_effectful = saved

    thunk_id = len(self.expect_exit_thunks)
    self.expect_exit_thunks.append((tbody, closure_ast.span))
    return TypedExpr(TypedExprKind.TestingExpectExit(code, thunk_id), ty=Ty.testing_result(), span=span)
```

Because `self.scopes` is emptied during thunk checking, any attempt to reference an outer local variable inside `expect_exit` fails cleanly with `E_UNKNOWN_IDENT`. Downstream, `mono.rs` monomorphizes every thunk in `expect_exit_thunks` into `HirProgram::expect_exit_thunks`, `aliasing.rs` checks them alongside normal functions, and the runtime dispatches them by `thunk_id` in a child process to assert the exact exit code.
