use std::io
use std::collections::Map

effect fn main() {
    let mut counts = Map.new[Str, Int]()
    for name in ["Oslo", "Riga", "Oslo"] {
        let old = counts.get(name) ?? 0
        counts.insert(name, old + 1)
    }
    io.println(counts.get("Oslo") ?? 0)
    io.println(counts.contains_key("Lima"))
}
