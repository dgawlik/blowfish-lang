//! UTF-8 string operations. Public character positions count Unicode scalars.

// Internal slices always start and end at proven UTF-8 boundaries. An
// invalid range is a programming error, not an empty string.
fn view(data: Array[u8], start: usize, end: usize) -> Array[u8] {
    if start > end or end > data.len() {
        panic("invalid string range")
    }
    data.slice(start..end)
}

fn decode(data: Array[u8]) -> Str {
    match Str.from_utf8(data) {
        #Ok(text) => text
        #InvalidUtf8(_) => panic("invalid string boundary")
    }
}

fn slice_utf8(data: Array[u8], start: usize, end: usize) -> Str {
    data.view(start, end).decode()
}

/// Concatenate `n` copies of `text`.
pub fn repeat(text: Str, n: usize) -> Str {
    if n == 0 or text.is_empty() {
        return ""
    }
    let src = text.as_bytes()
    let mut out = Buffer.with_capacity(src.len() * n)
    for _ in 0..n {
        out.extend_from_array(src)
    }
    out.to_array().decode()
}

/// Join a vector of strings with `sep` placed between adjacent elements.
pub fn join(parts: Vec[Str], sep: Str) -> Str {
    let count = parts.len()
    if count == 0 {
        return ""
    }
    let sep_bytes = sep.as_bytes()
    let mut out = Buffer.new()
    for i in 0..count {
        if i > 0 {
            out.extend_from_array(sep_bytes)
        }
        out.extend_from_array(parts[i].as_bytes())
    }
    out.to_array().decode()
}

/// Return `true` when `text` starts with `prefix`.
pub fn starts_with(text: Str, prefix: Str) -> Bool {
    let tb = text.as_bytes()
    let pb = prefix.as_bytes()
    let plen = pb.len()
    if plen > tb.len() {
        return false
    }
    for i in 0..plen {
        if tb[i] != pb[i] {
            return false
        }
    }
    true
}

/// Return `true` when `text` ends with `suffix`.
pub fn ends_with(text: Str, suffix: Str) -> Bool {
    let tb = text.as_bytes()
    let sb = suffix.as_bytes()
    let slen = sb.len()
    let tlen = tb.len()
    if slen > tlen {
        return false
    }
    let base = tlen - slen
    for i in 0..slen {
        if tb[base + i] != sb[i] {
            return false
        }
    }
    true
}

/// A literal search pattern. Both characters and strings match exactly,
/// without normalization or case folding.
pub interface Pattern {
    fn pattern_text(self) -> Str
}

impl Pattern for Str {
    fn pattern_text(self) -> Str { self }
}

impl Pattern for Char {
    fn pattern_text(self) -> Str { self.to_str() }
}

// A complete UTF-8 pattern can only match at character boundaries. Work
// directly on the shared buffers, translating positions only for find/rfind.
// The cursor counts bytes consumed from the chosen end of the string.
type Search = { text: Str, data: Array[u8], needle: Array[u8], back: Bool, prefix: Vec[usize], cursor: usize }

fn scan_byte(data: Array[u8], i: usize, back: Bool) -> u8 {
    if back { data[data.len() - 1 - i] } else { data[i] }
}

// KMP prefix lengths let us resume after a partial match without rescanning
// the input. Reverse both scans for rightmost, non-overlapping matches.
fn search(text: Str, pattern: Str, back: Bool) -> Search {
    let needle = pattern.as_bytes()
    let mut prefix = Vec.new[usize]()
    if needle.len() > 1 and needle.len() <= text.byte_len() {
        prefix.push(0)
        let mut matched: usize = 0
        for i in 1..needle.len() {
            let b = needle.scan_byte(i, back)
            while matched > 0 and b != needle.scan_byte(matched, back) {
                matched = prefix[matched - 1]
            }
            if b == needle.scan_byte(matched, back) { matched = matched + 1 }
            prefix.push(matched)
        }
    }
    Search { text: text, data: text.as_bytes(), needle: needle, back: back, prefix: prefix, cursor: 0 }
}

