repr(C) type Point = { x: f64, y: f64 }

pub extern "C" fn midpoint(a: Point, b: Point) -> Point {
    Point { x: (a.x + b.x) / 2.0, y: (a.y + b.y) / 2.0 }
}

pub extern "C" fn translate(mut p: Point, dx: f64, dy: f64) {
    p.x = p.x + dx
    p.y = p.y + dy
}

pub extern "C" fn read_x(ref p: Point) -> f64 {
    p.x
}
