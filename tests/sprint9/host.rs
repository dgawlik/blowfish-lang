#[derive(Copy, Clone)]
#[repr(C)]
struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
struct Matrix {
    m: [f64; 16],
}
#[cfg(windows)]
#[link(name = "advapi32")]
#[link(name = "bcrypt")]
unsafe extern "C" {}
#[link(name = "geometry", kind = "static")]
unsafe extern "C" {
    fn bf_rt_init();
    fn midpoint(a: Point, b: Point) -> Point;
    fn translate(p: *mut Point, dx: f64, dy: f64);
    fn read_x(p: *const Point) -> f64;
    fn normalize(x: u8) -> u8;
    fn matrix(a: Matrix) -> Matrix;
    fn sample(a: *const Matrix) -> f64;
}
fn main() {
    unsafe {
        bf_rt_init();
        let mut p = Point { x: 1.0, y: 2.0 };
        let old = p;
        translate(&mut p, 4.0, 2.0);
        assert_eq!(read_x(&p), 5.0);
        let q = midpoint(old, p);
        assert_eq!((q.x, q.y), (3.0, 3.0));
        assert_eq!(normalize(255), 1);
        assert_eq!(normalize(0), 0);
        for i in 0..10000 {
            let a = Matrix {
                m: std::array::from_fn(|n| i as f64 + n as f64),
            };
            let b = matrix(a);
            assert_eq!(sample(&b), i as f64 + 15.0);
        }
    }
    println!("host passed");
}
