// @error E_NON_EXHAUSTIVE_MATCH
fn unwrap_bad(x: Int?) -> Int {
    match x {
        0 => 10,
        1 => 20,
    }
}

effect fn main() {
    let _ = unwrap_bad(null)
}
