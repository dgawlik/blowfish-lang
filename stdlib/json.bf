//! RFC 8259 JSON parser, serializer, and value helpers written in pure Blowfish.
use std::meta

/// Dynamically typed JSON value.
///
/// Objects store ordered `(key, value)` pairs in a `Vec` so serialization and
/// `keys()` are deterministic across runs.
pub type Json = [#Null | #Bool(Bool) | #Int(Int) | #Float(f64) | #Str(Str) | #Array(Vec[Json]) | #Object(Vec[(Str, Json)])]

/// Result type returned by `parse` and `parse_bytes`.
pub alias ParseResult = [#Ok(Json) | #JsonError(Str)]

/// Custom conversion to a `Json` value.
///
/// Implement this interface on a nominal or opaque type to override automatic
/// structural serialization in `to_json`, `encode`, and `encode_pretty`.
pub interface ToJson {
    /// Convert `self` into a `Json` value.
    fn to_json(self) -> Json
}

/// Custom conversion from a `Json` value.
///
/// Implement this interface on a nominal or opaque type to override automatic
/// structural deserialization in `from_json`, `decode`, and `decode_bytes`.
pub interface FromJson {
    /// Convert `val` into `Self`, returning `#JsonError` on type or format mismatch.
    fn from_json(val: Json) -> [#Ok(Self) | #JsonError(Str)]
}

// Maximum container nesting depth allowed while parsing to prevent stack overflow
// on adversarial inputs.
const MAX_DEPTH: usize = 128

// ASCII byte constants used by the RFC 8259 lexer and serializer.
const BYTE_BS: u8 = 0x08
const BYTE_TAB: u8 = 0x09
const BYTE_LF: u8 = 0x0A
const BYTE_FF: u8 = 0x0C
const BYTE_CR: u8 = 0x0D
const BYTE_SPACE: u8 = 0x20
const BYTE_QUOTE: u8 = 0x22
const BYTE_PLUS: u8 = 0x2B
const BYTE_COMMA: u8 = 0x2C
const BYTE_MINUS: u8 = 0x2D
const BYTE_DOT: u8 = 0x2E
const BYTE_SLASH: u8 = 0x2F
const BYTE_0: u8 = 0x30
const BYTE_9: u8 = 0x39
const BYTE_COLON: u8 = 0x3A
const BYTE_UPPER_A: u8 = 0x41
const BYTE_UPPER_E: u8 = 0x45
const BYTE_UPPER_F: u8 = 0x46
const BYTE_LBRACKET: u8 = 0x5B
const BYTE_BACKSLASH: u8 = 0x5C
const BYTE_RBRACKET: u8 = 0x5D
const BYTE_LOWER_A: u8 = 0x61
const BYTE_LOWER_B: u8 = 0x62
const BYTE_LOWER_E: u8 = 0x65
const BYTE_LOWER_F: u8 = 0x66
const BYTE_LOWER_N: u8 = 0x6E
const BYTE_LOWER_R: u8 = 0x72
const BYTE_LOWER_T: u8 = 0x74
const BYTE_LOWER_U: u8 = 0x75
const BYTE_LBRACE: u8 = 0x7B
const BYTE_RBRACE: u8 = 0x7D

// UTF-16 surrogate pair bounds for `\uXXXX` decoding (RFC 8259 Section 7).
const SURROGATE_HIGH_MIN: u32 = 0xD800
const SURROGATE_HIGH_MAX: u32 = 0xDBFF
const SURROGATE_LOW_MIN: u32 = 0xDC00
const SURROGATE_LOW_MAX: u32 = 0xDFFF
const SUPPLEMENTARY_BASE: u32 = 0x10000

// Largest finite IEEE 754 binary64 magnitude, used to reject overflow to Infinity.
const MAX_FINITE_F64: f64 = 1.7976931348623157e308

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
        Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Array(_)) | Json(#Object(_)) => false
    }
}

/// Extract a `Bool` if `val` is a JSON boolean, otherwise `null`.
pub fn as_bool(val: Json) -> Bool? {
    match val {
        Json(#Bool(b)) => b
        Json(#Null) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Array(_)) | Json(#Object(_)) => null
    }
}

/// Extract an `Int` if `val` is a JSON integer, otherwise `null`.
pub fn as_int(val: Json) -> Int? {
    match val {
        Json(#Int(n)) => n
        Json(#Null) | Json(#Bool(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Array(_)) | Json(#Object(_)) => null
    }
}

/// Extract an `f64` if `val` is a JSON float or integer, otherwise `null`.
///
/// Integers larger than 2^53 undergo intentional IEEE 754 rounding via `trunc_to_f64`.
pub fn as_float(val: Json) -> f64? {
    match val {
        Json(#Float(x)) => x
        Json(#Int(n)) => n.trunc_to_f64()
        Json(#Null) | Json(#Bool(_)) | Json(#Str(_)) | Json(#Array(_)) | Json(#Object(_)) => null
    }
}

/// Extract a `Str` if `val` is a JSON string, otherwise `null`.
pub fn as_str(val: Json) -> Str? {
    match val {
        Json(#Str(s)) => s
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Array(_)) | Json(#Object(_)) => null
    }
}

/// Extract the element vector if `val` is a JSON array, otherwise `null`.
pub fn as_array(val: Json) -> Vec[Json]? {
    match val {
        Json(#Array(items)) => items
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Object(_)) => null
    }
}

/// Extract the ordered `(key, value)` entries if `val` is a JSON object, otherwise `null`.
pub fn as_object(val: Json) -> Vec[(Str, Json)]? {
    match val {
        Json(#Object(entries)) => entries
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Array(_)) => null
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
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Array(_)) => null
    }
}

/// Look up element `index` in a JSON array, returning `null` if out of bounds or not an array.
pub fn get_index(val: Json, index: usize) -> Json? {
    match val {
        Json(#Array(items)) => items.get(index)
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Object(_)) => null
    }
}

/// Return the number of elements in a JSON array or entries in a JSON object (`0` otherwise).
pub fn len(val: Json) -> usize {
    match val {
        Json(#Array(items)) => items.len()
        Json(#Object(entries)) => entries.len()
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) => 0
    }
}

/// Return the ordered keys of a JSON object (empty vector for non-objects).
pub fn keys(val: Json) -> Vec[Str] {
    match val {
        Json(#Object(entries)) => {
            let mut out = Vec.with_capacity[Str](entries.len())
            for (k, _) in entries {
                out.push(k)
            }
            out
        }
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Array(_)) => Vec.new[Str]()
    }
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
            // Drop `obj`'s reference to `entries` before mutating so uniquely owned
            // objects update in place (FBIP) instead of triggering a CoW clone.
            obj = Json(#Null)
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
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Array(_)) => false
    }
}

/// Append `value` to a JSON array, returning `true` on success or `false` if `arr` is not an array.
pub fn push(mut arr: Json, value: Json) -> Bool {
    match arr {
        Json(#Array(items)) => {
            let mut next = items
            // Release `arr`'s alias before pushing so unique arrays mutate in place (FBIP).
            arr = Json(#Null)
            next.push(value)
            arr = Json(#Array(next))
            true
        }
        Json(#Null) | Json(#Bool(_)) | Json(#Int(_)) | Json(#Float(_)) | Json(#Str(_)) | Json(#Object(_)) => false
    }
}

// -----------------------------------------------------------------------------
// RFC 8259 Parser
// -----------------------------------------------------------------------------

fn is_ws(b: u8) -> Bool {
    match b {
        BYTE_SPACE | BYTE_TAB | BYTE_LF | BYTE_CR => true
        _ => false
    }
}

fn is_digit(b: u8) -> Bool {
    b >= BYTE_0 and b <= BYTE_9
}

fn skip_ws(src: Bytes, mut pos: usize) {
    let n = src.len()
    while pos < n and is_ws(src[pos]) {
        pos = pos + 1
    }
}

fn hex_val(b: u8) -> u32? {
    if b >= BYTE_0 and b <= BYTE_9 {
        let d: u32 = b - BYTE_0
        return d
    }
    if b >= BYTE_UPPER_A and b <= BYTE_UPPER_F {
        let d: u32 = b - BYTE_UPPER_A + 10
        return d
    }
    if b >= BYTE_LOWER_A and b <= BYTE_LOWER_F {
        let d: u32 = b - BYTE_LOWER_A + 10
        return d
    }
    null
}

fn parse_hex4(src: Bytes, mut pos: usize) -> [#Ok(u32) | #JsonError(Str)] {
    if pos + 4 > src.len() {
        return #JsonError("incomplete \\uXXXX escape at byte {pos}")
    }
    let mut acc: u32 = 0
    for _ in 0..4 {
        let hv = hex_val(src[pos])
        if hv == null {
            return #JsonError("invalid hex digit in \\uXXXX escape at byte {pos}")
        }
        acc = acc * 16 + hv
        pos = pos + 1
    }
    #Ok(acc)
}

// Encode a validated Unicode scalar value (0..=0x10FFFF, non-surrogate) as UTF-8.
fn push_utf8(mut out: Bytes, cp: u32) {
    if cp <= 0x7F {
        out.push(cp.trunc_to_u8())
    } else if cp <= 0x7FF {
        out.push((0xC0 + (cp / 64)).trunc_to_u8())
        out.push((0x80 + (cp % 64)).trunc_to_u8())
    } else if cp <= 0xFFFF {
        out.push((0xE0 + (cp / 4096)).trunc_to_u8())
        out.push((0x80 + ((cp / 64) % 64)).trunc_to_u8())
        out.push((0x80 + (cp % 64)).trunc_to_u8())
    } else {
        out.push((0xF0 + (cp / 262144)).trunc_to_u8())
        out.push((0x80 + ((cp / 4096) % 64)).trunc_to_u8())
        out.push((0x80 + ((cp / 64) % 64)).trunc_to_u8())
        out.push((0x80 + (cp % 64)).trunc_to_u8())
    }
}

// Decode a short-lived slice without compacting (used when immediately discarded, e.g. `Int.parse`).
fn slice_str_temp(src: Bytes, start: usize, end: usize) -> [#Ok(Str) | #JsonError(Str)] {
    match src.slice(start..end) {
        #Ok(view) => match Str.from_utf8(view) {
            #Ok(s) => #Ok(s)
            #InvalidUtf8(offset) => {
                let abs = start + offset
                #JsonError("invalid UTF-8 at byte {abs}")
            }
        }
        #OutOfBounds => #JsonError("slice out of bounds at byte {start}")
    }
}

// Decode a retained string slice, compacting first so parsed keys/values do not
// pin a large parent input buffer in memory.
fn slice_str_owned(src: Bytes, start: usize, end: usize) -> [#Ok(Str) | #JsonError(Str)] {
    match src.slice(start..end) {
        #Ok(view) => match Str.from_utf8(view.compact()) {
            #Ok(s) => #Ok(s)
            #InvalidUtf8(offset) => {
                let abs = start + offset
                #JsonError("invalid UTF-8 at byte {abs}")
            }
        }
        #OutOfBounds => #JsonError("slice out of bounds at byte {start}")
    }
}

fn parse_string(src: Bytes, mut pos: usize) -> [#Ok(Str) | #JsonError(Str)] {
    let n = src.len()
    if pos >= n or src[pos] != BYTE_QUOTE {
        return #JsonError("expected '\"' at byte {pos}")
    }
    pos = pos + 1
    let start = pos

    // Fast path: scan for the closing quote with zero allocations when no escape is present.
    let mut scan = pos
    while scan < n {
        let b = src[scan]
        if b == BYTE_QUOTE {
            pos = scan + 1
            return slice_str_owned(src, start, scan)
        }
        if b == BYTE_BACKSLASH {
            break
        }
        if b < BYTE_SPACE {
            return #JsonError("unescaped control character in string at byte {scan}")
        }
        scan = scan + 1
    }

    if scan >= n {
        let open_pos = start - 1
        return #JsonError("unterminated string starting at byte {open_pos}")
    }

    // Slow path: materialize unescaped prefix + decoded escape sequences into a fresh buffer.
    let mut out = Bytes.with_capacity((scan - start) + 16)
    if scan > start {
        match src.slice(start..scan) {
            #Ok(prefix) => out.append(prefix)
            #OutOfBounds => return #JsonError("slice out of bounds at byte {start}")
        }
    }
    pos = scan

    while pos < n {
        let b = src[pos]
        if b == BYTE_QUOTE {
            pos = pos + 1
            return match Str.from_utf8(out) {
                #Ok(s) => #Ok(s)
                #InvalidUtf8(offset) => #JsonError("invalid UTF-8 in escaped string at offset {offset}")
            }
        }
        if b < BYTE_SPACE {
            return #JsonError("unescaped control character in string at byte {pos}")
        }
        if b != BYTE_BACKSLASH {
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
                BYTE_QUOTE => out.push(BYTE_QUOTE)
                BYTE_BACKSLASH => out.push(BYTE_BACKSLASH)
                BYTE_SLASH => out.push(BYTE_SLASH)
                BYTE_LOWER_B => out.push(BYTE_BS)
                BYTE_LOWER_F => out.push(BYTE_FF)
                BYTE_LOWER_N => out.push(BYTE_LF)
                BYTE_LOWER_R => out.push(BYTE_CR)
                BYTE_LOWER_T => out.push(BYTE_TAB)
                BYTE_LOWER_U => {
                    let code = parse_hex4(src, mut pos)?
                    if code >= SURROGATE_HIGH_MIN and code <= SURROGATE_HIGH_MAX {
                        // High UTF-16 surrogate must be paired immediately with a low surrogate.
                        if pos + 2 > n or src[pos] != BYTE_BACKSLASH or src[pos + 1] != BYTE_LOWER_U {
                            return #JsonError("unpaired high surrogate at byte {pos}")
                        }
                        pos = pos + 2
                        let low = parse_hex4(src, mut pos)?
                        if low < SURROGATE_LOW_MIN or low > SURROGATE_LOW_MAX {
                            return #JsonError("invalid low surrogate at byte {pos}")
                        }
                        let combined: u32 = SUPPLEMENTARY_BASE + (code - SURROGATE_HIGH_MIN) * 1024 + (low - SURROGATE_LOW_MIN)
                        push_utf8(mut out, combined)
                    } else if code >= SURROGATE_LOW_MIN and code <= SURROGATE_LOW_MAX {
                        return #JsonError("unexpected low surrogate at byte {pos}")
                    } else {
                        push_utf8(mut out, code)
                    }
                }
                _ => {
                    let esc_pos = pos - 1
                    return #JsonError("invalid escape character at byte {esc_pos}")
                }
            }
        }
    }
    let open_pos = start - 1
    #JsonError("unterminated string starting at byte {open_pos}")
}

fn parse_number(src: Bytes, mut pos: usize) -> ParseResult {
    let n = src.len()
    let start = pos
    if pos < n and src[pos] == BYTE_MINUS {
        pos = pos + 1
    }
    if pos >= n or not is_digit(src[pos]) {
        return #JsonError("invalid number at byte {start}")
    }

    if src[pos] == BYTE_0 {
        pos = pos + 1
        if pos < n and is_digit(src[pos]) {
            return #JsonError("leading zeros are not allowed in JSON numbers at byte {start}")
        }
    } else {
        while pos < n and is_digit(src[pos]) {
            pos = pos + 1
        }
    }

    let mut is_float = false
    if pos < n and src[pos] == BYTE_DOT {
        is_float = true
        pos = pos + 1
        if pos >= n or not is_digit(src[pos]) {
            return #JsonError("expected digit after decimal point at byte {pos}")
        }
        while pos < n and is_digit(src[pos]) {
            pos = pos + 1
        }
    }

    if pos < n and (src[pos] == BYTE_LOWER_E or src[pos] == BYTE_UPPER_E) {
        is_float = true
        pos = pos + 1
        if pos < n and (src[pos] == BYTE_MINUS or src[pos] == BYTE_PLUS) {
            pos = pos + 1
        }
        if pos >= n or not is_digit(src[pos]) {
            return #JsonError("expected exponent digit at byte {pos}")
        }
        while pos < n and is_digit(src[pos]) {
            pos = pos + 1
        }
    }

    // Validate syntax above, then round the original decimal exactly once.
    let text = slice_str_temp(src, start, pos)?
    if not is_float {
        match Int.parse(text) {
            #Ok(iv) => return #Ok(Json(#Int(iv)))
            #InvalidInt(_) => {}
        }
    }

    match Float.parse(text) {
        #Ok(fv) => #Ok(Json(#Float(fv)))
        #InvalidFloat(_) => #JsonError("number out of f64 range at byte {start}")
    }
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

fn parse_array(src: Bytes, mut pos: usize, depth: usize) -> ParseResult {
    if depth >= MAX_DEPTH {
        return #JsonError("maximum JSON nesting depth exceeded at byte {pos}")
    }
    pos = pos + 1
    skip_ws(src, mut pos)
    let mut items = Vec.new[Json]()
    let n = src.len()
    if pos < n and src[pos] == BYTE_RBRACKET {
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
        if src[pos] == BYTE_RBRACKET {
            pos = pos + 1
            return #Ok(Json(#Array(items)))
        }
        if src[pos] != BYTE_COMMA {
            return #JsonError("expected ',' or ']' in array at byte {pos}")
        }
        pos = pos + 1
        skip_ws(src, mut pos)
    }
}

fn parse_object(src: Bytes, mut pos: usize, depth: usize) -> ParseResult {
    if depth >= MAX_DEPTH {
        return #JsonError("maximum JSON nesting depth exceeded at byte {pos}")
    }
    pos = pos + 1
    skip_ws(src, mut pos)
    let mut entries = Vec.new[(Str, Json)]()
    let n = src.len()
    if pos < n and src[pos] == BYTE_RBRACE {
        pos = pos + 1
        return #Ok(Json(#Object(entries)))
    }
    loop {
        if pos >= n or src[pos] != BYTE_QUOTE {
            return #JsonError("expected string key in object at byte {pos}")
        }
        let key = parse_string(src, mut pos)?
        skip_ws(src, mut pos)
        if pos >= n or src[pos] != BYTE_COLON {
            return #JsonError("expected ':' after object key at byte {pos}")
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
        if src[pos] == BYTE_RBRACE {
            pos = pos + 1
            return #Ok(Json(#Object(entries)))
        }
        if src[pos] != BYTE_COMMA {
            return #JsonError("expected ',' or '}' in object at byte {pos}")
        }
        pos = pos + 1
        skip_ws(src, mut pos)
    }
}

fn parse_value(src: Bytes, mut pos: usize, depth: usize) -> ParseResult {
    skip_ws(src, mut pos)
    if pos >= src.len() {
        return #JsonError("unexpected end of JSON input at byte {pos}")
    }
    match src[pos] {
        BYTE_LOWER_N => {
            if expect_literal(src, mut pos, b"null") {
                #Ok(Json(#Null))
            } else {
                #JsonError("invalid literal at byte {pos}")
            }
        }
        BYTE_LOWER_T => {
            if expect_literal(src, mut pos, b"true") {
                #Ok(Json(#Bool(true)))
            } else {
                #JsonError("invalid literal at byte {pos}")
            }
        }
        BYTE_LOWER_F => {
            if expect_literal(src, mut pos, b"false") {
                #Ok(Json(#Bool(false)))
            } else {
                #JsonError("invalid literal at byte {pos}")
            }
        }
        BYTE_QUOTE => {
            let s = parse_string(src, mut pos)?
            #Ok(Json(#Str(s)))
        }
        BYTE_LBRACKET => parse_array(src, mut pos, depth)
        BYTE_LBRACE => parse_object(src, mut pos, depth)
        b => {
            if b == BYTE_MINUS or is_digit(b) {
                parse_number(src, mut pos)
            } else {
                #JsonError("unexpected character at byte {pos}")
            }
        }
    }
}

/// Parse an RFC 8259 JSON byte buffer into a `Json` value.
pub fn parse_bytes(src: Bytes) -> ParseResult {
    let mut pos: usize = 0
    let val = parse_value(src, mut pos, 0)?
    skip_ws(src, mut pos)
    if pos < src.len() {
        return #JsonError("unexpected trailing content at byte {pos}")
    }
    #Ok(val)
}

/// Parse an RFC 8259 JSON string into a `Json` value.
pub fn parse(input: Str) -> ParseResult {
    parse_bytes(Bytes.from(input))
}

// -----------------------------------------------------------------------------
// Serializer
// -----------------------------------------------------------------------------

fn hex_digit(n: u8) -> u8 {
    if n < 10 { BYTE_0 + n } else { BYTE_LOWER_A - 10 + n }
}

// Copy contiguous unescaped byte runs directly via `slice` + `append` rather than
// pushing every byte individually.
fn write_escaped_str(s: Str, mut out: Bytes) {
    out.push(BYTE_QUOTE)
    let b = Bytes.from(s)
    let n = b.len()
    let mut run_start: usize = 0
    for i in 0..n {
        let c = b[i]
        let needs_escape = c < BYTE_SPACE or c == BYTE_QUOTE or c == BYTE_BACKSLASH
        if needs_escape {
            if i > run_start {
                match b.slice(run_start..i) {
                    #Ok(chunk) => out.append(chunk)
                    #OutOfBounds => {}
                }
            }
            match c {
                BYTE_QUOTE => out.append(b"\\\"")
                BYTE_BACKSLASH => out.append(b"\\\\")
                BYTE_BS => out.append(b"\\b")
                BYTE_FF => out.append(b"\\f")
                BYTE_LF => out.append(b"\\n")
                BYTE_CR => out.append(b"\\r")
                BYTE_TAB => out.append(b"\\t")
                _ => {
                    out.append(b"\\u00")
                    out.push(hex_digit(c / 16))
                    out.push(hex_digit(c % 16))
                }
            }
            run_start = i + 1
        }
    }
    if run_start < n {
        match b.slice(run_start..n) {
            #Ok(tail) => out.append(tail)
            #OutOfBounds => {}
        }
    }
    out.push(BYTE_QUOTE)
}

fn write_indent(mut out: Bytes, spaces: usize) {
    for _ in 0..spaces {
        out.push(BYTE_SPACE)
    }
}

// RFC 8259 does not allow NaN or Infinity; serialize non-finite floats as `null`
// and ensure whole-valued floats emit a trailing `.0` so they round-trip as `#Float`.
fn write_float(x: f64, mut out: Bytes) {
    if x != x or x > MAX_FINITE_F64 or x < (0.0 - MAX_FINITE_F64) {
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
        if c == BYTE_DOT or c == BYTE_LOWER_E or c == BYTE_UPPER_E {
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
            out.push(BYTE_LBRACKET)
            for i in 0..n {
                if i > 0 {
                    out.push(BYTE_COMMA)
                }
                if indent > 0 {
                    out.push(BYTE_LF)
                    write_indent(mut out, (level + 1) * indent)
                }
                write_value(items[i], mut out, indent, level + 1)
            }
            if indent > 0 {
                out.push(BYTE_LF)
                write_indent(mut out, level * indent)
            }
            out.push(BYTE_RBRACKET)
        }
        Json(#Object(entries)) => {
            let n = entries.len()
            if n == 0 {
                out.append(b"{}")
                return
            }
            out.push(BYTE_LBRACE)
            for i in 0..n {
                if i > 0 {
                    out.push(BYTE_COMMA)
                }
                if indent > 0 {
                    out.push(BYTE_LF)
                    write_indent(mut out, (level + 1) * indent)
                }
                let (k, v) = entries[i]
                write_escaped_str(k, mut out)
                if indent > 0 {
                    out.append(b": ")
                } else {
                    out.push(BYTE_COLON)
                }
                write_value(v, mut out, indent, level + 1)
            }
            if indent > 0 {
                out.push(BYTE_LF)
                write_indent(mut out, level * indent)
            }
            out.push(BYTE_RBRACE)
        }
    }
}

/// Serialize a `Json` value to a compact RFC 8259 JSON string.
///
/// Non-finite floats (`NaN`, `Infinity`) serialize as `null`.
pub fn stringify(val: Json) -> Str {
    let mut out = Bytes.with_capacity(64)
    write_value(val, mut out, 0, 0)
    match Str.from_utf8(out) {
        #Ok(s) => s
        #InvalidUtf8(_) => "null"
    }
}

/// Serialize a `Json` value to a formatted multi-line JSON string with `indent` spaces per level.
///
/// Passing `indent == 0` produces compact single-line output identical to `stringify`.
/// Non-finite floats (`NaN`, `Infinity`) serialize as `null`.
pub fn stringify_pretty(val: Json, indent: usize) -> Str {
    let mut out = Bytes.with_capacity(64)
    write_value(val, mut out, indent, 0)
    match Str.from_utf8(out) {
        #Ok(s) => s
        #InvalidUtf8(_) => "null"
    }
}

// -----------------------------------------------------------------------------
// Typed structural codecs
// -----------------------------------------------------------------------------

/// A checked conversion. Errors identify the failing object field or vector index.
pub alias CodecResult[T] = [#Ok(T) | #JsonError(Str)]

/// Project a structural value into a JSON tree in canonical field order.
pub fn to_value[T](value: T) -> CodecResult[Json] {
    meta.dispatch[T](value, {
        lift: ToJson, unit: encode_unit, bool: encode_bool,
        str: encode_str, bytes: encode_buffer, i8: encode_i8,
        i16: encode_i16, i32: encode_i32, i64: encode_i64,
        i128: encode_i128, isize: encode_isize, u8: encode_u8,
        u16: encode_u16, u32: encode_u32, u64: encode_u64,
        u128: encode_u128, usize: encode_usize, f32: encode_f32,
        f64: encode_f64, nullable: encode_nullable, vec: encode_vec,
        array: encode_fixed, record: encode_record, tuple: encode_tuple,
        variant: encode_variant, newtype: encode_newtype
    })
}

/// Construct T from JSON. Missing nullable fields become null. Extra keys are ignored.
pub fn from_value[T](value: Json) -> CodecResult[T] {
    meta.dispatch[T](value, {
        via: FromJson, unit: decode_unit, bool: decode_bool,
        str: decode_str, bytes: decode_buffer, i8: decode_i8,
        i16: decode_i16, i32: decode_i32, i64: decode_i64,
        i128: decode_i128, isize: decode_isize, u8: decode_u8,
        u16: decode_u16, u32: decode_u32, u64: decode_u64,
        u128: decode_u128, usize: decode_usize, f32: decode_f32,
        f64: decode_f64, nullable: decode_nullable, vec: decode_vec,
        array: decode_fixed, record: decode_record, tuple: decode_tuple,
        variant: decode_variant, newtype: decode_newtype, empty_array: decode_tuple
    })
}

/// Encode a structural value as compact JSON. Rejects non-finite numbers and integer overflow.
pub fn try_encode[T](value: T) -> CodecResult[Str] {
    let tree = to_value[T](value)?
    #Ok(stringify(tree))
}

/// Parse JSON and validate it against the requested structural type.
pub fn decode[T](text: Str) -> CodecResult[T] {
    let tree = parse(text)?
    from_value[T](tree)
}

/// Convert a value to JSON. Use to_value for recoverable conversion errors.
pub fn to_json[T](value: T) -> Json {
    match to_value[T](value) {
        #Ok(tree) => tree
        #JsonError(e) => panic(e)
    }
}

/// Validate a JSON tree and construct T.
pub fn from_json[T](value: Json) -> CodecResult[T] { from_value[T](value) }

/// Serialize to compact JSON. Use try_encode when a number might be out of range.
pub fn encode[T](value: T) -> Str { stringify(to_json[T](value)) }

/// Serialize to indented JSON with the specified number of spaces per level.
pub fn encode_pretty[T](value: T, indent: usize) -> Str {
    stringify_pretty(to_json[T](value), indent)
}

/// Decode a UTF-8 byte buffer using the same rules as decode.
pub fn decode_bytes[T](src: Bytes) -> CodecResult[T] {
    let tree = parse_bytes(src)?
    from_value[T](tree)
}

// A Json value is already a tree. Keep it intact even when nested in a record.
impl ToJson for Json {
    fn to_json(self) -> Json { self }
}

impl FromJson for Json {
    fn from_json(value: Json) -> CodecResult[Self] { #Ok(value) }
}

// Each field is visited at its concrete type. JSON chooses to retain its name.
fn object_entry[T](name: Str, index: usize, value: T) -> CodecResult[(Str, Json)] {
    let _ = index
    let tree = to_value(value)?
    #Ok((name, tree))
}

fn encode_record[T](value: T) -> CodecResult[Json] {
    let fields = meta.try_map_fields[(Str, Json)](value, object_entry)
    #Ok(object_val(fields))
}

fn decode_record[T](value: Json) -> CodecResult[T] {
    if as_object(value) == null { return #JsonError("expected object") }
    #Ok(meta.try_build_fields[T](value, decode_field))
}

fn tuple_item[T](index: usize, value: T) -> CodecResult[Json] {
    let _ = index
    to_value(value)
}

fn encode_tuple[T](value: T) -> CodecResult[Json] {
    let items = meta.try_map_tuple[Json](value, tuple_item)
    #Ok(array_val(items))
}

fn decode_tuple[T](value: Json) -> CodecResult[T] {
    check_array(value, meta.arity[T]())?
    #Ok(meta.try_build_tuple[T](value, decode_index))
}

fn encode_newtype[T](value: T) -> CodecResult[Json] {
    meta.visit_inner[CodecResult[Json]](value, to_value)
}

fn decode_newtype[T](value: Json) -> CodecResult[T] {
    #Ok(meta.try_build_inner[T](value, from_value))
}

fn encode_variant[T](value: T) -> CodecResult[Json] {
    meta.visit_variant[CodecResult[Json]](value, encode_tag)
}

fn unknown_tag[T](value: Json) -> CodecResult[T] {
    let _ = value
    #JsonError("unknown variant tag")
}

fn decode_variant[T](value: Json) -> CodecResult[T] {
    let tag = tag_name(value)?
    #Ok(meta.try_build_variant[T](value, tag, decode_payload, unknown_tag))
}

// Canonical input needs one comparison per field. Reordered objects and
// unknown keys fall back to the same lookup semantics as get().
fn field_at(value: Json, name: Str, index: usize) -> Json? {
    if let Json(#Object(entries)) = value {
        if index < entries.len() {
            let (key, item) = entries[index]
            if key == name { return item }
        }
    }
    get(value, name)
}

fn decode_field[T](value: Json, name: Str, index: usize, optional: Bool) -> CodecResult[T] {
    let field = field_at(value, name, index)
    if field == null and not optional {
        return #JsonError("missing field {name}")
    }
    match from_value[T](field ?? null_val()) {
        #Ok(v) => #Ok(v)
        #JsonError(e) => #JsonError("{name}: {e}")
    }
}

fn encode_nullable[T](value: T?) -> CodecResult[Json] {
    if value == null { #Ok(null_val()) } else { to_value[T](value) }
}

fn decode_nullable[T](value: Json) -> CodecResult[T?] {
    if is_null(value) {
        return #Ok(null)
    }
    let item = from_value[T](value)?
    let present: T? = item
    #Ok(present)
}

fn check_array(value: Json, size: usize) -> CodecResult[()] {
    if as_array(value) == null { return #JsonError("expected array") }
    if len(value) != size { return #JsonError("expected {size} elements") }
    #Ok(())
}

fn decode_index[T](value: Json, index: usize) -> CodecResult[T] {
    match from_value[T](get_index(value, index) ?? null_val()) {
        #Ok(v) => #Ok(v)
        #JsonError(e) => #JsonError("[{index}]: {e}")
    }
}

fn encode_fixed[T, const N: usize](value: [T; N]) -> CodecResult[Json] {
    let mut items = Vec.with_capacity[Json](N)
    for i in 0..N {
        match to_value[T](value[i]) {
            #Ok(v) => items.push(v)
            #JsonError(e) => { return #JsonError("[{i}]: {e}") }
        }
    }
    #Ok(array_val(items))
}

// Empty arrays are constructed directly during specialization.
fn decode_fixed[T, const N: usize](value: Json) -> CodecResult[[T; N]] {
    check_array(value, N)?
    let first = decode_index[T](value, 0)?
    let mut items = [first; N]
    for i in 1..N {
        items[i] = decode_index[T](value, i)?
    }
    #Ok(items)
}

fn encode_vec[T](value: Vec[T]) -> CodecResult[Json] {
    let mut items = Vec.with_capacity[Json](value.len())
    for i in 0..value.len() {
        match to_value[T](value[i]) {
            #Ok(v) => items.push(v)
            #JsonError(e) => { return #JsonError("[{i}]: {e}") }
        }
    }
    #Ok(array_val(items))
}

fn decode_vec[T](value: Json) -> CodecResult[Vec[T]] {
    let items = as_array(value)
    if items == null { return #JsonError("expected array") }
    let array: Vec[Json] = items
    let mut out = Vec.with_capacity[T](array.len())
    for i in 0..array.len() {
        match from_value[T](array[i]) {
            #Ok(v) => out.push(v)
            #JsonError(e) => { return #JsonError("[{i}]: {e}") }
        }
    }
    #Ok(out)
}

// Externally tagged variants use exactly one object member. Nullary tags
// carry null, single arguments use their own codec, and tuples use arrays.
fn encode_tag[T](tag: Str, payload: T) -> CodecResult[Json] {
    let v = to_value[T](payload)?
    let mut entries = Vec.with_capacity[(Str, Json)](1)
    entries.push((tag, v))
    #Ok(object_val(entries))
}

fn tag_name(value: Json) -> CodecResult[Str] {
    if let Json(#Object(entries)) = value {
        if entries.len() == 1 { return #Ok(entries[0].0) }
    }
    #JsonError("expected a single variant tag")
}

fn decode_payload[T](value: Json) -> CodecResult[T] {
    if let Json(#Object(entries)) = value {
        if entries.len() == 1 { return from_value[T](entries[0].1) }
    }
    #JsonError("expected a single variant tag")
}

fn encode_unit(value: ()) -> CodecResult[Json] {
    let _ = value
    #Ok(null_val())
}

fn decode_unit(value: Json) -> CodecResult[()] {
    if is_null(value) { #Ok(()) } else { #JsonError("expected null") }
}

fn encode_buffer(value: Bytes) -> CodecResult[Json] {
    let mut items = Vec.with_capacity[Json](value.len())
    for i in 0..value.len() { items.push(int_val(value[i])) }
    #Ok(array_val(items))
}

fn decode_buffer(value: Json) -> CodecResult[Bytes] {
    let items = decode_vec[u8](value)?
    #Ok(Bytes.from(items))
}

fn encode_str(value: Str) -> CodecResult[Json] { #Ok(str_val(value)) }
fn encode_bool(value: Bool) -> CodecResult[Json] { #Ok(bool_val(value)) }
fn encode_i64(value: Int) -> CodecResult[Json] { #Ok(int_val(value)) }

fn encode_f64(value: f64) -> CodecResult[Json] {
    if value != value or value > MAX_FINITE_F64 or value < (0.0 - MAX_FINITE_F64) {
        return #JsonError("expected finite number")
    }
    #Ok(float_val(value))
}

fn decode_str(value: Json) -> CodecResult[Str] {
    let v = as_str(value)
    if v == null { #JsonError("expected string") } else { #Ok(v) }
}

fn decode_bool(value: Json) -> CodecResult[Bool] {
    let v = as_bool(value)
    if v == null { #JsonError("expected boolean") } else { #Ok(v) }
}

fn decode_i64(value: Json) -> CodecResult[Int] {
    let v = as_int(value)
    if v == null { #JsonError("expected integer") } else { #Ok(v) }
}

fn decode_f64(value: Json) -> CodecResult[f64] {
    let v = as_float(value)
    if v == null { return #JsonError("expected number") }
    if v != v or v > MAX_FINITE_F64 or v < (0.0 - MAX_FINITE_F64) {
        return #JsonError("expected finite number")
    }
    #Ok(v)
}

fn encode_f32(value: f32) -> CodecResult[Json] { encode_f64(value) }

fn decode_f32(value: Json) -> CodecResult[f32] {
    let n = decode_f64(value)?
    if n > 3.4028234663852886e38 or n < (0.0 - 3.4028234663852886e38) {
        return #JsonError("number out of range")
    }
    #Ok(n.trunc_to_f32())
}

fn checked_number[T](cast: [#Ok(T) | #Overflow]) -> CodecResult[T] {
    match cast {
        #Ok(v) => #Ok(v)
        #Overflow => #JsonError("number out of range")
    }
}

// JSON's integer representation is signed 64-bit. Wider and unsigned
// values must fit before conversion. Other codecs choose their own widths.
fn encode_i8(value: i8) -> CodecResult[Json] { encode_i64(value) }
fn encode_i16(value: i16) -> CodecResult[Json] { encode_i64(value) }
fn encode_i32(value: i32) -> CodecResult[Json] { encode_i64(value) }
fn encode_u8(value: u8) -> CodecResult[Json] { encode_i64(value) }
fn encode_u16(value: u16) -> CodecResult[Json] { encode_i64(value) }
fn encode_u32(value: u32) -> CodecResult[Json] { encode_i64(value) }
fn encode_isize(value: isize) -> CodecResult[Json] {
    let n = checked_number(value.try_to_i64())?
    encode_i64(n)
}
fn encode_usize(value: usize) -> CodecResult[Json] {
    let n = checked_number(value.try_to_i64())?
    encode_i64(n)
}
fn encode_i128(value: i128) -> CodecResult[Json] {
    let n = checked_number(value.try_to_i64())?
    encode_i64(n)
}
fn encode_u64(value: u64) -> CodecResult[Json] {
    let n = checked_number(value.try_to_i64())?
    encode_i64(n)
}
fn encode_u128(value: u128) -> CodecResult[Json] {
    let n = checked_number(value.try_to_i64())?
    encode_i64(n)
}

fn decode_i8(value: Json) -> CodecResult[i8] {
    let n = decode_i64(value)?
    checked_number(n.try_to_i8())
}
fn decode_i16(value: Json) -> CodecResult[i16] {
    let n = decode_i64(value)?
    checked_number(n.try_to_i16())
}
fn decode_i32(value: Json) -> CodecResult[i32] {
    let n = decode_i64(value)?
    checked_number(n.try_to_i32())
}
fn decode_u8(value: Json) -> CodecResult[u8] {
    let n = decode_i64(value)?
    checked_number(n.try_to_u8())
}
fn decode_u16(value: Json) -> CodecResult[u16] {
    let n = decode_i64(value)?
    checked_number(n.try_to_u16())
}
fn decode_u32(value: Json) -> CodecResult[u32] {
    let n = decode_i64(value)?
    checked_number(n.try_to_u32())
}
fn decode_isize(value: Json) -> CodecResult[isize] {
    let n = decode_i64(value)?
    checked_number(n.try_to_isize())
}
fn decode_usize(value: Json) -> CodecResult[usize] {
    let n = decode_i64(value)?
    checked_number(n.try_to_usize())
}
fn decode_i128(value: Json) -> CodecResult[i128] {
    let n = decode_i64(value)?
    let wide: i128 = n
    #Ok(wide)
}
fn decode_u64(value: Json) -> CodecResult[u64] {
    let n = decode_i64(value)?
    checked_number(n.try_to_u64())
}
fn decode_u128(value: Json) -> CodecResult[u128] {
    let n = decode_i64(value)?
    checked_number(n.try_to_u128())
}