fn next_match(mut scan: Search) -> usize? {
    let n = scan.data.len()
    let width = scan.needle.len()
    let mut i = scan.cursor
    if width == 0 {
        // Include both ends exactly once, even for an empty string.
        while i <= n {
            let pos = if scan.back { n - i } else { i }
            i = i + 1
            if scan.text.is_char_boundary(pos) {
                scan.cursor = i
                return pos
            }
        }
        return null
    }
    if width > n - i { return null }
    let mut matched: usize = 0
    while i < n {
        let b = scan.data.scan_byte(i, scan.back)
        while matched > 0 and b != scan.needle.scan_byte(matched, scan.back) {
            matched = scan.prefix[matched - 1]
        }
        if b == scan.needle.scan_byte(matched, scan.back) { matched = matched + 1 }
        i = i + 1
        if matched == width {
            scan.cursor = i
            return if scan.back { n - i } else { i - width }
        }
    }
    scan.cursor = n
    null
}

fn locate(text: Str, pattern: Str, back: Bool) -> usize? {
    let mut scan = text.search(pattern, back)
    let at = scan.next_match()
    if at == null { return null }
    let mut index: usize = 0
    for (offset, _) in text.char_indices() {
        if offset == at { break }
        index = index + 1
    }
    index
}

/// First matching character index, or null when absent.
pub fn find[P: Pattern](text: Str, pattern: P) -> usize? {
    text.locate(pattern.pattern_text(), false)
}

/// Last matching character index, including overlapping candidates.
pub fn rfind[P: Pattern](text: Str, pattern: P) -> usize? {
    text.locate(pattern.pattern_text(), true)
}

/// Test whether a literal substring occurs in the text.
pub fn contains(text: Str, needle: Str) -> Bool {
    let mut scan = text.search(needle, false)
    scan.next_match() != null
}

/// Collect non-overlapping matches in left-to-right order.
pub fn matches[P: Pattern](text: Str, pattern: P) -> Vec[Str] {
    let needle = pattern.pattern_text()
    let mut scan = text.search(needle, false)
    let mut out = Vec.new[Str]()
    while scan.next_match() != null { out.push(needle) }
    out
}

fn split_parts(text: Str, sep: Str, back: Bool) -> Vec[Str] {
    let mut scan = text.search(sep, back)
    let mut edge: usize = if back { text.byte_len() } else { 0 }
    let mut parts = Vec.new[Str]()
    loop {
        let at = scan.next_match()
        if at == null { break }
        let after = at + sep.byte_len()
        if back {
            parts.push(scan.data.slice_utf8(after, edge))
            edge = at
        } else {
            parts.push(scan.data.slice_utf8(edge, at))
            edge = after
        }
    }
    let last = if back { scan.data.slice_utf8(0, edge) }
        else { scan.data.slice_utf8(edge, text.byte_len()) }
    parts.push(last)
    parts
}

/// Split from the left, preserving leading, trailing and adjacent empty fields.
pub fn split[P: Pattern](text: Str, separator: P) -> Vec[Str] {
    text.split_parts(separator.pattern_text(), false)
}

/// Split from the right and return the rightmost field first.
pub fn rsplit[P: Pattern](text: Str, separator: P) -> Vec[Str] {
    text.split_parts(separator.pattern_text(), true)
}

/// Return the portions before and after the first separator, or null.
pub fn split_once[P: Pattern](text: Str, separator: P) -> (Str, Str)? {
    let sep = separator.pattern_text()
    let mut scan = text.search(sep, false)
    let at = scan.next_match()
    if at == null { return null }
    let before = scan.data.slice_utf8(0, at)
    let after = scan.data.slice_utf8(at + sep.byte_len(), text.byte_len())
    (before, after)
}

/// Replace up to limit non-overlapping matches, starting at the left.
pub fn replacen[P: Pattern](text: Str, pattern: P, replacement: Str, limit: usize) -> Str {
    if limit == 0 { return text }
    let needle = pattern.pattern_text()
    let mut scan = text.search(needle, false)
    let insert = replacement.as_bytes()
    let mut out = Buffer.new()
    let mut start: usize = 0
    let mut count: usize = 0
    while count < limit {
        let at = scan.next_match()
        if at == null { break }
        out.extend_from_array(scan.data.view(start, at))
        out.extend_from_array(insert)
        start = at + needle.byte_len()
        count = count + 1
    }
    if count == 0 { return text }
    out.extend_from_array(scan.data.view(start, text.byte_len()))
    out.to_array().decode()
}

