# Records, Nominal Types and Row Polymorphism

Blowfish separates **nominal identity** (distinct domain types that cannot be mixed by accident) from **structural rows** (functions that accept any record possessing the fields they read).

## Three Type Declarations: `type`, `opaque type` and `alias`

| Form | Identity | Construction & Field Access |
| --- | --- | --- |
| `alias Name = T` | Transparent synonym (`Name == T`) | Interchangeable everywhere; carries its own `///` doc metadata |
| `type Name = { ... }` / `type Id = Int` | Distinct nominal type | Public fields, `Name { ... }` / `Name(v)` constructor, `.inner()` unwrap |
| `opaque type Name = { ... }` | Distinct encapsulated nominal type | Private fields, constructor, and `.inner()` outside its defining module |

Explicit conversions between distinct nominal types implement the prelude `From[S]` interface, unlocking both `Target.from(src)` and `src.to[Target]()`.

```blowfish nominals.bf
use std::io

type StationId = Int
type Reading = { station: StationId, value: Int, note?: Str }
type Summary = { label: Str }

impl From[Reading] for Summary {
    fn from(r: Reading) -> Summary {
        let extra = r.note ?? "ok"
        Summary { label: "S{r.station.inner()}={r.value} ({extra})" }
    }
}

effect fn main() {
    let base = Reading { station: StationId(7), value: 18 }
    let revised = Reading { ..base, value: 21, note: "calibrated" }
    let s1 = Summary.from(base)
    let s2 = revised.to[Summary]()
    io.println(s1.label)
    io.println(s2.label)
}
```

```text output
S7=18 (ok)
S7=21 (calibrated)
```

## Optional Fields, Tuples and Row Polymorphism

- **Optional fields (`field?: T`):** Have type `T?` and may be omitted when constructing a record (`note?: Str` above). Required nullable fields (`note: Str?`) must still be supplied at construction (passing `null` explicitly).
- **Functional updates (`..base`):** `Reading { ..base, value: 21 }` builds a new record carrying unchanged fields forward (and reuses memory in place via Perceus FBIP when `base` is uniquely owned).
- **Row polymorphism (`{ field: T, ..r }`):** Reads public fields of any anonymous record or non-opaque nominal record, monomorphized per concrete layout with zero runtime dictionary lookup. Use lacks constraints (`[r \ {tag}]`) when extending a row to guarantee the added field name is not already present.
- **Tuples:** Fixed-arity positional products `(a, b)` indexed with `.0`, `.1`, `?.0`, and mutable `t.0 = v`. Single-element tuples require a trailing comma `(x,)`.

```blowfish rows.bf
use std::io

type Station = { name: Str, elevation: Int }
type Operator = { name: Str, active: Bool }

fn caption[r](item: { name: Str, ..r }) -> Str {
    "Name: {item.name}"
}

fn with_tag[r \ {tag}](item: { ..r }, tag: Str) -> { tag: Str, ..r } {
    { ..item, tag: tag }
}

effect fn main() {
    io.println(caption(Station { name: "Peak", elevation: 900 }))
    io.println(caption(Operator { name: "Ada", active: true }))

    let tagged = with_tag({ host: "localhost", port: 8080 }, "dev")
    io.println("{tagged.host}:{tagged.port} [{tagged.tag}]")

    let mut pair = ("Oslo", 7)
    pair.1 = 9
    io.println("{pair.0} -> {pair.1}")
}
```

```text output
Name: Peak
Name: Ada
localhost:8080 [dev]
Oslo -> 9
```
