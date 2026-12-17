// @error E_MUT_CLOSURE_CAPTURE
fn main() -> Int {
    let mut x = 1
    let f = fn() -> Int {
        x = x + 1
        x
    }
    f()
}
