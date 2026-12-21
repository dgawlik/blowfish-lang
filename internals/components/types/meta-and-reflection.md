# Metadata & Monomorphized Reflection (`bf-types::meta` & `mono::reflect`)

## Executive Brief

Blowfish provides two tightly integrated compile-time metaprogramming layers under `std::meta`:

1. **Lazy `.rodata` Metadata Descriptors (`crates/bf-types/src/meta.rs`):** Compiler-owned `Meta` records (`name`, `type_name`, `module`, `doc`, `kind`) materialized into `.rodata` constants (`$meta{id}`) only when queried by `meta.info` / `name` / `type_name` / `doc` / `module_info` / `field_info` or requested by `dyn` vtables.
2. **Monomorphized Structural Reflection (`crates/bf-types/src/meta.rs` + `crates/bf-types/src/mono/reflect.rs`):** Zero-overhead compile-time structural inspection, dispatch, transformation, and construction (`kind`, `arity`, `field_names`, `field_count`, `tag_names`, `field`, `dispatch`, `map_fields`, `fold_fields`, `build_fields`, `map_tuple`, `build_tuple`, `visit_variant`, `build_variant`, `visit_inner`, `build_inner`, plus `try_*` fallible variants). All reflection nodes are completely erased during monomorphization into ordinary typed HIR (`HirExpr`), so borrow inference, Perceus RC, FBIP, and Cranelift never see reflection primitives.

- **Critical Invariants:**
  1. **Visitor callbacks are compile-time symbols, not closures:** Each field or variant arm in `map_fields` / `build_fields` / `visit_variant` independently specializes the named local visitor function for that field's concrete type.
  2. **Opaque type boundary:** `meta.field_info` exposes fields of an `opaque` nominal type **only** inside its defining module; outside, it evaluates to `null`. Structural reflection (`dispatch`, `field`, `map_fields`, `fold_fields`, `visit_variant`, `visit_inner`, `build_*`) classifies opaque nominals as `"opaque"` and refuses structural decomposition.
  3. **Exact post-substitution ABI validation:** Because row unification can accept wider records, `visitor_call` and `interface_call` re-verify exact finalized concrete `HirType` equality on every parameter and return type.
  4. **Single evaluation & RC safety:** Every value-taking reflection op binds its input operand once to a synthetic `let reflected_{id} = input;` local before invoking visitors so even zero-field products evaluate side effects once and `?` early returns have standard Perceus RC drop edges.

---

## 1. `.rodata` `Meta` Descriptors (`meta.rs`)

### Descriptor Layout & Interning

