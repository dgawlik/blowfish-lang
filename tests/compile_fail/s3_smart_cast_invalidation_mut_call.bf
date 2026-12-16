// @error E_TYPE_MISMATCH
fn clear_opt(mut x: Int?) {
    x = null
}

fn bad_mut_call(mut x: Int?) -> Int {
    if x != null {
        clear_opt(mut x)
        let y: Int = x
        y
    } else {
        0
    }
}

effect fn main() {
    let mut v: Int? = 5
    let _ = bad_mut_call(mut v)
}
