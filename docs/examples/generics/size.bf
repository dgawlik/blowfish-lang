use std::io

fn total[const N: usize](values: [Int; N]) -> Int {
    let mut sum = 0
    for value in values { sum = sum + value }
    sum
}

effect fn main() {
    io.println(total([3, 4]))
    io.println(total([2; 5]))
}