`Descriptor`, `meta_ty`, `TypeChecker::descriptor_expr` — [meta.rs](../../../crates/bf-types/src/meta.rs#L23-L130)

```python
class MetaKind(Enum):
    Type = "Type"
    Fn = "Fn"
    Alias = "Alias"
    OpaqueType = "OpaqueType"
    Field = "Field"
    Interface = "Interface"
    Module = "Module"

@dataclass(frozen=True)
class Descriptor:
    name: str
    module: str
    type_name: str
    kind: MetaKind
    doc: str | None  # Joined with "\n" if doc comments exist, else None

# Lowered HIR type (`meta_ty`):
# { doc: Str?, kind: [#Alias | #Field | #Fn | #Interface | #Module | #OpaqueType | #Type],
#   module: Str, name: Str, type_name: Str }
```

`descriptor_expr` deduplicates descriptors in `self.metadata: HashMap<Descriptor, usize>`, appending new entries to `self.rodata_consts` as `("$meta{id}", meta_ty(), desc.value())` and emitting `TypedExprKind::ConstRef { const_id }`.

### Static vs. Deferred Metadata Queries

`TypeChecker::meta_call` — [meta.rs](../../../crates/bf-types/src/meta.rs#L392-L508)

| Query Form | Resolution Time | Kind / Behavior |
|---|---|---|
| `meta.module_info()` | Typecheck | Immediate `ConstRef` (`Module`, `module_docs`) |
| `meta.{info,name,type_name,doc}[Interface]` | Typecheck | Immediate `ConstRef` (`Interface`, interface docs) |
| `meta.{info,name,type_name,doc}[Alias]` | Typecheck | Immediate `ConstRef` (`Alias`, alias docs) |
| `meta.{info,name,type_name,doc}[T]` (other types) | Post-mono | Emits `TypedExprKind::Meta { target: T, value: None }`; materialized via `describe()` |
| `meta.{info,name,type_name,doc}(fn_ident)` | Typecheck | Immediate `ConstRef` (`Fn`, rejects overloaded fns with `E_AMBIGUOUS_CALL`) |
| `meta.{info,name,type_name,doc}(Iface.method)` | Typecheck | Immediate `ConstRef` (`Fn`, interface method docs) |
| `meta.{info,name,type_name,doc}(value_expr)` | Post-mono | Emits `TypedExprKind::Meta { target: value.ty, value: Some(value) }` (handles `dyn` & generics) |

Non-`info` queries (`name`, `type_name`, `doc`) wrap the `info` expression in a `TypedExprKind::FieldAccess`.

### `meta.field_info[T](key)` & Opaque Guard

`TypeChecker::field_info` — [meta.rs](../../../crates/bf-types/src/meta.rs#L509-L608)

```python
def field_info(ty: Ty, key_expr: ast.Expr, span: Span) -> TypedExpr:
    key_val = coerce(check_expr(key_expr, Str), Str)
    fields: list[Descriptor] = []
    if isinstance(ty, Ty.Nominal):
        defn = nominal_defs[ty.def_id]
        # OPAQUE GUARD: opaque nominals expose fields ONLY inside their defining module
        if not defn.is_opaque or defn.module_id == cur_module_id:
            fields = extract_ast_record_field_descriptors(defn)
    elif isinstance(ty, Ty.Record):
        fields = [Descriptor(name, cur_module_name, format_ty(f.ty), "Field", []) for name, f in ty.fields]

    # Build chained if-else ladder over `let $field = key_val;` returning `Meta?`
    tail = NullLit(Nullable(meta_ty()))
    for desc in fields:
        # Constant-folding optimization: if key is a string literal, skip non-matching fields
        # so unused field descriptors are never interned into .rodata
        if isinstance(key_expr.kind, StrLit) and key_expr.kind.value != desc.name:
            continue
        tail = If(cond=($field == desc.name), then=descriptor_expr(desc), else_=tail)
    return Block([Let("$field", key_val)], tail=tail)
```

---

## 2. Structural Reflection Frontend (`meta.rs`)

`reflection_arity`, `TypeChecker::meta_call` — [meta.rs](../../../crates/bf-types/src/meta.rs#L7-L21), [meta.rs](../../../crates/bf-types/src/meta.rs#L172-L391)

### Operand Arity & Result Types

Each structural operation splits its arguments into `(value_operands, compile_time_name_operands)`:

| Operation | `try_`? | Type Args | Value Operands | Compile-Time Operands | Inferred Result Type |
|---|---|---|---|---|---|
| `kind` | No | `[T]` | 0 | 0 | `Str` |
| `arity`, `field_count` | No | `[T]` | 0 | 0 | `usize` |
| `field_names`, `tag_names` | No | `[T]` | 0 | 0 | `Vec[Str]` |
| `field` | No | `[FieldTy]` | 1 (`record`) | 1 (`StrLit` field name) | `FieldTy` |
| `dispatch` | No | `[T]` or `[T, R]` | 1 (`input`) | 1 (literal dispatch table `{ case: fn_or_iface, ... }`) | `R` (or `cur_ret_ty`) |
| `map_fields`, `map_tuple` | Yes | `[ElemOut]` | 1 (`input`) | 1 (`visitor` ident) | `Vec[ElemOut]` |
| `fold_fields` | Yes | `[Acc]` | 2 (`input`, `seed: Acc`) | 1 (`visitor` ident) | `Acc` |
| `build_fields`, `build_tuple` | Yes | `[Target]` | 1 (`input`) | 1 (`visitor` ident) | `Target` |
| `visit_variant` | No | `[Out]` | 1 (`input`) | 1 (`visitor` ident) | `Out` |
| `build_variant` | Yes | `[Target]` | 2 (`input`, `tag: Str`) | 2 (`visitor` ident, `unknown` ident) | `Target` |
| `visit_inner` | No | `[Out]` | 1 (`input`) | 1 (`visitor` ident) | `Out` |
| `build_inner` | Yes | `[Target]` | 1 (`input`) | 1 (`visitor` ident) | `Target` |

### Frontend Validation Rules

1. **Closure restriction:** `try_*` operations and 1-type-arg `dispatch[T]` (which borrows `self.cur_ret_ty`) are forbidden inside closures (`!closure_frames.is_empty()` -> `E_META`). Closures must use explicit `dispatch[T, R]` and delegate fallible visitors to named functions.
2. **Fallible enclosing return contract:** Every `try_*` call requires the enclosing function's resolved return type to be a closed `Ty::Variant` with at least 2 arms and a 1-payload `#Ok(value)` arm (`E_META`).
3. **`dispatch` table validation:**
   - Must be a record literal with `base: None`.
   - Every value must be a bare `Ident` or 1-segment `TypeRef` without type args.
   - Keys must belong to the fixed set: `via`, `lift`, `otherwise`, `record`, `variant`, `newtype`, `vec`, `array`, `empty_array`, `nullable`, `tuple`, `bool`, `char`, `str`, `bytes`, `unit`, `f32`, `f64`, `i8..i128`, `isize`, `u8..u128`, `usize`, `map`, `weak`, `opaque`, `other`.
   - `via` and `lift` are mutually exclusive (`E_META`).
4. **Module tracking & immutability:** Any reflection call with static name operands (except `field`) records `self.reflection_modules.insert(cur_module_id)`. All `mut` arguments are rejected.

---

## 3. Monomorphized Lowering (`mono/reflect.rs`)

```mermaid
flowchart TD
    R["TypedExprKind::Reflect { op, target, input }"] --> Q{"Pure metadata query?\n(Kind / Arity / FieldCount / FieldNames / TagNames)"}
    Q -- "Yes" --> C["Constant StrLit / UintLit / reflect_vec()"]
    Q -- "No" --> B["Bind operand once: let reflected_id = input"]
    B --> D{"Reflection op"}
    D -- "Dispatch" --> DP["1. Local via/lift nominal interface?\n2. shape_name(target) + empty_array\n3. otherwise fallback"]
    D -- "Field" --> FL["FieldAccess(reflected_id, idx)"]
    D -- "Map / Build\n(fields or tuple)" --> PR["Unroll over layout fields/elements\napply_visitor() -> reflect_vec / MakeRecord / MakeTuple"]
    D -- "Fold" --> FO["Flat let-chain: let acc_k = apply_visitor(acc_{k-1}, name, idx, val)"]
    D -- "VisitVariant /\nBuildVariant" --> VA["HirExprKind::Match over tags or tag StrLit\n+ WrapNominal/NominalWrap for nominal ADTs"]
    D -- "VisitInner /\nBuildInner" --> IN["UnwrapNominal / WrapNominal on transparent Newtype"]
    DP & PR & FO & VA & IN --> V["visitor_call() / interface_call()\nExact concrete HIR ABI check + enqueue_specialization(depth + 1)"]
```

### Strict Visitor Resolution (`visitor_call` & `apply_visitor`)

`Monomorphizer::visitor_call`, `Monomorphizer::apply_visitor` — [reflect.rs](../../../crates/bf-types/src/mono/reflect.rs#L115-L179), [reflect.rs](../../../crates/bf-types/src/mono/reflect.rs#L515-L531)

```python
def visitor_call(name: str, generic: HirType, args: list[HirExpr], ret: HirType,
                 array_len: int | None, site: Site) -> HirExpr:
    # Must resolve unambiguously in the module where the reflection call was written
    fn_id = tc.fn_by_mod_name.get((tc.cur_module_id, name))  # requires len == 1, else E_META
    sig = tc.fn_sigs[fn_id]

    sub = MonoSubst()
    if len(sig.scheme.type_vars) == 1:
        sub.type_vars[sig.scheme.type_vars[0]] = generic
    if len(sig.scheme.const_vars) == 1 and array_len is not None:
        sub.const_vars[sig.scheme.const_vars[0]] = array_len

    # Enforce strict ABI contract:
    # - Pure, non-closure, non-associated method
    # - Zero record/variant row vars; const var iff array_len is Some
    # - Exact arity, zero `mut` params
    # - Finalized param types and return type match concrete HIR types EXACTLY
    validate_visitor_signature(sig, sub, args, ret, array_len)  # else E_META

    callee = enqueue_specialization(fn_id, sub, site.depth + 1)
    reflection_origins.setdefault(callee, site.span)
    edges.append((active_fn, callee))
    return HirExpr.Call(callee=callee, args=args, ty=ret)

def apply_visitor(site: Site, name: str, generic: HirType, args: list[HirExpr],
                  output: HirType, fallible: bool) -> HirExpr:
    expected_ret = site.result(output) if fallible else output
    # site.result(output) clones caller's closed variant ret and replaces #Ok payload with [output]
    call = visitor_call(name, generic, args, expected_ret, array_len=None, site=site)
    if fallible:
        return HirExpr.Try(scrutinee=call, ok_ty=output, target_ret_ty=site.ret)
    return call
```

### `dispatch` Resolution Order (`via` / `lift` / shape / `otherwise`)

`Monomorphizer::dispatch`, `Monomorphizer::interface_call`, `Monomorphizer::shape_name` — [reflect.rs](../../../crates/bf-types/src/mono/reflect.rs#L181-L265), [reflect.rs](../../../crates/bf-types/src/mono/reflect.rs#L452-L513)

1. **`via` / `lift` interface override:**
   - The named interface **must** be defined in the current module (`owner == Some(tc.cur_module_id)`), else `E_META`.
   - Applies only when `shape` is `HirType::Nominal(_)`.
   - `interface_call` looks up the most specific impl via `select_impl`, verifies it has **exactly one** pure, non-`mut`, 1-argument method, unifies `input.ty` and `target` (`site.ret` for `via`, or `#Ok`'s payload type for `lift`), re-checks exact finalized HIR equality on param & return types, and emits a direct call (wrapped in `MakeVariant("Ok", [call])` for `lift`).
2. **Shape classification (`shape_name`):**
   - Opaque nominals -> `"opaque"`. Transparent nominals -> `"record"`, `"variant"`, or `"newtype"`.
   - Structural types -> `"record"`, `"variant"`, `"tuple"`, `"array"` (or `"empty_array"` if `T::Array(_, 0)` and `"empty_array"` is present in `cases`), `"vec"`, `"map"`, `"weak"`, `"nullable"`, `"bytes"`, `"str"`, `"unit"`, `"bool"`, `"char"`, integer/float kind spelling (`"i64"`, `"u8"`, ...), or `"other"`.
   - **Generic unpacking for container cases:** When dispatching to `"vec"`, `"nullable"`, or `"weak"`, the visitor's single type parameter `generic` receives the **inner element type `T`**; for `"array"`, it receives `(T, array_len = Some(N))`; for all other cases (and `"empty_array"` / `"otherwise"`), it receives the full `shape`.
3. **`otherwise` fallback:** Used if no shape case matches; passes full `shape` with `array_len = None`. Missing match emits `E_META`.

### Per-Operation Expansion Contracts

| Operation | Exact Visitor Signature (`T` = field/elem/payload/inner type) | Generated HIR Shape |
|---|---|---|
| `field_names` / `tag_names` | — | `reflect_vec`: `VecWithCapacity(N)` + `N` `VecPush(StrLit)` |
| `field` | — | Single `FieldAccess(reflected_id, idx)` (verifies field exists & exact type match) |
| `map_fields` / `try_map_fields` | `fn[T](name: Str, idx: usize, val: T) -> Out` (or `Res[Out]`) | `reflect_vec` of `N` `apply_visitor` calls |
| `map_tuple` / `try_map_tuple` | `fn[T](idx: usize, val: T) -> Out` (or `Res[Out]`) | `reflect_vec` of `N` `apply_visitor` calls |
| `fold_fields` / `try_fold_fields` | `fn[T](acc: Acc, name: Str, idx: usize, val: T) -> Acc` (or `Res[Acc]`) | Flat let-chain `let acc_k = ...` (avoids temp Vec & deep AST nesting) |
| `build_fields` / `try_build_fields` | `fn[T](input: In, name: Str, idx: usize, is_nullable: Bool) -> T` (or `Res[T]`) | `MakeRecord { fields }` |
| `build_tuple` / `try_build_tuple` | `fn[T](input: In, idx: usize) -> T` (or `Res[T]`) | `MakeTuple(items)` (special case: `Array[T, 0]` emits `MakeArray([])`) |
| `visit_variant` | `fn[P](tag: Str, payload: P) -> Out` (`P` is `Unit`, `T`, or `(T0, T1, ...)`) | `Match` over concrete variant/transparent ADT (`NominalWrap` pattern for nominal ADTs) |
| `build_variant` / `try_build_variant` | `visitor: fn[P](input: In) -> P`; `unknown: fn[Out](input: In) -> Out` | `Match` over `tag: Str` (`StrLit` arms + `_ => unknown`); unpacks multi-value tuple payloads via `TupleIndex`, emits `MakeVariant` (+ `WrapNominal` for nominal ADTs) |
| `visit_inner` | `fn[Inner](inner: Inner) -> Out` | `UnwrapNominal(reflected_id)` -> `apply_visitor` (rejects opaque newtypes) |
| `build_inner` / `try_build_inner` | `fn[Inner](input: In) -> Inner` (or `Res[Inner]`) | `apply_visitor` -> `WrapNominal` (rejects opaque newtypes) |

---

## Key Call-Stack Traces

```text
# Frontend metadata & reflection checking
bf_types::TypeChecker::check_expr
 └─ meta::meta_call(op, targs, args, span)                     [meta.rs:155]
     ├─ (structural op) -> validate arity/closure/try_ret/cases[meta.rs:172]
     │   └─ emit TypedExprKind::Reflect { op, target, input }  [meta.rs:384]
     ├─ (module_info) -> descriptor_expr(Module)               [meta.rs:392]
     ├─ (field_info) -> meta::field_info(ty, key, span)        [meta.rs:509]
     │   └─ opaque check (!is_opaque || same module) + if-chain[meta.rs:519]
     └─ (info/name/type_name/doc) -> ConstRef or TypedExprKind::Meta [meta.rs:413]

# Post-monomorphization reflection expansion
bf_types::mono::Monomorphizer::specialize_expr
 └─ reflect::expand_reflection(op, target, input, output, ...) [mono/reflect.rs:607]
     ├─ (Kind/Arity/FieldCount/FieldNames/TagNames) -> literal/reflect_vec [mono/reflect.rs:617]
     ├─ bind `let reflected_id = input;` once                  [mono/reflect.rs:665]
     ├─ (Dispatch) -> reflect::dispatch                        [mono/reflect.rs:482]
     │   ├─ (via/lift) -> reflect::interface_call              [mono/reflect.rs:181]
     │   └─ reflect::visitor_call -> enqueue_specialization    [mono/reflect.rs:115]
     ├─ (Map/Build) -> reflect::reflect_product                [mono/reflect.rs:533]
     ├─ (Fold) -> flat acc let-chain + apply_visitor           [mono/reflect.rs:682]
     ├─ (VisitVariant/BuildVariant) -> reflect::reflect_variant[mono/reflect.rs:269]
     └─ (VisitInner/BuildInner) -> UnwrapNominal/WrapNominal   [mono/reflect.rs:766]
```
