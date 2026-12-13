// @exit 101
// @stderr overflow
fn main() -> Int {
    let min_i64: i64 = -9223372036854775808
    -min_i64
}
