use std::io

fn identity(x) { x }

fn in_bounds(v: Int, limit: Int) -> Bool {
    v >= 0 and v < limit
}

effect fn main() {
    let count = identity(12)       // Instantiated with Int
    let city = identity("Oslo")    // Instantiated with Str
    io.println("{city}: {in_bounds(count, 20)}")
}
