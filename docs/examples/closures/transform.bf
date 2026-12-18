use std::io

effect fn main() {
    let values = [1, 2, 3, 4]
    let squares = values.map(fn(n) { n * n })
    let sum = squares.fold(0, fn(total, n) { total + n })
    io.println(sum)
}
