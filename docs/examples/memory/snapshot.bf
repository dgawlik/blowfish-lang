use std::io
use std::collections::Vec

effect fn main() {
    let mut current = Vec.new[Int]()
    current.push(10)
    let previous = current
    current[0] = 15
    io.println(previous[0])
    io.println(current[0])
}
