// @error E_TYPE_MISMATCH
fn step_a(b: Bool) -> [#Ok(Int) | #Fail(Int)] {
    if b { #Ok(1) } else { #Fail(404) }
}

fn step_b(b: Bool) -> [#Ok(Int) | #Fail(Str)] {
    if b { #Ok(2) } else { #Fail("boom") }
}

fn combine(b: Bool) {
    let x = step_a(b)?
    let y = step_b(b)?
    #Ok(x + y)
}

effect fn main() {
    let _ = combine(true)
}
