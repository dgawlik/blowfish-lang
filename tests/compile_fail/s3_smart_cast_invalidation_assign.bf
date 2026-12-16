// @error E_TYPE_MISMATCH
fn bad_rebind(mut x: Int?) -> Int {
    if x != null {
        x = null
        let y: Int = x
        y
    } else {
        0
    }
}

effect fn main() {
    let mut v: Int? = 5
    let _ = bad_rebind(mut v)
}
