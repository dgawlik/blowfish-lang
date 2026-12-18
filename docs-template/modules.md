# Modules, visibility and opaque types

A file defines a module. Split code at a boundary you want to protect. We’ll make a station catalog where callers can create a station and read its label, but cannot depend on the field used to store it.

## Put the representation behind a module

Create a directory called `catalog`. Put these two files under `catalog/src/`. The [package chapter](packages.md) adds the manifest and a client.

```blowfish catalog/src/station.bf
//! Public operations on weather stations.

/// A weather station with a private display name.
pub opaque type Station = { name: Str }

/// Construct a station. Supply a human-readable name.
pub fn station(name: Str) -> Station {
    Station { name: name }
}

fn prefix() -> Str { "Station " }

/// Format a station label.
pub fn label(s: Station) -> Str {
    prefix() + s.name
}
```

`pub` makes an item accessible to other modules. The helper `prefix` stays private. An opaque type lets clients name and pass `Station`, while construction and direct field access stay inside its defining module. Change the storage later and clients using `label` need no new field names.

## Choose a public surface

```blowfish catalog/src/lib.bf
//! Station catalog.
pub use station::{Station, station, label}
```

`use` binds names in one module. `pub use` also re-exports them through that module. A client can now import the three names from the library root. A file named `src/weather/station.bf` would have the module path `weather::station`.

| Import | How to use it |
| --- | --- |
| `use std::io` | Call `io.println("hi")` |
| `use std::{io, fs}` | Use both module names |
| `use std::io as console` | Call `console.println("hi")` |
| `use station::{Station, label}` | Refer to `Station` and `label` directly |

Use `::` to separate module path segments. A dot after an imported module name accesses its members. A dot after a value invokes [method lookup](interfaces.md). Give two imports different aliases if their short names collide.

## Design question

Would a public record be easier? Use one when callers should freely construct and inspect all fields. Choose an opaque type when you need to preserve an invariant, change the representation, or keep external code on a small set of operations. A transparent alias alone cannot enforce that boundary.

**Try it.** In the next chapter’s client, replace `label(s)` with `s.name`. The compiler should reject access from outside `station.bf`.
