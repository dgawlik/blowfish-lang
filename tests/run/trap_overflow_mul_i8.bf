// @exit 101
// @stderr overflow
fn main() -> Int {
    let x: i8 = 100
    let y: i8 = 2
    let z = x * y
    let out: Int = z
    out
}
