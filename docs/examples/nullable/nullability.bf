use std::io

type Station = { name: Str, nickname: Str?, coords: (Int, Int)? }

fn display_name(s: Station) -> Str {
    s.nickname ?? s.name
}

fn nick_length(text: Str?) -> usize {
    if text == null { return 0 }
    text.len() // Narrowed to `Str` after early return
}

effect fn main() {
    let a = Station { name: "North Ridge", nickname: null, coords: null }
    let b = Station { ..a, nickname: "NR", coords: (59, 10) }

    io.println(display_name(a))
    io.println("len(a)={nick_length(a.nickname)} len(b)={nick_length(b.nickname)}")
    io.println("chain(a)={a.nickname?.len() ?? 0} lat(b)={b.coords?.0 ?? -1}")
}
