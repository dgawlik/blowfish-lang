use std::{str, testing}
use std::str::{split, split_once, rsplit, split_whitespace, find, rfind, matches,
               replace, replacen, strip_prefix, strip_suffix, trim_start, trim_end, substring}

fn test_string_search() {
    let s = "é🙂日a🙂"
    testing.assert_eq(s.find("🙂日") ?? 99, 1)?
    testing.assert_eq(s.rfind('🙂') ?? 99, 4)?
    testing.assert_eq(s.find("a🙂") ?? 99, 3)?
    testing.assert_eq(s.find("é") ?? 99, 0)?
    testing.assert_eq(s.find("éé"), null)?
    testing.assert_eq(s.rfind("missing"), null)?
    testing.assert_eq("a\0b".find('\0') ?? 99, 1)?
    testing.assert_eq(s.find("") ?? 99, 0)?
    testing.assert_eq(s.rfind("") ?? 99, s.len())?
    testing.assert_eq("aaa".rfind("aa") ?? 99, 1)?
    testing.assert_eq("ababa".matches("aba").len(), 1)?
    testing.assert_eq("ababa".matches("bb").len(), 0)?
    testing.assert_eq(str.join(s.matches('🙂'), "|"), "🙂|🙂")?
    testing.assert_eq(s.matches("").len(), s.len() + 1)?
    testing.assert_eq("".matches("").len(), 1)?
    testing.assert_eq("".find("longer"), null)?
    #Ok(())
}

fn test_string_fields() {
    let s = ",é,,日,"
    testing.assert_eq(str.join(s.split(','), "|"), "|é||日|")?
    testing.assert_eq(str.join(s.rsplit(","), "|"), "|日||é|")?
    testing.assert_eq(str.join("ababa".split("aba"), "|"), "|ba")?
    testing.assert_eq(str.join("ababa".rsplit("aba"), "|"), "|ab")?
    testing.assert_eq(str.join("é🙂".split(""), "|"), "|é|🙂|")?
    testing.assert_eq(str.join("é🙂".rsplit(""), "|"), "|🙂|é|")?
    testing.assert_eq("".split("").len(), 2)?
    testing.assert_eq("".split(",").len(), 1)?
    testing.assert_eq("a".rsplit("aa")[0], "a")?
    testing.assert_eq("é::日::x".split_once("::") ?? ("?", "?"), ("é", "日::x"))?
    testing.assert_eq("".split_once("") ?? ("?", "?"), ("", ""))?
    testing.assert_eq("abc".split_once(':'), null)?
    #Ok(())
}

fn test_string_replacements_and_affixes() {
    testing.assert_eq("éé🙂é".replace('é', "XYZ"), "XYZXYZ🙂XYZ")?
    testing.assert_eq("aaaaa".replace("aa", "b"), "bba")?
    testing.assert_eq("aaaaa".replacen("aa", "b", 1), "baaa")?
    testing.assert_eq("é🙂".replace("", "|"), "|é|🙂|")?
    testing.assert_eq("é🙂".replacen("", "|", 2), "|é|🙂")?
    testing.assert_eq("é🙂".replacen("", "|", 0), "é🙂")?
    testing.assert_eq("".replace("", "ok"), "ok")?
    testing.assert_eq("ab".replace("ab", ""), "")?
    testing.assert_eq("abc".replace("x", "y"), "abc")?
    testing.assert_eq("🙂🙂!".strip_prefix('🙂') ?? "?", "🙂!")?
    testing.assert_eq("abcé".strip_suffix("cé") ?? "?", "ab")?
    testing.assert_eq("abc".strip_prefix("abc") ?? "?", "")?
    testing.assert_eq("abc".strip_suffix("") ?? "?", "abc")?
    testing.assert_eq("abc".strip_prefix("x"), null)?
    testing.assert_eq("abc".strip_suffix("abcd"), null)?
    testing.assert_eq("é🙂!".substring(1, 2)?, "🙂")?
    if let #Ok(_) = "🙂".substring(0, 2) { return testing.fail("bad substring") }
    #Ok(())
}

fn test_string_unicode() {
    let s = "\u{a0}\t  café\u{2003}日  \n"
    testing.assert_eq(str.join(s.split_whitespace(), "/"), "café/日")?
    testing.assert_eq("\u{2003}\r\n".split_whitespace().len(), 0)?
    testing.assert_eq("".split_whitespace().len(), 0)?
    testing.assert_eq(s.trim_start(), "café\u{2003}日  \n")?
    testing.assert_eq(s.trim_end(), "\u{a0}\t  café\u{2003}日")?
    testing.assert_eq(str.trim(s), "café\u{2003}日")?
    testing.assert(str.is_blank("\u{a0}\u{3000}"))?
    testing.assert(not '\u{200b}'.is_whitespace())?
    testing.assert_eq("Straße".to_uppercase(), "STRASSE")?
    testing.assert_eq("ΟΣ".to_lowercase(), "ος")?
    testing.assert_eq("İ".to_lowercase(), "i\u{307}")?
    testing.assert_eq("".to_uppercase(), "")?
    #Ok(())
}

fn test_string_iterators() {
    let text = "aé日🙂" + "\0"
    testing.assert_eq(text.char_count(), 5)?
    let positions: [usize; 5] = [0, 1, 3, 6, 10]
    let mut count: usize = 0
    for (offset, ch) in text.char_indices() {
        testing.assert_eq(offset, positions[count])?
        testing.assert_eq(ch, text[count])?
        testing.assert(text.is_char_boundary(offset))?
        count = count + 1
    }
    testing.assert_eq(count, 5)?
    testing.assert(text.is_char_boundary(text.byte_len()))?
    testing.assert("".is_char_boundary(0))?
    testing.assert(not text.is_char_boundary(2))?
    testing.assert(not text.is_char_boundary(7))?
    testing.assert(not text.is_char_boundary(18446744073709551615))?
    let mut copy = Buffer.new()
    for b in text.bytes() { copy.push(b) }
    testing.assert_eq(copy.to_array(), text.as_bytes())?
    let mut it = text.char_indices()
    if let #Next((i, c)) = it.next() {
        testing.assert_eq(i, 0)?
        testing.assert_eq(c, 'a')?
    } else { return testing.fail("missing first character") }
    #Ok(())
}

fn test_string_parsing() {
    testing.assert_eq("-42".parse[Int]()?, -42)?
    testing.assert_eq("1.25e2".parse[Float]()?, 125.0)?
    if let #InvalidInt(s) = "9223372036854775808".parse[Int]() {
        testing.assert_eq(s, "9223372036854775808")?
    } else { return testing.fail("accepted overflowing integer") }
    if let #InvalidFloat(s) = "NaN".parse[Float]() {
        testing.assert_eq(s, "NaN")?
    } else { return testing.fail("accepted NaN") }
    #Ok(())
}

fn test_string_search_stress() {
    // Repeated partial matches force a naive substring search to rescan
    // thousands of identical characters for each possible start.
    let text = str.repeat("é", 50000) + "!"
    let needle = str.repeat("é", 4096) + "!"
    testing.assert_eq(text.find(needle) ?? 0, 45904)?
    testing.assert_eq(text.rfind("!" + needle), null)?
    let many = str.repeat("日🙂", 10000)
    testing.assert_eq(many.replace("🙂", ""), str.repeat("日", 10000))?
    testing.assert_eq(str.join(many.split("🙂"), "🙂"), many)?
    testing.assert_eq(many.matches("日").len(), 10000)?
    #Ok(())
}
