use std::{io, meta}

alias Result[T] = [#Ok(T) | #FlagError(Str)]
alias Flags = { archived: Bool, visible: Bool }

fn to_value[T](v: T) -> Result[Bytes] { meta.project[Bytes](v) }
fn from_value[T](v: Bytes) -> Result[T] { meta.construct[T](v) }

fn encode_bool(v: Bool) -> Result[Bytes] {
    if v { #Ok(b"\x01") } else { #Ok(b"\x00") }
}

fn encode_record(fields: Vec[(Str, Bytes)]) -> Result[Bytes] {
    let mut out = Bytes.with_capacity(fields.len())
    for (_, data) in fields { out.append(data) }
    #Ok(out)
}

fn check_record(data: Bytes, count: usize) -> Result[()] {
    if data.len() == count { #Ok(()) } else { #FlagError("wrong length") }
}

fn decode_bool(data: Bytes) -> Result[Bool] {
    if data == b"\x01" { return #Ok(true) }
    if data == b"\x00" { return #Ok(false) }
    #FlagError("invalid flag")
}

fn decode_field[T](data: Bytes, key: Str, index: usize, optional: Bool) -> Result[T] {
    let _ = optional
    match data.slice(index..index + 1) {
        #Ok(part) => from_value[T](part)
        #OutOfBounds => #FlagError("missing {key}")
    }
}

fn round_trip() -> Result[Flags] {
    let bytes = to_value({ visible: true, archived: false })?
    from_value[Flags](bytes)
}

effect fn main() {
    match round_trip() {
        #Ok(flags) => io.println(flags.visible)
        #FlagError(e) => io.println(e)
    }
}
