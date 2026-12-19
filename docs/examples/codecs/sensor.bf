use std::{io, json}
use std::json::{CodecResult}

alias Sensor = { id: u8, name: Str }

fn normalize(text: Str) -> CodecResult[Str] {
    let sensor = json.decode[Sensor](text)?
    json.try_encode(sensor)
}

effect fn main() {
    let text = "\{\"id\":\"42\",\"name\":\"Oslo\"}"
    match normalize(text) {
        #Ok(clean) => io.println(clean)
        #JsonError(message) => io.println("Cannot read sensor: {message}")
    }
}
