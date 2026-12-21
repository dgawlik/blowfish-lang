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
