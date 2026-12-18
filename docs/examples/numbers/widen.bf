use std::io

effect fn main() {
    let count: u16 = 60000
    let adjustment: i16 = -2
    let corrected: i32 = count + adjustment
    let measured: f64 = corrected
    io.println(corrected)
    io.println(measured == 59998.0)
}
