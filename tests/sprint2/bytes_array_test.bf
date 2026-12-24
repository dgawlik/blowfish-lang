use std::testing

fn try_to_fixed[const N: usize](data: Array[u8]) -> [#Ok([u8; N]) | #LengthMismatch] {
    if data.len() != N {
        return #LengthMismatch
    }
    let mut out: [u8; N] = [0; N]
    for i in 0..N {
        out[i] = data[i]
    }
    #Ok(out)
}

fn roundtrip[const N: usize](data: Array[u8]) -> [#Ok(Array[u8]) | #LengthMismatch] {
    let array: [u8; N] = try_to_fixed[N](data)?
    #Ok(Array.from(array))
}

fn test_exact_length_and_offset() {
    let data = b"!\x00\x80\xff?".slice(1..4)
    let array = try_to_fixed[3](data)?
    testing.assert_eq(array[0], 0)?
    testing.assert_eq(array[1], 128)?
    testing.assert_eq(array[2], 255)?
    testing.assert_eq(Array.from(array), data)?
    let short = match try_to_fixed[4](data) {
        #LengthMismatch => true,
        #Ok(_) => false,
    }
    let long = match try_to_fixed[2](data) {
        #LengthMismatch => true,
        #Ok(_) => false,
    }
    testing.assert(short and long)?
    #Ok(())
}

fn test_empty_and_layout_boundaries() {
    testing.assert_eq(roundtrip[0](Array.empty[u8]())?, b"")?
    testing.assert_eq(roundtrip[1](b"a")?, b"a")?
    let source = b"!0123456789abcdefghijklmnopqrstuvwxyz"
    testing.assert_eq(roundtrip[31](source.slice(1..32))?, source.slice(1..32))?
    testing.assert_eq(roundtrip[32](source.slice(1..33))?, source.slice(1..33))?
    testing.assert_eq(roundtrip[33](source.slice(1..34))?, source.slice(1..34))?
    #Ok(())
}

fn test_independent_boxed_copies() {
    let mut buffer = Buffer.new()
    for i in 0..4096 { buffer.push(i.trunc_to_u8()) }
    let bytes = buffer.to_array()
    for i in 0..100 {
        let mut array = try_to_fixed[4096](bytes)?
        let copy = Array.from(array)
        array[1] = 77
        testing.assert_eq(copy[1], 1)?
        testing.assert_eq(bytes[1], 1)?
        testing.assert_eq(array[4095], 255)?
        testing.assert_eq(copy, bytes)?
        let mismatch = match try_to_fixed[4097](bytes) {
            #LengthMismatch => true,
            #Ok(_) => false,
        }
        testing.assert(mismatch)?
    }
    #Ok(())
}
