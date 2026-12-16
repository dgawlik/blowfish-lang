// @error E_TYPE_MISMATCH
fn nest[T](n: Int, x: T) -> Int {
    if n <= 0 {
        0
    } else {
        nest(n - 1, (x, x))
    }
}

effect fn main() {
    let _ = nest(3, 1)
}
