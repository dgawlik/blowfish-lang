use std::io

fn keep(value) { value }

fn below_limit(value: Int, limit: Int) -> Bool {
    value < limit
}

effect fn main() {
    let count = keep(12)
    let station = keep("Oslo")
    io.println("{station}: {below_limit(count, 20)}")
}
