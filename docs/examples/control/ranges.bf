use std::io

effect fn main() {
    let mut sum = 0
    for n in 1..=4 {
        if n == 3 { continue }
        sum = sum + n
    }
    while sum > 5 { sum = sum - 1 }
    let result = loop {
        if sum == 5 { break "ready" }
        sum = sum + 1
    }
    io.println(result)
}
