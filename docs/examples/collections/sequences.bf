use std::{io, iter, math}
use std::collections::Vec

effect fn main() {
    let offsets: [Int; 3] = [-1, 0, 1]
    let scaled = offsets.map(fn(x) { x * 10 })

    let mut readings = Vec.with_capacity[Int](4)
    for d in scaled { readings.push(20 + d) }
    readings.push(math.clamp(99, 0, 50))

    let last = readings.pop()?
    io.println("sum={iter.sum(readings)} popped={last} first={readings.try_get(0)?}")
    io.println("missing={readings.get(9) ?? -1} rev0={iter.reverse(readings)[0]}")
    #Ok(())
}
