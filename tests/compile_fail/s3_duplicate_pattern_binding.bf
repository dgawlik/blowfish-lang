// @error E_DUPLICATE_BINDING
fn dup_bind(pair: (Int, Int)) -> Int {
    match pair {
        (x, x) => x,
    }
}

effect fn main() {
    let _ = dup_bind((1, 2))
}
