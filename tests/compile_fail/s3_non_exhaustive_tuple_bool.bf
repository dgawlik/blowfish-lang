// @error E_NON_EXHAUSTIVE_MATCH
fn classify(pair: (Bool, Bool)) -> Int {
    match pair {
        (true, true) => 1,
        (true, false) => 2,
        (false, false) => 3,
    }
}

effect fn main() {
    let _ = classify((false, true))
}
