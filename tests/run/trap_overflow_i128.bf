// @exit 101
// @stderr overflow
fn main() -> Int {
    let a: i128 = 170141183460469231731687303715884105727
    let b: i128 = a + 1
    b.trunc_to_i64()
}
