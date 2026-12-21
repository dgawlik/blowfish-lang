//! Demonstrates bindings, shadowing, numeric literals, and compile-time constants.
use std::io

const MAX_RETRIES: Int = 3
const MASK: u32 = 0xFF_00
const FLAGS: u8 = 0b1010_0101
const PERMS: u16 = 0o755

effect fn main() {
    let raw = "42"
    let raw = Int.parse(raw)?   // Shadows `raw: Str` with `raw: Int`
    let mut total = raw
    total = total + MAX_RETRIES

    let (mut left, right) = (10, 20)
    left = left + right

    io.println("total={total} left={left} mask={MASK} flags={FLAGS} perms={PERMS}")
    #Ok(())
}
