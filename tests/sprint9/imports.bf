use std::ffi::RawPtr
repr(C) type Point = { x: f64, y: f64 }
repr(C) type Matrix = { m: [f64; 16] }
opaque type DbHandle = Unit
extern "C" {
    effect fn midpoint(a: Point, b: Point) -> Point
    effect fn translate(mut p: Point, dx: f64, dy: f64)
    effect fn sample(ref m: Matrix) -> f64
    effect fn update(mut m: Matrix)
    effect fn flag() -> Bool
    effect fn db_open(port: u16) -> RawPtr[DbHandle]?
    effect fn verify(db: RawPtr[DbHandle]) -> Bool
    effect fn present(db: RawPtr[DbHandle]?) -> Bool
}
effect fn main() {
    let mut p = Point { x: 1.0, y: 2.0 }
    let old = p
    translate(mut p, 4.0, 2.0)
    io.println(midpoint(old, p).x)
    let mut a = Matrix { m: [7.0; 16] }
    let b = a
    for i in 0..10000 { update(mut a) }
    io.println(sample(a))
    io.println(sample(b))
    io.println(a.m[15])
    io.println(flag() == true)
    io.println(present(db_open(0)))
    let db = db_open(1)
    if db != null { io.println(verify(db)) }
}
