use std::io

effect fn main() {
    let packet = b"!sun?"
    let view = packet.slice(1..4)?
    let mut header: [u8; 3] = view.try_to_array[3]()?
    header[0] = 83
    let modified = header.to[Bytes]()
    io.println(Str.from_utf8(modified)?)
    io.println(Str.from_utf8(view)?)
    #Ok(())
}
