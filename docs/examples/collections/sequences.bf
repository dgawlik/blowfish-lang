use std::{io, iter, math}

effect fn main() {
    let offsets: [Int; 3] = [-1, 0, 1]
    let mut fixed_heap = Array.from(offsets.map(fn(x) { x * 10 }))
    fixed_heap[1] = 5   // FBIP in-place update when uniquely owned

    let mut readings = Vec.with_capacity[Int](4)
    for d in fixed_heap { readings.push(20 + d) }
    readings.push(math.clamp(99, 0, 50))

    let last = readings.try_pop()?
    io.println("sum={iter.sum(readings)} popped={last} first={readings.try_get(0)?}")
    io.println("missing={readings.get(9) ?? -1} rev0={iter.reverse(readings)[0]}")
    #Ok(())
}
