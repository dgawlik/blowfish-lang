#[repr(C)]
struct Point {
    x: f64,
    y: f64,
}

#[cfg(windows)]
#[link(name = "advapi32")]
#[link(name = "bcrypt")]
unsafe extern "C" {}

#[link(name = "geometry", kind = "static")]
unsafe extern "C" {
    fn bf_rt_init();
    fn translate(p: *mut Point, dx: f64, dy: f64);
    fn read_x(p: *const Point) -> f64;
}

fn main() {
    let mut p = Point { x: 2.0, y: 1.0 };
    // Both calls use a live, aligned Point and retain no pointer.
    unsafe {
        bf_rt_init();
        translate(&mut p, 3.0, 0.0);
        assert_eq!(read_x(&p), 5.0);
    }
    println!("x = {}", p.x);
}
