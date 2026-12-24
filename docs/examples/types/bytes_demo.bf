use std::{ascii, io}

effect fn main() {
    let mut frame = Buffer.with_capacity(16)
    frame.write_u16_be(3)
    frame.extend_from_array(b"sun")
    frame.write_u32_le(0x01020304)

    let size: usize = frame.read_u16_be(0)?
    let payload = frame.slice(2, 2 + size)?
    let tag = frame.read_u32_le(5)?
    let text = payload.to_str_utf8()?

    let mut arr = payload.to_array()
    arr[0] = 83 // 'S' (FBIP in-place array write)
    let upper = Str.from_utf8(arr)?
    let num = ascii.parse_uint(b"ff", 16, 1000) ?? 0

    io.println("text={text} upper={upper} tag={tag} hex={num}")
    #Ok(())
}
