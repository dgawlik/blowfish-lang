use std::{io, meta}

fn describe[T](name: Str, index: usize, value: T) -> Str {
    let _ = value
    let kind = meta.kind[T]()
    "{index}. {name} is {kind}"
}

effect fn main() {
    let station = { name: "Oslo", active: true, id: 7 }
    let lines = meta.map_fields[Str](station, describe)
    for line in lines { io.println(line) }
    io.println(meta.field[Str](station, "name"))
}
