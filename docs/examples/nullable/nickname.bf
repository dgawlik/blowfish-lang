use std::io

type Station = { name: Str, nickname: Str? }

fn label(station: Station) -> Str {
    station.nickname ?? station.name
}

fn length(text: Str?) -> usize {
    if text != null { text.len() } else { 0 }
}

effect fn main() {
    let a = Station { name: "North Ridge", nickname: null }
    let b = Station { ..a, nickname: "NR" }
    io.println(label(a))
    io.println(length(b.nickname))
    io.println(a.nickname?.len() ?? 0)
}
