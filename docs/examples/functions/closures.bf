use std::io

fn apply_twice(f: fn(Int) -> Int, n: Int) -> Int {
    f(f(n))
}

effect fn main() {
    let mut offset = 2
    let shift = fn(x) { x + offset }   // Captures snapshot offset = 2
    offset = 100

    let nums = [1, 2, 3, 4]
    let total = nums.map(fn(n) { n * n }).fold(0, fn(acc, n) { acc + n })

    io.println("twice={apply_twice(shift, 3)} offset={offset} sum_sq={total}")
}
