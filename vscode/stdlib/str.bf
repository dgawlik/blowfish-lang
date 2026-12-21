//! Pure UTF-8 string utilities written in Blowfish.

fn slice_utf8(bytes: Bytes, start: usize, end: usize) -> Str {
    match bytes.slice(start..end) {
        #Ok(view) => match Str.from_utf8(view) {
            #Ok(text) => text
            _ => ""
        }
        _ => ""
    }
}

fn is_ascii_space(b: u8) -> Bool {
    b == 32 or b == 9 or b == 10 or b == 13
}

/// Concatenate `n` copies of `text`.
pub fn repeat(text: Str, n: usize) -> Str {
    if n == 0 or text.is_empty() {
        return ""
    }
    let src = Bytes.from(text)
    let mut out = Bytes.with_capacity(src.len() * n)
    for _ in 0..n {
        out.append(src)
    }
    match Str.from_utf8(out) {
        #Ok(res) => res
        _ => ""
    }
}

/// Join a vector of strings with `sep` placed between adjacent elements.
pub fn join(parts: Vec[Str], sep: Str) -> Str {
    let count = parts.len()
    if count == 0 {
        return ""
    }
    let sep_bytes = Bytes.from(sep)
    let mut out = Bytes.new()
    for i in 0..count {
        if i > 0 {
            out.append(sep_bytes)
        }
        out.append(Bytes.from(parts[i]))
    }
    match Str.from_utf8(out) {
        #Ok(res) => res
        _ => ""
    }
}

/// Return `true` when `text` starts with `prefix`.
pub fn starts_with(text: Str, prefix: Str) -> Bool {
    let tb = Bytes.from(text)
    let pb = Bytes.from(prefix)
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
    let tb = Bytes.from(text)
    let sb = Bytes.from(suffix)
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

/// Return `true` when `text` contains `needle` as a contiguous substring.
pub fn contains(text: Str, needle: Str) -> Bool {
    let tb = Bytes.from(text)
    let nb = Bytes.from(needle)
    let tlen = tb.len()
    let nlen = nb.len()
    if nlen == 0 {
        return true
    }
    if nlen > tlen {
        return false
    }
    let last = tlen - nlen + 1
    for i in 0..last {
        let mut matched = true
        for j in 0..nlen {
            if tb[i + j] != nb[j] {
                matched = false
                break
            }
        }
        if matched {
            return true
        }
    }
    false
}

/// Trim leading and trailing ASCII whitespace (`' '`, `'\t'`, `'\n'`, `'\r'`).
pub fn trim(text: Str) -> Str {
    let b = Bytes.from(text)
    let n = b.len()
    let mut start: usize = 0
    while start < n and is_ascii_space(b[start]) {
        start = start + 1
    }
    let mut end = n
    while end > start and is_ascii_space(b[end - 1]) {
        end = end - 1
    }
    slice_utf8(b, start, end)
}

/// Return `true` if `text` is empty or contains only ASCII whitespace.
pub fn is_blank(text: Str) -> Bool {
    trim(text).is_empty()
}

/// Split `text` into lines (splitting on `'\n'` and stripping a trailing `'\r'`).
pub fn lines(text: Str) -> Vec[Str] {
    let mut out = Vec.new[Str]()
    let b = Bytes.from(text)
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
