use std::{io, json}

type Station = { city: Str, degrees: Int, note?: Str }

fn summarize(s: { city: Str, degrees: Int, ..r }) -> Str {
    "{s.city} reports {s.degrees} degrees"
}

effect fn main() {
    let reading = Station { city: "Oslo", degrees: 7 }
    io.println(summarize(reading))
    io.println(json.encode(reading))
}
