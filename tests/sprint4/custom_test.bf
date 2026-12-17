use std::testing
use std::collections::Vec
use std::io;



effect fn test_inference() {
    let mut x = Vec[Int].new()
    x.push(1)
    x.push(2)
    x.push(3)

    let y = x.map(fn(v) { v + 1 })
    io::println(y)
}