// @error E_NON_EXHAUSTIVE_MATCH
fn describe(v: [#A(Int) | #B(Str) | #C]) -> Int {
    match v {
        #A(n) => n,
        #B(_) => 1,
    }
}

effect fn main() {
    let _ = describe(#C)
}
