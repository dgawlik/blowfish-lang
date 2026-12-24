# Documentation Metadata and Structural Reflection

`std::meta` exposes two zero-overhead compile-time facilities: persistent `.rodata` documentation descriptors and monomorphized structural reflection over concrete types.

## Persistent Documentation Metadata (`///` and `//!`)

Module docs (`//!`) and item/field/method docs (`///`) are stored lazily in immortal `.rodata` (`header == 0`) as `Meta` records:

```blowfish metadata_query.bf
//! Weather observations.
use std::{io, meta}

/// A reading from one station.
type Reading = {
    /// Temperature in tenths of a degree.
    value: Int,
}

/// A named alias for a reading.
alias Sample = Reading

/// Return the supplied reading unchanged.
fn keep(r: Reading) -> Reading { r }

effect fn main() {
    io.println(meta.module_info().doc ?? "no module docs")
    io.println(meta.doc(keep) ?? "no function docs")
    io.println(meta.info[Sample]().doc ?? "no alias docs")
    io.println(meta.field_info[Reading]("value")?.doc ?? "no field docs")
}
```

```text output
Weather observations.
Return the supplied reading unchanged.
A named alias for a reading.
Temperature in tenths of a degree.
```

- `meta.info[T]()`, `meta.name[T]()`, `meta.type_name[T]()`, and `meta.doc[T]()` inspect types, aliases (preserving `#Alias` before transparent expansion), and interfaces; value forms (`meta.info(x)`) resolve the concrete runtime type through `dyn Interface`.
- `meta.field_info[OpaqueType](...)` returns `null` outside the opaque type's defining module.
- Running with `--strip-docs` strips only `doc: Str?` strings (returning `null`) while keeping `name`, `type_name`, and all structural reflection intact.

## Compile-Time Structural Reflection

Structural reflection expands during Stage 3 monomorphization into ordinary typed HIR — zero runtime RTTI, full Perceus RC safety, and completely unaffected by `--strip-docs`.

| Primitive | Signature / Purpose |
| --- | --- |
| `meta.kind[T]()` | Returns `"record"`, `"variant"`, `"newtype"`, `"opaque"`, `"tuple"`, `"array"`, `"dyn_array"`, `"weak"`, `"nullable"`, `"str"`, `"unit"`, `"bool"`, `"char"`, width name (`"i64"`, `"f64"`…), or `"other"` |
| `meta.arity[T]()` | Field count (record), element count (tuple / `[T; N]`), or tag count (variant) |
| `meta.field_count[T]()` / `meta.field_names[T]()` | Field count and canonical field name array (`Array[Str]`) of a transparent record |
| `meta.tag_names[T]()` | Canonical tag names (without `#`) of a transparent variant (`Array[Str]`) |
| `meta.field[F](rec, "name")` | Statically reads literal field `"name"` of type `F` |
| `meta.dispatch[T](input, { ... })` | Dispatches by concrete type shape (`record`, `variant`, `newtype`, `opaque`, `tuple`, `array`, `empty_array`, `dyn_array`, `nullable`, primitives, `other`, `otherwise`) with optional local interface override `via` (direct return) or `lift` (wrap `#Ok`) |
| `meta.map_fields` / `meta.fold_fields` / `meta.build_fields` | Traverse or construct record fields (`try_*` variants propagate `#Ok`/`#Err`) |
| `meta.map_tuple` / `meta.build_tuple` | Traverse or construct tuples (and `[T; 0]`) (`try_*` variants available) |
| `meta.visit_variant` / `meta.build_variant` | Dispatch or construct externally tagged variants (`try_build_variant` available) |
| `meta.visit_inner` / `meta.build_inner` | Unwrap or wrap non-opaque nominal newtypes (`try_build_inner` available) |

Visitors must be pure, non-closure, non-associated functions declared in the same module.

```blowfish reflect_inspect.bf
use std::{io, meta, str}

type Reading = { city: Str, degrees: Int }
type Alert = [#Calm | #Frost(Int)]

fn show_field[F](name: Str, index: usize, value: F) -> Str {
    "{index}:{name}={value}"
}

fn summarize[T](value: T) -> Str {
    let parts = meta.map_fields[Str](value, show_field)
    "{meta.kind[T]()}({meta.arity[T]()}): " + str.join(Vec.from(parts), ", ")
}

effect fn main() {
    let r = Reading { city: "Oslo", degrees: 7 }
    io.println(summarize(r))
    io.println("fields={meta.field_names[Reading]()} tags={meta.tag_names[Alert]()}")
    io.println("city={meta.field[Str](r, "city")}")
}
```

```text output
record(2): 0:city=Oslo, 1:degrees=7
fields=[city, degrees] tags=[Calm, Frost]
city=Oslo
```

> **Migrating from 0.3.0?** `meta.project` and `meta.construct` were replaced by `meta.dispatch` and the explicit reflection combinators above. See [JSON & custom codecs](codecs.md) for full end-to-end codec patterns.
