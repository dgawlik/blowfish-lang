//! ASCII operations on bytes. Non-ASCII bytes never undergo case folding.

pub fn lower(c: u8) -> u8 {
    if c >= 65 and c <= 90 { c + 32 } else { c }
}

pub fn is_digit(c: u8) -> Bool { c >= 48 and c <= 57 }

pub fn is_hex_digit(c: u8) -> Bool {
    let folded = lower(c)
    is_digit(c) or (folded >= 97 and folded <= 102)
}

pub fn is_letter(c: u8) -> Bool {
    let folded = lower(c)
    folded >= 97 and folded <= 122
}

/// Compare UTF-8 strings ignoring only ASCII letter case.
pub fn equal_ignore_case(left: Str, right: Str) -> Bool {
    if left.byte_len() != right.byte_len() { return false }
    let a = left.as_bytes()
    let b = right.as_bytes()
    for i in 0..a.len() {
        if lower(a[i]) != lower(b[i]) { return false }
    }
    true
}

/// First index at or after start, or data.len() when absent.
pub fn find_byte(data: Array[u8], start: usize, byte: u8) -> usize {
    for i in start..data.len() {
        if data[i] == byte { return i }
    }
    data.len()
}

/// Parse unsigned ASCII digits in base 2 through 36, without signs or
/// separators. Return null for invalid input or values above limit.
pub fn parse_uint(data: Array[u8], base: usize, limit: usize) -> usize? {
    if data.len() == 0 or base < 2 or base > 36 { return null }
    let mut value: usize = 0
    for i in 0..data.len() {
        let c = lower(data[i])
        let digit: usize = if is_digit(c) { c - 48 }
            else if is_letter(c) { c - 97 + 10 }
            else { return null }
        // Check before multiplying, even in unchecked release builds.
        if digit >= base or digit > limit or value > (limit - digit) / base { return null }
        value = value * base + digit
    }
    value
}
