//! Pure cross-platform file path helpers written in Blowfish.

fn is_sep(b: u8) -> Bool {
    b == 47 or b == 92
}

fn slice_utf8(bytes: Array[u8], start: usize, end: usize) -> Str {
    if start > end or end > bytes.len() {
        return ""
    }
    match Str.from_utf8(bytes.slice(start..end)) {
        #Ok(text) => text
        _ => ""
    }
}

fn trim_trailing_seps(b: Array[u8]) -> usize {
    let mut end = b.len()
    while end > 1 and is_sep(b[end - 1]) {
        end = end - 1
    }
    end
}

fn last_sep_pos(b: Array[u8], end: usize) -> usize? {
    let mut found: usize? = null
    for i in 0..end {
        if is_sep(b[i]) {
            found = i
        }
    }
    found
}

/// Return `true` when `path` is absolute (Unix `/...` or Windows `C:\...` / `\\...`).
pub fn is_absolute(path: Str) -> Bool {
    let b = path.as_bytes()
    let n = b.len()
    if n == 0 {
        return false
    }
    if is_sep(b[0]) {
        return true
    }
    if n >= 3 and b[1] == 58 and is_sep(b[2]) {
        return true
    }
    false
}

/// Join two path segments with `/`, returning `child` when `child` is absolute.
pub fn join(base: Str, child: Str) -> Str {
    if child.is_empty() {
        return base
    }
    if base.is_empty() or is_absolute(child) {
        return child
    }
    let bb = base.as_bytes()
    if is_sep(bb[bb.len() - 1]) {
        base + child
    } else {
        base + "/" + child
    }
}

/// Return the final component of `path`, or `null` if `path` is empty or root.
pub fn file_name(path: Str) -> Str? {
    let b = path.as_bytes()
    let end = trim_trailing_seps(b)
    if end == 0 {
        return null
    }
    if end == 1 and is_sep(b[0]) {
        return null
    }
    let sep = last_sep_pos(b, end)
    let start: usize = if sep != null { sep + 1 } else { 0 }
    if start >= end {
        return null
    }
    slice_utf8(b, start, end)
}

/// Return the parent directory of `path`, or `null` when there is none.
pub fn parent(path: Str) -> Str? {
    let b = path.as_bytes()
    let end = trim_trailing_seps(b)
    if end == 0 {
        return null
    }
    let sep = last_sep_pos(b, end)
    if sep == null {
        return null
    }
    if sep == 0 {
        return slice_utf8(b, 0, 1)
    }
    slice_utf8(b, 0, sep)
}

/// Return the file extension without the leading `.`, or `null` when absent.
pub fn extension(path: Str) -> Str? {
    let name = file_name(path)
    if name == null {
        return null
    }
    let nb = name.as_bytes()
    let n = nb.len()
    let mut dot: usize? = null
    for i in 0..n {
        if nb[i] == 46 {
            dot = i
        }
    }
    if dot == null or dot == 0 or dot + 1 >= n {
        return null
    }
    slice_utf8(nb, dot + 1, n)
}

/// Return the file name without its final extension, or `null` when absent.
pub fn stem(path: Str) -> Str? {
    let name = file_name(path)
    if name == null {
        return null
    }
    let nb = name.as_bytes()
    let n = nb.len()
    let mut dot: usize? = null
    for i in 0..n {
        if nb[i] == 46 {
            dot = i
        }
    }
    if dot == null or dot == 0 {
        return name
    }
    slice_utf8(nb, 0, dot)
}

/// Return `true` when `path` has extension `ext` (without a leading `.`).
pub fn has_extension(path: Str, ext: Str) -> Bool {
    let actual = extension(path)
    if actual == null {
        false
    } else {
        actual == ext
    }
}
