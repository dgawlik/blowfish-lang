# Records, aliases and nominal types

Use a record for facts that belong together. Give it a name when your API needs to distinguish this particular concept from another record with similar fields.

## Give the data a name

```blowfish readings.bf
use std::io

type StationId = Int
alias Tenths = Int
type Reading = { station: StationId, value: Tenths }

fn adjust(reading: Reading, correction: Tenths) -> Reading {
    Reading { ..reading, value: reading.value + correction }
}

effect fn main() {
    let original = Reading { station: StationId(7), value: 181 }
    let revised = adjust(original, -2)
    io.println("Station {revised.station.inner()}")
    io.println("{original.value} becomes {revised.value}")
}
```

```text output
Station 7
181 becomes 179
```

`type StationId = Int` creates a **nominal type**. Construct it with `StationId(7)`. The visible wrapper’s `inner()` returns the integer. Accidentally supplying a bare temperature to a parameter expecting `StationId` is a type error.

`alias Tenths = Int` is a second spelling for the same type. It describes the unit to readers but cannot prevent mixing units. If that distinction matters to correctness, introduce a nominal wrapper for tenths too.

`..reading` carries the existing fields into a new record. The original remains available. To change one local record directly, bind it with `let mut` and assign to a field.

## Ask for only the fields you use

```blowfish names.bf
use std::io

type Station = { name: Str, elevation: Int }
type Operator = { name: Str, active: Bool }

fn caption(x: { name: Str, ..r }) -> Str {
    "Name: " + x.name
}

effect fn main() {
    io.println(caption(Station { name: "Peak", elevation: 900 }))
    io.println(caption(Operator { name: "Ada", active: true }))
}
```

```text output
Name: Peak
Name: Ada
```

A **row** describes a set of fields. `..r` stands for the rest of that set. A caller must supply a visible `name: Str`. The compiler checks this at each call and can specialize the field access for the actual record layout.

This is **row polymorphism**. It lets two unrelated types share a function without adopting a common parent. Inside `caption` you cannot read `elevation` because the signature makes no promise that it exists. An [opaque type](modules.md) can keep its fields private even if its layout happens to fit.

**Try it.** Add a third record whose `name` is an `Int`. Read the error, then write a conversion that produces the intended display string.
