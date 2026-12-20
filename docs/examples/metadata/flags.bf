use std::{io, meta}

alias Flags = { archived: Bool, visible: Bool }
alias Result[T] = [#Ok(T) | #FlagError(Str)]

fn to_value[T](value: T) -> Result[Bytes] { meta.project[Bytes](value) }
fn from_value[T](data: Bytes) -> Result[T] { meta.construct[T](data) }

fn encode_bool(value: Bool) -> Result[Bytes] {
    if value { #Ok(b"Y") } else { #Ok(b"N") }
}

fn decode_bool(data: Bytes) -> Result[Bool] {
    if data == b"Y" { return #Ok(true) }
    if data == b"N" { return #Ok(false) }
    #FlagError("expected Y or N")
}

fn encode_record(fields: Vec[(Str, Bytes)]) -> Result[Bytes] {
    let mut out = Bytes.with_capacity(fields.len())
    for (_, data) in fields {
        if data.len() != 1 { return #FlagError("expected one byte per field") }
        out.append(data)
    }
    #Ok(out)
}

fn check_record(data: Bytes, count: usize) -> Result[()] {
    if data.len() == count { #Ok(()) } else { #FlagError("wrong length") }
}

fn decode_field[T](data: Bytes, key: Str, index: usize, optional: Bool) -> Result[T] {
    let _ = optional
    match data.slice(index..index + 1) {
        #Ok(part) => from_value[T](part)
        #OutOfBounds => #FlagError("missing {key}")
    }
}

effect fn main() {
    let flags: Flags = { visible: true, archived: false }
    io.println(to_value(flags))
    match from_value[Flags](b"NY") {
        #Ok(copy) => io.println("archived={copy.archived}, visible={copy.visible}")
        #FlagError(message) => io.println(message)
    }
    io.println(from_value[Flags](b"N"))
    io.println(from_value[Flags](b"N?"))
}
