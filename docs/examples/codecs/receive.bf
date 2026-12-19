use std::{io, json}

alias Reading = { name: Str, degrees: f64, note: Str? }

effect fn main() {
    let packet = b"{\"name\":\"Oslo\",\"degrees\":7.5}"
    match json.decode_bytes[Reading](packet) {
        #Ok(r) => {
            io.println("{r.name}: {r.degrees} degrees")
            io.println(r.note ?? "No note")
            io.println(json.encode(r))
        }
        #JsonError(message) => io.println(message)
    }
}
