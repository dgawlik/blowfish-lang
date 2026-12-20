use std::{io, meta}

alias Flags = { archived: Bool, visible: Bool }
alias Result[T] = [#Ok(T) | #FlagError(Str)]

fn to_value[T](value: T) -> Result[Bytes] { meta.dispatch[T](value, { bool: encode_bool, record: encode_record }) }
fn from_value[T](data: Bytes) -> Result[T] { meta.dispatch[T](data, { bool: decode_bool, record: decode_record }) }

fn encode_bool(value: Bool) -> Result[Bytes] {
    if value { #Ok(b"Y") } else { #Ok(b"N") }
}

fn decode_bool(data: Bytes) -> Result[Bool] {
    if data == b"Y" { return #Ok(true) }
    if data == b"N" { return #Ok(false) }
    #FlagError("expected Y or N")
}

fn append_flag[T](packet: Bytes, name: Str, index: usize, value: T) -> Result[Bytes] {
    let _ = index
    let part = to_value(value)?
    if part.len() != 1 { return #FlagError("expected one byte for {name}") }
    let mut out = packet
    out.append(part)
    #Ok(out)
}

fn encode_record[T](value: T) -> Result[Bytes] {
    let start = Bytes.with_capacity(meta.arity[T]())
    #Ok(meta.try_fold_fields[Bytes](value, start, append_flag))
}

fn decode_record[T](data: Bytes) -> Result[T] {
    if data.len() != meta.arity[T]() { return #FlagError("wrong length") }
    #Ok(meta.try_build_fields[T](data, decode_field))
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
