use std::{io, str}

effect fn main() {
    let city = "Zürich"
    let first = city.get(1) ?? '?'
    let mid = city.slice(1..4)?

    io.println("{city}: scalars={city.len()} bytes={city.byte_len()} second={first} slice={mid}")
    io.println("upper={city.to_uppercase()} literal=\{ok}")

    let parts = str.split("a, b, c", ",")
    let mut cleaned = Vec.with_capacity[Str](parts.len())
    for p in parts {
        cleaned.push(str.trim(p))
    }
    io.println(str.join(cleaned, " | "))
    io.println("found_c={str.find(city, 'c') ?? 999} parsed={"42".parse[Int]()?}")
    #Ok(())
}
