use std::io

fn twice(f: fn(Int) -> Int, n: Int) -> Int {
    f(f(n))
}

effect fn main() {
    let mut offset = 2
    let shift = fn(x: Int) -> Int { x + offset }
    offset = 100
    io.println(twice(shift, 3))
    io.println(offset)
}
