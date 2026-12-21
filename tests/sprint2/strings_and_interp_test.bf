//! Sprint 2 Strings, Mode-Stack Interpolation, UTF-8, Ordering, Parsing & Universal `to_str`.

use std::testing

fn test_string_interpolation_nesting_and_escapes() {
    let a = 10
    let b = 32
    let nested = "outer { "inner {a + b}" } end"
    testing.assert_eq(nested, "outer inner 42 end")?

    // Nested block expression inside interpolation (`{{ ... }}`)
    let with_block = "val={{ let t = a * 2; t + b }}"
    testing.assert_eq(with_block, "val=52")?

    // Escaped `\{` and bare literal `}`
    let escaped = "literal \{brace} and bare } ok"
    testing.assert_eq(escaped, "literal " + "\{" + "brace} and bare } ok")?

    // Unicode escapes & multi-byte UTF-8 byte length
    let heart = "\u{2764}"
    testing.assert_eq(heart.len(), 1)?
    testing.assert_eq(heart.byte_len(), 3)?
    let greeting = "hi {heart}!"
    testing.assert_eq(greeting.len(), 5)?
    testing.assert_eq(greeting.byte_len(), 7)?
    testing.assert(not greeting.is_empty())?
    testing.assert("".is_empty())?
    #Ok(())
}

fn test_string_concat_ordering_and_hashing() {
    let s1 = "alpha" + "-" + "beta"
    testing.assert_eq(s1, "alpha-beta")?
    testing.assert_ne(s1, "alpha-gamma")?

    testing.assert("abc" < "abd")?
    testing.assert("abc" <= "abc")?
    testing.assert("abd" > "abc")?
    testing.assert("abd" >= "abd")?
    testing.assert(not ("abc" > "abd"))?

    // Hash determinism for equal strings from different allocations (rodata vs heap)
    let heap_s = "alpha" + "-beta"
    testing.assert_eq(s1.hash(), heap_s.hash())?
    testing.assert_eq(s1.hash(), "alpha-beta".hash())?
    #Ok(())
}

fn test_str_from_utf8_and_int_parse() {
    let valid_bytes = b"hello \xE2\x9D\xA4"
    let decoded = Str.from_utf8(valid_bytes)?
    testing.assert_eq(decoded, "hello \u{2764}")?

    // Invalid UTF-8 at byte offset 3
    let bad_bytes = b"abc\xFFdef"
    let err_idx = match Str.from_utf8(bad_bytes) {
        #Ok(_) => 999,
        #InvalidUtf8(idx) => idx,
    }
    testing.assert_eq(err_idx, 3)?

    let parsed = Int.parse("-12345")?
    testing.assert_eq(parsed, -12345)?

    let bad_parse = match Int.parse("not_a_num") {
        #Ok(_) => "ok",
        #InvalidInt(raw) => raw,
    }
    testing.assert_eq(bad_parse, "not_a_num")?
    #Ok(())
}

fn test_universal_to_str() {
    testing.assert_eq(42.to_str(), "42")?
    testing.assert_eq(true.to_str(), "true")?
    testing.assert_eq('Z'.to_str(), "Z")?
    testing.assert_eq("hi".to_str(), "hi")?

    let mut v = Vec.new[Int]()
    v.push(1)
    v.push(2)
    v.push(3)
    testing.assert_eq(v.to_str(), "[1, 2, 3]")?

    let maybe_null: Int? = null
    let maybe_some: Int? = 7
    testing.assert_eq(maybe_null.to_str(), "null")?
    testing.assert_eq(maybe_some.to_str(), "7")?

    // Interpolating composite types directly via universal to_str
    let interp = "v={v} n={maybe_null} s={maybe_some}"
    testing.assert_eq(interp, "v=[1, 2, 3] n=null s=7")?
    #Ok(())
}