/// Replace all non-overlapping matches. An empty pattern inserts at every boundary.
pub fn replace[P: Pattern](text: Str, pattern: P, replacement: Str) -> Str {
    text.replacen(pattern, replacement, text.byte_len() + 1)
}

/// Remove one matching prefix. A missing prefix returns null.
pub fn strip_prefix[P: Pattern](text: Str, pattern: P) -> Str? {
    let prefix = pattern.pattern_text()
    if not text.starts_with(prefix) { return null }
    text.as_bytes().slice_utf8(prefix.byte_len(), text.byte_len())
}

/// Remove one matching suffix. A missing suffix returns null.
pub fn strip_suffix[P: Pattern](text: Str, pattern: P) -> Str? {
    let suffix = pattern.pattern_text()
    if not text.ends_with(suffix) { return null }
    text.as_bytes().slice_utf8(0, text.byte_len() - suffix.byte_len())
}

/// Select characters from start (inclusive) to end (exclusive).
pub fn substring(text: Str, start: usize, end: usize) -> [#Ok(Str) | #OutOfBounds] {
    text.slice(start..end)
}

/// Split on runs of Unicode whitespace, skipping empty fields.
pub fn split_whitespace(text: Str) -> Vec[Str] {
    let data = text.as_bytes()
    let mut parts = Vec.new[Str]()
    let mut start: usize? = null
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if start != null {
                parts.push(data.slice_utf8(start, i))
                start = null
            }
        } else if start == null { start = i }
    }
    if start != null { parts.push(data.slice_utf8(start, data.len())) }
    parts
}

/// Remove leading Unicode whitespace.
pub fn trim_start(text: Str) -> Str {
    for (i, c) in text.char_indices() {
        if not c.is_whitespace() {
            if i == 0 { return text }
            return text.as_bytes().slice_utf8(i, text.byte_len())
        }
    }
    ""
}

/// Remove trailing Unicode whitespace.
pub fn trim_end(text: Str) -> Str {
    let mut trailing: usize? = null
    for (i, c) in text.char_indices() {
        if not c.is_whitespace() { trailing = null }
        else if trailing == null { trailing = i }
    }
    if trailing == null { return text }
    text.as_bytes().slice_utf8(0, trailing)
}

/// Remove leading and trailing Unicode whitespace.
pub fn trim(text: Str) -> Str { text.trim_start().trim_end() }

/// Test whether the string is empty or entirely Unicode whitespace.
pub fn is_blank(text: Str) -> Bool {
    for c in text {
        if not c.is_whitespace() { return false }
    }
    true
}

/// Split `text` into lines (splitting on `'\n'` and stripping a trailing `'\r'`).
pub fn lines(text: Str) -> Vec[Str] {
    let mut out = Vec.new[Str]()
    let b = text.as_bytes()
    let n = b.len()
    if n == 0 {
        return out
    }
    let mut start: usize = 0
    for i in 0..n {
        if b[i] == 10 {
            let mut end = i
            if end > start and b[end - 1] == 13 {
                end = end - 1
            }
            out.push(slice_utf8(b, start, end))
            start = i + 1
        }
    }
    if start < n {
        let mut end = n
        if end > start and b[end - 1] == 13 {
            end = end - 1
        }
        out.push(slice_utf8(b, start, end))
    }
    out
}

/// Pad `text` on the left with `pad` until its character count is at least `width`.
pub fn pad_left(text: Str, width: usize, pad: Str) -> Str {
    let size = text.len()
    if size >= width or pad.is_empty() {
        return text
    }
    let missing = width - size
    let count = 1 + (missing - 1) / pad.len()
    repeat(pad, count) + text
}

/// Pad `text` on the right with `pad` until its character count is at least `width`.
pub fn pad_right(text: Str, width: usize, pad: Str) -> Str {
    let size = text.len()
    if size >= width or pad.is_empty() {
        return text
    }
    let missing = width - size
    let count = 1 + (missing - 1) / pad.len()
    text + repeat(pad, count)
}
