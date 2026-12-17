// @error E_BREAK_OUTSIDE_LOOP
fn main() -> Int {
    loop {
        let f = fn() {
            break
        }
        f()
        break 0
    }
}
