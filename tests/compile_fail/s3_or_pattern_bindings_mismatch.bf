// @error E_OR_PATTERN_BINDINGS
fn bad_or(v: [#A(Int) | #B]) -> Int {
    match v {
        #A(x) | #B => x,
    }
}

effect fn main() {
    let _ = bad_or(#B)
}
