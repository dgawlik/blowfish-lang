// @error E_NON_EXHAUSTIVE_MATCH
fn check_val(x: Int) -> Int {
    match x {
        0 => 1,
        n if n > 0 => n,
    }
}

effect fn main() {
    let _ = check_val(-5)
}
