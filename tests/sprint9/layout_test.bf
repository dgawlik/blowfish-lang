use std::testing
repr(C) type Matrix = { m: [f64; 16] }
repr(C) type Scene = { start: u8, pair: [Matrix; 2], end: Int }

fn test_inline_arrays() {
    let a = Matrix { m: [7.0; 16] }
    let b = Matrix { m: [8.0; 16] }
    let s = Scene { start: 17, pair: [a, b], end: 42 }
    for i in 0..5000 {
        let copy = Scene { start: 17, pair: [a, b], end: 42 }
        testing.assert(copy == s)?
        testing.assert(copy.pair[1].m[15] == 8.0)?
        testing.assert(s.pair[0].m[0] == 7.0)?
        testing.assert(copy.end == 42)?
    }
    #Ok(())
}
