//! RFC 8259 JSON parser, serializer, and value helpers written in pure Blowfish.

/// Dynamically typed JSON value.
pub type Json = [#Null | #Bool(Bool) | #Int(Int) | #Float(f64) | #Str(Str) | #Array(Vec[Json]) | #Object(Vec[(Str, Json)])]

const MAX_DEPTH: usize = 128

// -----------------------------------------------------------------------------
// Value Constructors
// -----------------------------------------------------------------------------

/// Construct a JSON `null` value.
pub fn null_val() -> Json {
    Json(#Null)
}

/// Construct a JSON boolean value.
pub fn bool_val(b: Bool) -> Json {
    Json(#Bool(b))
}

/// Construct a JSON integer value.
pub fn int_val(n: Int) -> Json {
    Json(#Int(n))
}

/// Construct a JSON floating-point value.
pub fn float_val(x: f64) -> Json {
    Json(#Float(x))
}

/// Construct a JSON string value.
pub fn str_val(s: Str) -> Json {
    Json(#Str(s))
}

/// Construct a JSON array value from a vector of elements.
pub fn array_val(items: Vec[Json]) -> Json {
    Json(#Array(items))
}

/// Construct a JSON object value from ordered `(key, value)` pairs.
pub fn object_val(entries: Vec[(Str, Json)]) -> Json {
    Json(#Object(entries))
}

/// Construct an empty JSON array (`[]`).
pub fn empty_array() -> Json {
    Json(#Array(Vec.new[Json]()))
}

/// Construct an empty JSON object (`{}`).
pub fn empty_object() -> Json {
    Json(#Object(Vec.new[(Str, Json)]()))
}

// -----------------------------------------------------------------------------
// Value Accessors & Mutators
// -----------------------------------------------------------------------------

/// Return `true` when `val` is JSON `null`.
pub fn is_null(val: Json) -> Bool {
    match val {
        Json(#Null) => true
        _ => false
    }
}

/// Extract a `Bool` if `val` is a JSON boolean, otherwise `null`.
pub fn as_bool(val: Json) -> Bool? {
    match val {
        Json(#Bool(b)) => b
        _ => null
    }
}

/// Extract an `Int` if `val` is a JSON integer, otherwise `null`.
pub fn as_int(val: Json) -> Int? {
    match val {
        Json(#Int(n)) => n
        _ => null
    }
}

/// Extract an `f64` if `val` is a JSON float or integer, otherwise `null`.
pub fn as_float(val: Json) -> f64? {
    match val {
        Json(#Float(x)) => x
        Json(#Int(n)) => n.trunc_to_f64()
        _ => null
    }
}

/// Extract a `Str` if `val` is a JSON string, otherwise `null`.
pub fn as_str(val: Json) -> Str? {
    match val {
        Json(#Str(s)) => s
        _ => null
    }
}

/// Extract the element vector if `val` is a JSON array, otherwise `null`.
pub fn as_array(val: Json) -> Vec[Json]? {
    match val {
        Json(#Array(items)) => items
        _ => null
    }
}

/// Extract the ordered `(key, value)` entries if `val` is a JSON object, otherwise `null`.
pub fn as_object(val: Json) -> Vec[(Str, Json)]? {
    match val {
        Json(#Object(entries)) => entries
        _ => null
    }
}

/// Look up `key` in a JSON object, returning `null` if absent or if `val` is not an object.
pub fn get(val: Json, key: Str) -> Json? {
    match val {
        Json(#Object(entries)) => {
            for (k, v) in entries {
                if k == key {
                    return v
                }
            }
            null
        }
        _ => null
    }
}

/// Look up element `index` in a JSON array, returning `null` if out of bounds or not an array.
pub fn get_index(val: Json, index: usize) -> Json? {
    match val {
        Json(#Array(items)) => items.get(index)
        _ => null
    }
}

/// Return the number of elements in a JSON array or entries in a JSON object (`0` otherwise).
pub fn len(val: Json) -> usize {
    match val {
        Json(#Array(items)) => items.len()
        Json(#Object(entries)) => entries.len()
        _ => 0
    }
}

/// Return the ordered keys of a JSON object (empty vector for non-objects).
pub fn keys(val: Json) -> Vec[Str] {
    let mut out = Vec.new[Str]()
    match val {
        Json(#Object(entries)) => {
            for (k, _) in entries {
                out.push(k)
            }
        }
        _ => {}
    }
    out
}

/// Return `true` when `val` is a JSON object containing `key`.
pub fn has_key(val: Json, key: Str) -> Bool {
    get(val, key) != null
}

/// Insert or overwrite `key` in a JSON object, returning `true` on success or `false` if `obj` is not an object.
pub fn set(mut obj: Json, key: Str, value: Json) -> Bool {
    match obj {
        Json(#Object(entries)) => {
            let mut next = entries
            let n = next.len()
            let mut updated = false
            for i in 0..n {
                let (k, _) = next[i]
                if k == key {
                    next[i] = (key, value)
                    updated = true
                    break
                }
            }
            if not updated {
                next.push((key, value))
            }
            obj = Json(#Object(next))
            true
        }
        _ => false
    }
}

/// Append `value` to a JSON array, returning `true` on success or `false` if `arr` is not an array.
pub fn push(mut arr: Json, value: Json) -> Bool {
    match arr {
        Json(#Array(items)) => {
            let mut next = items
            next.push(value)
            arr = Json(#Array(next))
            true
        }
        _ => false
    }
}

// -----------------------------------------------------------------------------
// RFC 8259 Parser
// -----------------------------------------------------------------------------

fn is_ws(b: u8) -> Bool {
    b == 32 or b == 9 or b == 10 or b == 13
}

fn is_digit(b: u8) -> Bool {
    b >= 48 and b <= 57
}

fn skip_ws(src: Bytes, mut pos: usize) {
    let n = src.len()
    while pos < n and is_ws(src[pos]) {
        pos = pos + 1
    }
}

fn hex_val(b: u8) -> u32? {
    if b >= 48 and b <= 57 {
        let d: u32 = b - 48
        return d
    }
    if b >= 65 and b <= 70 {
        let d: u32 = b - 55
        return d
    }
    if b >= 97 and b <= 102 {
        let d: u32 = b - 87
        return d
    }
    null
}

fn parse_hex4(src: Bytes, mut pos: usize) -> [#Ok(u32) | #JsonError(Str)] {
    if pos + 4 > src.len() {
        return #JsonError("incomplete \\uXXXX escape at byte " + pos.to_str())
    }
    let mut acc: u32 = 0
    for _ in 0..4 {
        let hv = hex_val(src[pos])
        if hv == null {
            return #JsonError("invalid hex digit in \\uXXXX escape at byte " + pos.to_str())
        }
        acc = acc * 16 + hv
        pos = pos + 1
    }
    #Ok(acc)
}

fn push_utf8(mut out: Bytes, cp: u32) {
    if cp <= 127 {
        out.push(cp.trunc_to_u8())
    } else if cp <= 2047 {
        out.push((192 + (cp / 64)).trunc_to_u8())
        out.push((128 + (cp % 64)).trunc_to_u8())
    } else if cp <= 65535 {
        out.push((224 + (cp / 4096)).trunc_to_u8())
        out.push((128 + ((cp / 64) % 64)).trunc_to_u8())
        out.push((128 + (cp % 64)).trunc_to_u8())
    } else {
        out.push((240 + (cp / 262144)).trunc_to_u8())
        out.push((128 + ((cp / 4096) % 64)).trunc_to_u8())
        out.push((128 + ((cp / 64) % 64)).trunc_to_u8())
        out.push((128 + (cp % 64)).trunc_to_u8())
    }
}

fn slice_str(src: Bytes, start: usize, end: usize) -> [#Ok(Str) | #JsonError(Str)] {
    match src.slice(start..end) {
        #Ok(view) => match Str.from_utf8(view) {
            #Ok(s) => #Ok(s)
            _ => #JsonError("invalid UTF-8 at byte " + start.to_str())
        }
        _ => #JsonError("slice out of bounds at byte " + start.to_str())
    }
}

fn parse_string(src: Bytes, mut pos: usize) -> [#Ok(Str) | #JsonError(Str)] {
    let n = src.len()
    if pos >= n or src[pos] != 34 {
        return #JsonError("expected '\"' at byte " + pos.to_str())
    }
    pos = pos + 1
    let start = pos
    let mut has_escape = false
    let mut scan = pos
    while scan < n {
        let b = src[scan]
        if b == 34 {
            if not has_escape {
                pos = scan + 1
                return slice_str(src, start, scan)
            }
            break
        }
        if b == 92 {
            has_escape = true
            break
        }
        if b < 32 {
            return #JsonError("unescaped control character in string at byte " + scan.to_str())
        }
        scan = scan + 1
    }

    let mut out = Bytes.new()
    if scan > start {
        match src.slice(start..scan) {
            #Ok(prefix) => out.append(prefix)
            _ => {}
        }
    }
    pos = scan

    while pos < n {
        let b = src[pos]
        if b == 34 {
            pos = pos + 1
            return match Str.from_utf8(out) {
                #Ok(s) => #Ok(s)
                _ => #JsonError("invalid UTF-8 string ending at byte " + pos.to_str())
            }
        }
        if b < 32 {
            return #JsonError("unescaped control character in string at byte " + pos.to_str())
        }
        if b != 92 {
            out.push(b)
            pos = pos + 1
        } else {
            pos = pos + 1
            if pos >= n {
                return #JsonError("unterminated escape sequence at end of input")
            }
            let esc = src[pos]
            pos = pos + 1
            match esc {
                34 => out.push(34)
                92 => out.push(92)
                47 => out.push(47)
                98 => out.push(8)
                102 => out.push(12)
                110 => out.push(10)
                114 => out.push(13)
                116 => out.push(9)
                117 => {
                    let code = parse_hex4(src, mut pos)?
                    if code >= 55296 and code <= 56319 {
                        // High UTF-16 surrogate: must be followed by \uXXXX low surrogate.
                        if pos + 2 > n or src[pos] != 92 or src[pos + 1] != 117 {
                            return #JsonError("unpaired high surrogate at byte " + pos.to_str())
                        }
                        pos = pos + 2
                        let low = parse_hex4(src, mut pos)?
                        if low < 56320 or low > 57343 {
                            return #JsonError("invalid low surrogate at byte " + pos.to_str())
                        }
                        let combined: u32 = 65536 + (code - 55296) * 1024 + (low - 56320)
                        push_utf8(mut out, combined)
                    } else if code >= 56320 and code <= 57343 {
                        return #JsonError("unexpected low surrogate at byte " + pos.to_str())
                    } else {
                        push_utf8(mut out, code)
                    }
                }
                _ => return #JsonError("invalid escape character at byte " + (pos - 1).to_str())
            }
        }
    }
    #JsonError("unterminated string starting at byte " + (start - 1).to_str())
}

fn pow10_pos(exp: Int) -> f64 {
    let mut res: f64 = 1.0
    let mut base: f64 = 10.0
    let mut e = exp
    while e > 0 {
        if (e % 2) == 1 {
            res = res * base
        }
        e = e / 2
        if e > 0 {
            base = base * base
        }
    }
    res
}

fn scale_pow10(val: f64, exp: Int) -> f64 {
    if val == 0.0 or exp == 0 {
        return val
    }
    if exp > 0 {
        if exp > 308 {
            return val * pow10_pos(308) * pow10_pos(exp - 308)
        }
        val * pow10_pos(exp)
    } else {
        let neg_exp = 0 - exp
        if neg_exp > 308 {
            let step = neg_exp - 308
            let scaled = val / pow10_pos(308)
            if step > 308 {
                return 0.0
            }
            return scaled / pow10_pos(step)
        }
        val / pow10_pos(neg_exp)
    }
}

fn parse_number(src: Bytes, mut pos: usize) -> [#Ok(Json) | #JsonError(Str)] {
    let n = src.len()
    let start = pos
    let mut neg = false
    if pos < n and src[pos] == 45 {
        neg = true
        pos = pos + 1
    }
    if pos >= n or not is_digit(src[pos]) {
        return #JsonError("invalid number at byte " + start.to_str())
    }
    let mut mantissa: f64 = 0.0
    if src[pos] == 48 {
        pos = pos + 1
        if pos < n and is_digit(src[pos]) {
            return #JsonError("leading zeros are not allowed in JSON numbers at byte " + start.to_str())
        }
    } else {
        while pos < n and is_digit(src[pos]) {
            let d: f64 = src[pos] - 48
            mantissa = mantissa * 10.0 + d
            pos = pos + 1
        }
    }

    let mut is_float = false
    let mut frac_digits: Int = 0
    if pos < n and src[pos] == 46 {
        is_float = true
        pos = pos + 1
        if pos >= n or not is_digit(src[pos]) {
            return #JsonError("expected digit after decimal point at byte " + pos.to_str())
        }
        while pos < n and is_digit(src[pos]) {
            if frac_digits < 20 {
                let d: f64 = src[pos] - 48
                mantissa = mantissa * 10.0 + d
                frac_digits = frac_digits + 1
            }
            pos = pos + 1
        }
    }

    let mut exp: Int = 0
    if pos < n and (src[pos] == 101 or src[pos] == 69) {
        is_float = true
        pos = pos + 1
        let mut exp_neg = false
        if pos < n and (src[pos] == 45 or src[pos] == 43) {
            exp_neg = src[pos] == 45
            pos = pos + 1
        }
        if pos >= n or not is_digit(src[pos]) {
            return #JsonError("expected exponent digit at byte " + pos.to_str())
        }
        while pos < n and is_digit(src[pos]) {
            if exp < 10000 {
                let d: Int = src[pos] - 48
                exp = exp * 10 + d
            }
            pos = pos + 1
        }
        if exp_neg {
            exp = 0 - exp
        }
    }

    if not is_float {
        let text = slice_str(src, start, pos)?
        match Int.parse(text) {
            #Ok(iv) => return #Ok(Json(#Int(iv)))
            _ => {}
        }
    }

    let mut fv = scale_pow10(mantissa, exp - frac_digits)
    if neg {
        fv = 0.0 - fv
    }
    // Reject overflow to Infinity or NaN.
    if fv != fv or fv > 1.7976931348623157e308 or fv < -1.7976931348623157e308 {
        return #JsonError("number out of f64 range at byte " + start.to_str())
    }
    #Ok(Json(#Float(fv)))
}

fn expect_literal(src: Bytes, mut pos: usize, lit: Bytes) -> Bool {
    let m = lit.len()
    if pos + m > src.len() {
        return false
    }
    for i in 0..m {
        if src[pos + i] != lit[i] {
            return false
        }
    }
    pos = pos + m
    true
}

fn parse_array(src: Bytes, mut pos: usize, depth: usize) -> [#Ok(Json) | #JsonError(Str)] {
    if depth >= MAX_DEPTH {
        return #JsonError("maximum JSON nesting depth exceeded at byte " + pos.to_str())
    }
    pos = pos + 1
    skip_ws(src, mut pos)
    let mut items = Vec.new[Json]()
    let n = src.len()
    if pos < n and src[pos] == 93 {
        pos = pos + 1
        return #Ok(Json(#Array(items)))
    }
    loop {
        let elem = parse_value(src, mut pos, depth + 1)?
        items.push(elem)
        skip_ws(src, mut pos)
        if pos >= n {
            return #JsonError("unterminated array at end of input")
        }
        if src[pos] == 93 {
            pos = pos + 1
            return #Ok(Json(#Array(items)))
        }
        if src[pos] != 44 {
            return #JsonError("expected ',' or ']' in array at byte " + pos.to_str())
        }
        pos = pos + 1
        skip_ws(src, mut pos)
    }
}

fn parse_object(src: Bytes, mut pos: usize, depth: usize) -> [#Ok(Json) | #JsonError(Str)] {
    if depth >= MAX_DEPTH {
        return #JsonError("maximum JSON nesting depth exceeded at byte " + pos.to_str())
    }
    pos = pos + 1
    skip_ws(src, mut pos)
    let mut entries = Vec.new[(Str, Json)]()
    let n = src.len()
    if pos < n and src[pos] == 125 {
        pos = pos + 1
        return #Ok(Json(#Object(entries)))
    }
    loop {
        if pos >= n or src[pos] != 34 {
            return #JsonError("expected string key in object at byte " + pos.to_str())
        }
        let key = parse_string(src, mut pos)?
        skip_ws(src, mut pos)
        if pos >= n or src[pos] != 58 {
            return #JsonError("expected ':' after object key at byte " + pos.to_str())
        }
        pos = pos + 1
        let val = parse_value(src, mut pos, depth + 1)?
        // Overwrite duplicate key in place to preserve deterministic unique keys.
        let mut replaced = false
        let elen = entries.len()
        for i in 0..elen {
            let (ek, _) = entries[i]
            if ek == key {
                entries[i] = (key, val)
                replaced = true
                break
            }
        }
        if not replaced {
            entries.push((key, val))
        }
        skip_ws(src, mut pos)
        if pos >= n {
            return #JsonError("unterminated object at end of input")
        }
        if src[pos] == 125 {
            pos = pos + 1
            return #Ok(Json(#Object(entries)))
        }
        if src[pos] != 44 {
            return #JsonError("expected ',' or '}' in object at byte " + pos.to_str())
        }
        pos = pos + 1
        skip_ws(src, mut pos)
    }
}

fn parse_value(src: Bytes, mut pos: usize, depth: usize) -> [#Ok(Json) | #JsonError(Str)] {
    skip_ws(src, mut pos)
    if pos >= src.len() {
        return #JsonError("unexpected end of JSON input at byte " + pos.to_str())
    }
    let b = src[pos]
    if b == 110 {
        if expect_literal(src, mut pos, b"null") {
            return #Ok(Json(#Null))
        }
        return #JsonError("invalid literal at byte " + pos.to_str())
    }
    if b == 116 {
        if expect_literal(src, mut pos, b"true") {
            return #Ok(Json(#Bool(true)))
        }
        return #JsonError("invalid literal at byte " + pos.to_str())
    }
    if b == 102 {
        if expect_literal(src, mut pos, b"false") {
            return #Ok(Json(#Bool(false)))
        }
        return #JsonError("invalid literal at byte " + pos.to_str())
    }
    if b == 34 {
        let s = parse_string(src, mut pos)?
        return #Ok(Json(#Str(s)))
    }
    if b == 91 {
        return parse_array(src, mut pos, depth)
    }
    if b == 123 {
        return parse_object(src, mut pos, depth)
    }
    if b == 45 or is_digit(b) {
        return parse_number(src, mut pos)
    }
    #JsonError("unexpected character at byte " + pos.to_str())
}

/// Parse an RFC 8259 JSON byte buffer into a `Json` value.
pub fn parse_bytes(src: Bytes) -> [#Ok(Json) | #JsonError(Str)] {
    let mut pos: usize = 0
    let val = parse_value(src, mut pos, 0)?
    skip_ws(src, mut pos)
    if pos < src.len() {
        return #JsonError("unexpected trailing content at byte " + pos.to_str())
    }
    #Ok(val)
}

/// Parse an RFC 8259 JSON string into a `Json` value.
pub fn parse(input: Str) -> [#Ok(Json) | #JsonError(Str)] {
    parse_bytes(Bytes.from(input))
}

// -----------------------------------------------------------------------------
// Serializer
// -----------------------------------------------------------------------------

fn hex_digit(n: u8) -> u8 {
    if n < 10 { 48 + n } else { 87 + n }
}

fn write_escaped_str(s: Str, mut out: Bytes) {
    out.push(34)
    let b = Bytes.from(s)
    let n = b.len()
    for i in 0..n {
        let c = b[i]
        match c {
            34 => out.append(b"\\\"")
            92 => out.append(b"\\\\")
            8 => out.append(b"\\b")
            12 => out.append(b"\\f")
            10 => out.append(b"\\n")
            13 => out.append(b"\\r")
            9 => out.append(b"\\t")
            _ => {
                if c < 32 {
                    out.append(b"\\u00")
                    out.push(hex_digit(c / 16))
                    out.push(hex_digit(c % 16))
                } else {
                    out.push(c)
                }
            }
        }
    }
    out.push(34)
}

fn write_indent(mut out: Bytes, spaces: usize) {
    for _ in 0..spaces {
        out.push(32)
    }
}

fn write_float(x: f64, mut out: Bytes) {
    if x != x or x > 1.7976931348623157e308 or x < -1.7976931348623157e308 {
        out.append(b"null")
        return
    }
    let text = x.to_str()
    let tb = Bytes.from(text)
    out.append(tb)
    let mut has_dot_or_exp = false
    let n = tb.len()
    for i in 0..n {
        let c = tb[i]
        if c == 46 or c == 101 or c == 69 {
            has_dot_or_exp = true
            break
        }
    }
    if not has_dot_or_exp {
        out.append(b".0")
    }
}

fn write_value(val: Json, mut out: Bytes, indent: usize, level: usize) {
    match val {
        Json(#Null) => out.append(b"null")
        Json(#Bool(true)) => out.append(b"true")
        Json(#Bool(false)) => out.append(b"false")
        Json(#Int(n)) => out.append(Bytes.from(n.to_str()))
        Json(#Float(x)) => write_float(x, mut out)
        Json(#Str(s)) => write_escaped_str(s, mut out)
        Json(#Array(items)) => {
            let n = items.len()
            if n == 0 {
                out.append(b"[]")
                return
            }
            out.push(91)
            for i in 0..n {
                if i > 0 {
                    out.push(44)
                }
                if indent > 0 {
                    out.push(10)
                    write_indent(mut out, (level + 1) * indent)
                }
                write_value(items[i], mut out, indent, level + 1)
            }
            if indent > 0 {
                out.push(10)
                write_indent(mut out, level * indent)
            }
            out.push(93)
        }
        Json(#Object(entries)) => {
            let n = entries.len()
            if n == 0 {
                out.append(b"{}")
                return
            }
            out.push(123)
            for i in 0..n {
                if i > 0 {
                    out.push(44)
                }
                if indent > 0 {
                    out.push(10)
                    write_indent(mut out, (level + 1) * indent)
                }
                let (k, v) = entries[i]
                write_escaped_str(k, mut out)
                if indent > 0 {
                    out.append(b": ")
                } else {
                    out.push(58)
                }
                write_value(v, mut out, indent, level + 1)
            }
            if indent > 0 {
                out.push(10)
                write_indent(mut out, level * indent)
            }
            out.push(125)
        }
    }
}

/// Serialize a `Json` value to a compact RFC 8259 JSON string.
pub fn stringify(val: Json) -> Str {
    let mut out = Bytes.new()
    write_value(val, mut out, 0, 0)
    match Str.from_utf8(out) {
        #Ok(s) => s
        _ => "null"
    }
}

/// Serialize a `Json` value to a formatted multi-line JSON string with `indent` spaces per level.
pub fn stringify_pretty(val: Json, indent: usize) -> Str {
    let mut out = Bytes.new()
    write_value(val, mut out, indent, 0)
    match Str.from_utf8(out) {
        #Ok(s) => s
        _ => "null"
    }
}

