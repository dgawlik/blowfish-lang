// Golden IR snapshot test: site-local numeric widening, checked & truncating downcasts.

fn widen_and_cast(a: u16, b: i16) -> i32 {
    let sum = a + b
    let narrow = sum.trunc_to_i8()
    let back: i32 = narrow
    back
}

fn safe_narrow(x: Int) -> Int {
    match x.try_to_u8() {
        #Ok(v) => v
        #Overflow => -1
    }
}

effect fn main() {
    io.println(widen_and_cast(20, -5))
    io.println(safe_narrow(200))
    io.println(safe_narrow(300))
}
