use std::io

effect fn main() {
    let packet = b"\x00\x03sun"
    let size: usize = packet.read_u16_be(0)?
    let payload = packet.slice(2..(2 + size))?
    let text = Str.from_utf8(payload)?
    io.println(text)
    #Ok(())
}
