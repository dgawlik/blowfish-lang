use std::{io, meta}

alias Result[T] = [#Ok(T) | #FlagError(Str)]

fn to_value[T](value: T) -> Result[Bytes] { meta.dispatch[T](value, { bool: encode_bool }) }
fn from_value[T](data: Bytes) -> Result[T] { meta.dispatch[T](data, { bool: decode_bool }) }

fn encode_bool(value: Bool) -> Result[Bytes] {
    if value { #Ok(b"Y") } else { #Ok(b"N") }
}

fn decode_bool(data: Bytes) -> Result[Bool] {
    if data == b"Y" { return #Ok(true) }
    if data == b"N" { return #Ok(false) }
    #FlagError("expected Y or N")
}

effect fn main() {
    io.println(to_value(true))
    io.println(from_value[Bool](b"N"))
    match from_value[Bool](b"?") {
        #Ok(value) => io.println(value)
        #FlagError(message) => io.println("Cannot read flag: {message}")
    }
}
