// @exit 101
// @stderr overflow
fn main() -> Int {
    let x: Int = 9223372036854775807
    let y = x + 1
    y
}
