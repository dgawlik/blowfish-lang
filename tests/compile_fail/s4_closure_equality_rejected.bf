// @error E_TYPE_MISMATCH
fn main() -> Bool {
    let f = fn(x: Int) -> Int { x + 1 }
    let g = fn(x: Int) -> Int { x + 2 }
    f == g
}
