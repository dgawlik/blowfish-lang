use std::io
use framed

alias Station = { code: u64, name: Str }

fn round_trip(station: Station) -> [#Ok(Station) | #FrameError(Str)] {
    let packet = framed.to_value(station)?
    framed.from_value[Station](packet)
}

effect fn main() {
    let station: Station = { code: 42, name: "Oslo" }
    match round_trip(station) {
        #Ok(copy) => io.println("{copy.code}: {copy.name}")
        #FrameError(message) => io.println(message)
    }
}
