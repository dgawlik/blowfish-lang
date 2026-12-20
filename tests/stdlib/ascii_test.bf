use std::{ascii, testing}

fn test_ascii_bounds() {
    testing.assert(ascii.equal_ignore_case("ÄBc", "ÄbC"))?
    testing.assert(not ascii.equal_ignore_case("Ä", "ä"))?
    testing.assert_eq(ascii.find_byte(b"aba", 1, 97), 2)?
    testing.assert_eq(ascii.find_byte(b"abc", 9, 97), 3)?
    testing.assert_eq(ascii.parse_uint(b"00", 10, 0) ?? 1, 0)?
    testing.assert_eq(ascii.parse_uint(b"ff", 16, 255) ?? 0, 255)?
    testing.assert_eq(ascii.parse_uint(b"Z", 36, 35) ?? 0, 35)?
    testing.assert_eq(ascii.parse_uint(b"1", 1, 10), null)?
    testing.assert_eq(ascii.parse_uint(b"1", 37, 10), null)?
    testing.assert_eq(ascii.parse_uint(b"1", 10, 0), null)?
    for data in [b"", b"+0", b" 1", b"1 ", b"1a", b"256", b"999999999999999999999"] {
        testing.assert_eq(ascii.parse_uint(data, 10, 255), null)?
    }
    #Ok(())
}
