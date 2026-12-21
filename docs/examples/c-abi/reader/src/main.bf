use std::io
repr(C) type Point = { x: f64, y: f64 }

extern "C" {
    effect fn read_x(ref p: Point) -> f64
}

effect fn main() {
    let p = Point { x: 2.0, y: 1.0 }
    io.println(read_x(p) == 2.0)
}
