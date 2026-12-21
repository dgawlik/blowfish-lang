use std::{ascii, io}

effect fn main() {
    let mut frame = Bytes.with_capacity(16)
    frame.write_u16_be(3)
    frame.append(b"sun")
    frame.write_u32_le(0x01020304)

    let size: usize = frame.read_u16_be(0)?
    let view = frame.slice(2..(2 + size))?
    let payload = view.compact()
    let tag = frame.read_u32_le(5)?
    let text = Str.from_utf8(payload)?

    let mut arr: [u8; 3] = payload.try_to_array[3]()?
    arr[0] = 83 // 'S'
    let upper = Str.from_utf8(arr.to[Bytes]())?
    let num = ascii.parse_uint(b"ff", 16, 1000) ?? 0

    io.println("text={text} upper={upper} tag={tag} hex={num}")
    #Ok(())
}
