use std::io
use std::collections::Vec

effect fn main() {
    let offsets: [Int; 3] = [-1, 0, 1]
    let mut readings = Vec.with_capacity[Int](3)
    for offset in offsets { readings.push(20 + offset) }
    io.println(readings[0])
    io.println(readings.get(3) ?? -1)
    io.println(readings.pop()?)
    io.println(readings.len())
    #Ok(())
}
