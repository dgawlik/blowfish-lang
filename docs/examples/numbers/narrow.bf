use std::io

effect fn main() {
    let value: Int = 300
    match value.try_to_u8() {
        #Ok(byte) => io.println(byte)
        #Overflow => io.println("outside 0..255")
    }
    io.println(value.trunc_to_u8())
}
