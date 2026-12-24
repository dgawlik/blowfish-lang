use std::{io, meta, str}

type Reading = { city: Str, degrees: Int }
type Alert = [#Calm | #Frost(Int)]

fn show_field[F](name: Str, index: usize, value: F) -> Str {
    "{index}:{name}={value}"
}

fn summarize[T](value: T) -> Str {
    let parts = meta.map_fields[Str](value, show_field)
    "{meta.kind[T]()}({meta.arity[T]()}): " + str.join(Vec.from(parts), ", ")
}

effect fn main() {
    let r = Reading { city: "Oslo", degrees: 7 }
    io.println(summarize(r))
    io.println("fields={meta.field_names[Reading]()} tags={meta.tag_names[Alert]()}")
    io.println("city={meta.field[Str](r, "city")}")
}
