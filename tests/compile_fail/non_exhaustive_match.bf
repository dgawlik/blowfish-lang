// @error E_NON_EXHAUSTIVE_MATCH

fn incomplete_checked(x: Int) -> Int {
    match x.try_to_u8() {
        #Ok(v) => v
    }
}
