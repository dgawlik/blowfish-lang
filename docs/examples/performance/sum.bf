use std::io

fn sum(values: Vec[Int]) -> Int {
    let mut total = 0
    for value in values { total = total + value }
    total
}

effect fn main() {
    let mut values = Vec.with_capacity[Int](1000)
    for n in 1..=1000 { values.push(n) }
    io.println(sum(values))
}
