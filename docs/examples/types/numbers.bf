use std::io

fn clamp_byte(n: Int) -> Str {
    match n.try_to_u8() {
        #Ok(b) => "byte {b}"
        #Overflow => "overflow ({n})"
    }
}

effect fn main() {
    let a: u16 = 40
    let b: i16 = -5
    let sum = a + b                  // Lossless join: i32
    let f: f32 = 1.5
    let wide: f64 = f + 2.25         // Lossless widening: f32 -> f64

    let parsed_int = Int.parse("120")?
    let parsed_flt = Float.parse("3.5")?
    let approx = parsed_int.trunc_to_f64() + parsed_flt

    io.println("sum={sum} wide={wide} approx={approx}")
    io.println(clamp_byte(200))
    io.println(clamp_byte(300))
    #Ok(())
}
