use std::io
use std::collections::{Map, Vec}

effect fn main() {
    let mut counts = Map.new[Str, Int]()
    let mut order = Vec.new[Str]()

    for city in ["Oslo", "Riga", "Oslo", "Lima", "Riga"] {
        if not counts.contains_key(city) {
            order.push(city)
        }
        let prev = counts.get(city) ?? 0
        counts.insert(city, prev + 1)
    }

    for city in order {
        io.println("{city}: {counts[city]}")
    }
    let removed = counts.remove("Lima")?
    io.println("removed Lima={removed} remaining={counts.len()}")
    #Ok(())
}
