use std::io

fn in_range(x: Int, lo: Int, hi: Int) -> Bool {
    lo <= x and x < hi
}

effect fn main() {
    let online = true
    let ready = false
    let retry = true
    let proceed = (online and ready) or retry

    let a: u16 = 0x0F0F
    let b: u16 = 0x00FF
    let masked = bit_and(a, b)
    let shifted = shl(masked, 4)
    let combined = bit_or(shifted, bit_xor(0x0003, 0x0001))

    // Every block is an expression; its final expression supplies the value.
    let label = {
        let ok = in_range(7, 0, 10) and proceed
        if ok { "active" } else { "idle" }
    }

    io.println("{label} masked={masked} combined={combined}")
}
