use std::{io, json, meta}

alias Station = { name: Str, degrees: f64, note: Str? }

effect fn main() {
    let station: Station = { name: "Oslo", degrees: 7.5, note: null }
    io.println(meta.field_count[Station]())
    let text = json.encode(station)
    io.println(text)
    match json.decode[Station](text) {
        #Ok(s) => io.println(s.name)
        #JsonError(e) => io.println(e)
    }
}
