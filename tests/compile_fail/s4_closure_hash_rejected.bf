// @error E_TYPE_MISMATCH
fn main() -> u64 {
    let f = fn(x: Int) -> Int { x + 1 }
    hash(f)
}
