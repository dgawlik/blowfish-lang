use std::{str, testing}

fn test_scalar_access() {
    let s = "A\0é日🙂\u{10ffff}"
    testing.assert_eq(s.len(), 6)?
    testing.assert_eq(s.byte_len(), 15)?
    let c: Char = s[2]
    testing.assert_eq(c, 'é')?
    testing.assert_eq(s.get(1) ?? '!', '\0')?
    testing.assert_eq(s.get(5) ?? '!', '\u{10ffff}')?
    testing.assert_eq(s.get(6), null)?
    testing.assert_eq("".get(0), null)?
    testing.assert_eq("e\u{301}".len(), 2)?
    testing.assert_eq("é".len(), 1)?
    testing.assert_eq(str.pad_left("é", 2, "🙂"), "🙂é")?
    testing.assert_eq(str.pad_right("日", 3, "ü"), "日üü")?
    #Ok(())
}

fn test_scalar_slice() {
    let s = "Aé" + "日🙂"
    testing.assert_eq(s.slice(..)?, s)?
    testing.assert_eq(s.slice(1..)?, "é日🙂")?
    testing.assert_eq(s.slice(..2)?, "Aé")?
    testing.assert_eq(s.slice(..=2)?, "Aé日")?
    testing.assert_eq(s.slice(1..3)?, "é日")?
    testing.assert_eq(s.slice(2..=3)?, "日🙂")?
    testing.assert_eq(s.slice(4..4)?, "")?
    testing.assert_eq("".slice(..)?, "")?
    if let #Ok(_) = s.slice(3..1) { return testing.fail("reversed range") }
    if let #Ok(_) = s.slice(..=4) { return testing.fail("inclusive end") }
    if let #Ok(_) = s.slice(5..) { return testing.fail("invalid start") }
    let max: usize = 18446744073709551615
    if let #Ok(_) = s.slice(..=max) { return testing.fail("overflow") }
    testing.assert_eq(s.get(max), null)?
    #Ok(())
}

fn test_scalar_iteration() {
    let mut s = "aé日🙂"
    let mut it = s.iter()
    let mut rebuilt = ""
    for c in s {
        s = ""
        rebuilt = rebuilt + c.to_str()
    }
    testing.assert_eq(rebuilt, "aé日🙂")?
    let letters = rebuilt.chars().map(fn(c) { c.to_str() })
    testing.assert_eq(str.join(letters, "|"), "a|é|日|🙂")?
    for expected in rebuilt.chars() {
        match it.next() {
            #Next(c) => testing.assert_eq(c, expected)?
            #Done => { return testing.fail("early end") }
        }
    }
    if let #Next(_) = it.next() { return testing.fail("extra character") }
    for _ in "" { return testing.fail("empty iterator") }
    #Ok(())
}

fn test_long_unicode_iteration() {
    let s = str.repeat("aé日🙂", 25000)
    let mut count: usize = 0
    for c in s {
        if c == '🙂' { count = count + 1 }
    }
    testing.assert_eq(count, 25000)?
    testing.assert_eq(s.len(), 100000)?
    testing.assert_eq(s.byte_len(), 250000)?
    #Ok(())
}

effect fn test_scalar_index_bounds() {
    testing.expect_exit(101, effect fn() {
        let _ = "🙂"[1]
    })?
    #Ok(())
}
