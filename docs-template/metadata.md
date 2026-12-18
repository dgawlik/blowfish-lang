# Documentation and runtime metadata

Blowfish can preserve a declaration’s documentation and let a running program read it. This is useful for generated help, inspectors and tools that show field names.

## Attach a comment to the right thing

```blowfish describe.bf
//! Weather observations.
use std::{io, meta}

/// A reading from one station.
type Reading = {
    /// Temperature in tenths of a degree.
    value: Int
}

/// A named view of a reading.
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
A named view of a reading.
Temperature in tenths of a degree.
```

- `//!` at the top describes the module.
- `///` immediately before a declaration describes that item. It also works on fields and interface methods.
- `//` and `/* ... */` are source comments. An editor may display them as help. Use the documentation forms for persistent compiler metadata.

## Query a declaration or value

`meta.info[T]()` asks about a named type. `meta.info(value)` examines a value. A `Meta` record includes `name`, `module`, `type_name`, `kind` and a nullable `doc`. For `dyn` values, runtime metadata can identify the concrete implementation. Use `meta.name` or `meta.type_name` when you need only one string.

A transparent alias can carry its own documentation even though it has the same value type as its target. Ask by the alias name to read that specific description. `field_info` returns a nullable record because a field may be absent or hidden. The example uses `?.` and `??` so either a missing field or missing documentation yields a useful message.

## Ship with or without documentation

```powershell
bf run describe.bf
bf run describe.bf --strip-docs
```

The second run should print the four fallback messages. Keep essential validation and behavior independent of documentation strings. If you ship in-program help based on these strings, include them in the release build and test that build.
