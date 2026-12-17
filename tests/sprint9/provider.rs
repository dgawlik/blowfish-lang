#[derive(Copy, Clone)]
#[repr(C)]
pub struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
pub struct Matrix {
    m: [f64; 16],
}
#[unsafe(no_mangle)]
pub extern "C" fn midpoint(a: Point, b: Point) -> Point {
    Point {
        x: (a.x + b.x) / 2.,
        y: (a.y + b.y) / 2.,
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn translate(p: &mut Point, dx: f64, dy: f64) {
    p.x += dx;
    p.y += dy
}
#[unsafe(no_mangle)]
pub extern "C" fn sample(m: &Matrix) -> f64 {
    m.m[15]
}
#[unsafe(no_mangle)]
pub extern "C" fn update(m: &mut Matrix) {
    m.m[15] += 1.
}
#[unsafe(no_mangle)]
pub extern "C" fn flag() -> u8 {
    255
}
#[unsafe(no_mangle)]
pub extern "C" fn db_open(port: u16) -> *const u8 {
    if port == 0 { std::ptr::null() } else { &42 }
}
#[unsafe(no_mangle)]
pub extern "C" fn present(db: *const u8) -> u8 {
    (!db.is_null()).into()
}

#[unsafe(no_mangle)]
pub extern "C" fn verify(db: *const u8) -> u8 {
    present(db)
}
