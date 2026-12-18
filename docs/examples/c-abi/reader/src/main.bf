use std::io
repr(C) type Point = { x: f64, y: f64 }

extern "C" {
    effect fn read_x(ref p: Point) -> f64
}

effect fn sample() -> f64 {
    let point = Point { x: 2.0, y: 1.0 }
    read_x(point)
}

effect fn main() {
    io.println(sample() == 2.0)
}
