use std::io

fn sum(limit: Int) -> Int {
    let mut total = 0
    for n in 1..=limit {
        total = total + n
    }
    total
}

effect fn main() {
    io.println(sum(100))
}
