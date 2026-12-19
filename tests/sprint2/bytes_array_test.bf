use std::testing

fn roundtrip[const N: usize](data: Bytes) -> [#Ok(Bytes) | #LengthMismatch] {
    let array: [u8; N] = data.try_to_array[N]()?
    #Ok(array.to[Bytes]())
}

fn test_exact_length_and_offset() {
    let data = b"!\x00\x80\xff?".slice(1..4)?
    let array = data.try_to_array[3]()?
    testing.assert_eq(array[0], 0)?
    testing.assert_eq(array[1], 128)?
    testing.assert_eq(array[2], 255)?
    testing.assert_eq(Bytes.from(array), data)?
    let short = match data.try_to_array[4]() {
        #LengthMismatch => true,
        #Ok(_) => false,
    }
    let long = match data.try_to_array[2]() {
        #LengthMismatch => true,
        #Ok(_) => false,
    }
    testing.assert(short and long)?
    #Ok(())
}

fn test_empty_and_layout_boundaries() {
    testing.assert_eq(roundtrip[0](Bytes.new())?, b"")?
    testing.assert_eq(roundtrip[1](b"a")?, b"a")?
    let source = b"!0123456789abcdefghijklmnopqrstuvwxyz"
    testing.assert_eq(roundtrip[31](source.slice(1..32)?)?, source.slice(1..32)?)?
    testing.assert_eq(roundtrip[32](source.slice(1..33)?)?, source.slice(1..33)?)?
    testing.assert_eq(roundtrip[33](source.slice(1..34)?)?, source.slice(1..34)?)?
    #Ok(())
}

fn test_independent_boxed_copies() {
    let mut buffer = Bytes.new()
    for i in 0..4096 { buffer.push(i.trunc_to_u8()) }
    for i in 0..100 {
        let mut array = buffer.try_to_array[4096]()?
        let copy = array.to[Bytes]()
        array[1] = 77
        testing.assert_eq(copy[1], 1)?
        testing.assert_eq(buffer[1], 1)?
        testing.assert_eq(array[4095], 255)?
        testing.assert_eq(copy, buffer)?
        let mismatch = match buffer.try_to_array[4097]() {
            #LengthMismatch => true,
            #Ok(_) => false,
        }
        testing.assert(mismatch)?
    }
    #Ok(())
}
