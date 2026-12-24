//! RFC 8259 JSON parser, serializer, and value helpers written in pure Blowfish.
use std::meta
use std::ascii::{is_digit, is_hex_digit, parse_uint}

/// Dynamically typed JSON value.
///
/// Objects store ordered `(key, value)` pairs in a `Vec` so serialization and
/// `keys()` are deterministic across runs.
pub type Json = [#Null | #Bool(Bool) | #Int(Int) | #Float(f64) | #Str(Str) | #Array(Vec[Json]) | #Object(Vec[(Str, Json)])]

/// A checked JSON operation. Parser errors carry byte offsets and conversion
/// errors identify the failing field or element when available.
pub alias CodecResult[T] = [#Ok(T) | #JsonError(Str)]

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
const BYTE_COLON: u8 = 0x3A
const BYTE_UPPER_E: u8 = 0x45
const BYTE_LBRACKET: u8 = 0x5B
const BYTE_BACKSLASH: u8 = 0x5C
const BYTE_RBRACKET: u8 = 0x5D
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
const SURROGATE_LOW_MIN: u32 = 0xDC00
const SURROGATE_LOW_MAX: u32 = 0xDFFF
const SUPPLEMENTARY_BASE: u32 = 0x10000

// Largest finite IEEE 754 binary64 magnitude, used to reject overflow to Infinity.
const MAX_FINITE_F64: f64 = 1.7976931348623157e308

// Value Constructors

/// Construct a JSON `null` value.
pub fn null_val() -> Json { Json(#Null) }

/// Construct a JSON boolean value.
pub fn bool_val(b: Bool) -> Json { Json(#Bool(b)) }

/// Construct a JSON integer value.
pub fn int_val(n: Int) -> Json { Json(#Int(n)) }

/// Construct a JSON floating-point value.
pub fn float_val(x: f64) -> Json { Json(#Float(x)) }

/// Construct a JSON string value.
pub fn str_val(s: Str) -> Json { Json(#Str(s)) }

/// Construct a JSON array value from a vector of elements.
pub fn array_val(items: Vec[Json]) -> Json { Json(#Array(items)) }

/// Construct a JSON object value from ordered `(key, value)` pairs.
pub fn object_val(entries: Vec[(Str, Json)]) -> Json { Json(#Object(entries)) }

/// Construct an empty JSON array (`[]`).
pub fn empty_array() -> Json {
    Json(#Array(Vec.new[Json]()))
}

/// Construct an empty JSON object (`{}`).
pub fn empty_object() -> Json {
    Json(#Object(Vec.new[(Str, Json)]()))
}

// Value Accessors & Mutators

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
///
/// Integers larger than 2^53 undergo intentional IEEE 754 rounding via `trunc_to_f64`.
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
    match val {
        Json(#Object(entries)) => {
            let mut out = Vec.with_capacity[Str](entries.len())
            for (k, _) in entries {
                out.push(k)
            }
            out
        }
        _ => Vec.new[Str]()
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
            for i in 0..next.len() {
                if next[i].0 == key {
                    next[i] = (key, value)
                    obj = object_val(next)
                    return true
                }
            }
            next.push((key, value))
            obj = object_val(next)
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
            // Release `arr`'s alias before pushing so unique arrays mutate in place (FBIP).
            arr = Json(#Null)
            next.push(value)
            arr = array_val(next)
            true
        }
        _ => false
    }
}

// RFC 8259 Parser

// Byte positions refer to the original input, including when a string
// contains escapes. All JSON syntax outside a quoted string is ASCII.
type Parser = { src: Array[u8], pos: usize }

fn consume(mut p: Parser, expected: u8) -> Bool {
    if p.src.get(p.pos) != expected { return false }
    p.pos = p.pos + 1
    true
}

// RFC 8259 allows only these four whitespace bytes.
fn skip_ws(mut p: Parser) {
    while p.pos < p.src.len() {
        match p.src[p.pos] {
            BYTE_SPACE | BYTE_TAB | BYTE_LF | BYTE_CR => { p.pos = p.pos + 1 }
            _ => break
        }
    }
}

fn section(src: Array[u8], start: usize, end: usize) -> Array[u8] {
    if start > end or end > src.len() {
        panic("invalid JSON cursor")
    }
    src.slice(start..end)
}

fn decode_text(src: Array[u8], start: usize, end: usize) -> CodecResult[Str] {
    match Str.from_utf8(src.section(start, end)) {
        #Ok(s) => #Ok(s)
        #InvalidUtf8(offset) => #JsonError("invalid UTF-8 at byte {start + offset}")
    }
}

fn hex4(mut p: Parser) -> CodecResult[u32] {
    if p.pos + 4 > p.src.len() {
        return #JsonError("incomplete \\uXXXX escape at byte {p.pos}")
    }
    let digits = p.src.section(p.pos, p.pos + 4)
    let code = digits.parse_uint(16, 65535)
    if code == null {
        let mut at = p.pos
        while at < p.pos + 4 and p.src[at].is_hex_digit() { at = at + 1 }
        return #JsonError("invalid hex digit in \\uXXXX escape at byte {at}")
    }
    p.pos = p.pos + 4
    #Ok(code.trunc_to_u32())
}

// A JSON Unicode escape encodes one UTF-16 code unit. Supplementary
// characters require two consecutive escapes in high/low order.
fn unicode_escape(mut p: Parser) -> CodecResult[u32] {
    let high = p.hex4()?
    if high < SURROGATE_HIGH_MIN or high > SURROGATE_LOW_MAX { return #Ok(high) }
    if high >= SURROGATE_LOW_MIN {
        return #JsonError("unexpected low surrogate at byte {p.pos - 4}")
    }
    if not p.consume(BYTE_BACKSLASH) or not p.consume(BYTE_LOWER_U) {
        return #JsonError("unpaired high surrogate at byte {p.pos}")
    }
    let low = p.hex4()?
    if low < SURROGATE_LOW_MIN or low > SURROGATE_LOW_MAX {
        return #JsonError("invalid low surrogate at byte {p.pos - 4}")
    }
    #Ok(SUPPLEMENTARY_BASE + (high - SURROGATE_HIGH_MIN) * 1024 + (low - SURROGATE_LOW_MIN))
}

// Encode a validated Unicode scalar value (0..=0x10FFFF, non-surrogate) as UTF-8.
fn push_utf8(mut out: Buffer, cp: u32) {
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

fn read_escape(mut p: Parser, mut out: Buffer) -> CodecResult[()] {
    if p.pos == p.src.len() { return #JsonError("unterminated escape at byte {p.pos}") }
    let esc = p.src[p.pos]
    p.pos = p.pos + 1
    match esc {
        BYTE_QUOTE | BYTE_BACKSLASH | BYTE_SLASH => out.push(esc)
        BYTE_LOWER_B => out.push(BYTE_BS)
        BYTE_LOWER_F => out.push(BYTE_FF)
        BYTE_LOWER_N => out.push(BYTE_LF)
        BYTE_LOWER_R => out.push(BYTE_CR)
        BYTE_LOWER_T => out.push(BYTE_TAB)
        BYTE_LOWER_U => out.push_utf8(p.unicode_escape()?)
        _ => { return #JsonError("invalid escape character at byte {p.pos - 1}") }
    }
    #Ok(())
}

// Scan once and append whole runs between escapes. Without escapes the
// UTF-8 decoder copies just the selected range into the returned Str.
fn parse_string(mut p: Parser) -> CodecResult[Str] {
    if not p.consume(BYTE_QUOTE) { return #JsonError("expected string at byte {p.pos}") }
    let start = p.pos
    let mut run = start
    let mut out = Buffer.new()
    while p.pos < p.src.len() {
        let at = p.pos
        let b = p.src[at]
        p.pos = at + 1
        if b < BYTE_SPACE { return #JsonError("unescaped control character at byte {at}") }
        if b == BYTE_QUOTE {
            if run == start { return p.src.decode_text(start, at) }
            out.extend_from_array(p.src.section(run, at))
            return match out.to_str_utf8() {
                #Ok(s) => #Ok(s)
                // Escapes produce valid scalars. Recover the original byte offset
                // only on malformed input, before escape decoding changed it.
                #InvalidUtf8(_) => {
                    let _ = p.src.decode_text(start, at)?
                    #JsonError("invalid escaped string at byte {start}")
                }
            }
        }
        if b == BYTE_BACKSLASH {
            out.extend_from_array(p.src.section(run, at))
            p.read_escape(mut out)?
            run = p.pos
        }
    }
    #JsonError("unterminated string starting at byte {start - 1}")
}

fn digits(mut p: Parser) -> Bool {
    let start = p.pos
    while p.pos < p.src.len() and p.src[p.pos].is_digit() { p.pos = p.pos + 1 }
    p.pos > start
}

fn parse_number(mut p: Parser) -> ParseResult {
    let start = p.pos
    let _ = p.consume(BYTE_MINUS)
    if p.consume(BYTE_0) {
        if p.pos < p.src.len() and p.src[p.pos].is_digit() {
            return #JsonError("leading zero at byte {start}")
        }
    } else if not p.digits() {
        return #JsonError("invalid number at byte {start}")
    }

    let fraction = p.consume(BYTE_DOT)
    if fraction and not p.digits() {
        return #JsonError("expected digit after decimal point at byte {p.pos}")
    }
    let exponent = p.consume(BYTE_LOWER_E) or p.consume(BYTE_UPPER_E)
    if exponent {
        let _ = p.consume(BYTE_PLUS) or p.consume(BYTE_MINUS)
        if not p.digits() { return #JsonError("expected exponent digit at byte {p.pos}") }
    }

    // Only the JSON grammar above decides which tokens are legal. Parse
    // the original decimal once as Float if it cannot be stored as Int.
    let token = p.src.decode_text(start, p.pos)?
    if not fraction and not exponent {
        if let #Ok(i) = token.parse[Int]() { return #Ok(int_val(i)) }
    }
    match token.parse[Float]() {
        #Ok(x) => #Ok(float_val(x))
        #InvalidFloat(_) => #JsonError("number out of f64 range at byte {start}")
    }
}

fn literal(mut p: Parser, word: Str, value: Json) -> ParseResult {
    let start = p.pos
    for b in word.bytes() {
        if not p.consume(b) { return #JsonError("invalid literal at byte {start}") }
    }
    #Ok(value)
}

fn parse_array(mut p: Parser, depth: usize) -> ParseResult {
    let mut items = Vec.new[Json]()
    if p.consume(BYTE_RBRACKET) { return #Ok(array_val(items)) }
    loop {
        items.push(p.parse_value(depth)?)
        p.skip_ws()
        if p.consume(BYTE_RBRACKET) { return #Ok(array_val(items)) }
        if not p.consume(BYTE_COMMA) { return #JsonError("expected ',' or ']' at byte {p.pos}") }
    }
}

fn parse_object(mut p: Parser, depth: usize) -> ParseResult {
    let mut entries = Vec.new[(Str, Json)]()
    if p.consume(BYTE_RBRACE) { return #Ok(object_val(entries)) }
    // Preserve insertion order and overwrite duplicate keys at their first
    // position. The index avoids scanning every earlier key on each insert.
    let mut positions = Map.new[Str, usize]()
    loop {
        let key = p.parse_string()?
        p.skip_ws()
        if not p.consume(BYTE_COLON) { return #JsonError("expected ':' at byte {p.pos}") }
        let value = p.parse_value(depth)?
        let index = positions.get(key)
        if index == null {
            let _ = positions.insert(key, entries.len())
            entries.push((key, value))
        } else {
            entries[index] = (key, value)
        }
        p.skip_ws()
        if p.consume(BYTE_RBRACE) { return #Ok(object_val(entries)) }
        if not p.consume(BYTE_COMMA) { return #JsonError("expected ',' or '}' at byte {p.pos}") }
        p.skip_ws()
    }
}

fn parse_value(mut p: Parser, depth: usize) -> ParseResult {
    p.skip_ws()
    if p.pos == p.src.len() { return #JsonError("unexpected end of JSON input at byte {p.pos}") }
    match p.src[p.pos] {
        BYTE_LOWER_N => p.literal("null", null_val())
        BYTE_LOWER_T => p.literal("true", bool_val(true))
        BYTE_LOWER_F => p.literal("false", bool_val(false))
        BYTE_QUOTE => #Ok(str_val(p.parse_string()?))
        BYTE_LBRACKET | BYTE_LBRACE => {
            if depth >= MAX_DEPTH {
                return #JsonError("maximum JSON nesting depth exceeded at byte {p.pos}")
            }
            let array = p.src[p.pos] == BYTE_LBRACKET
            p.pos = p.pos + 1
            p.skip_ws()
            if array { p.parse_array(depth + 1) } else { p.parse_object(depth + 1) }
        }
        b if b == BYTE_MINUS or b.is_digit() => p.parse_number()
        _ => #JsonError("unexpected character at byte {p.pos}")
    }
}

/// Parse an RFC 8259 JSON byte array. Errors report original UTF-8 byte positions.
pub fn parse_bytes(src: Array[u8]) -> ParseResult {
    let mut p = Parser { src: src, pos: 0 }
    let value = p.parse_value(0)?
    p.skip_ws()
    if p.pos != src.len() { return #JsonError("unexpected trailing content at byte {p.pos}") }
    #Ok(value)
}

/// Parse an RFC 8259 JSON string into a `Json` value.
pub fn parse(input: Str) -> ParseResult { parse_bytes(input.as_bytes()) }

// Serializer

// char_indices gives byte offsets for copying whole UTF-8 runs. Every
// character requiring an escape is ASCII and occupies exactly one byte.
fn write_string(mut out: Buffer, value: Str) {
    out.push(BYTE_QUOTE)
    let data = value.as_bytes()
    let mut run: usize = 0
    for (i, c) in value.char_indices() {
        if c >= ' ' and c != '"' and c != '\\' { continue }
        if i > run { out.extend_from_array(data.section(run, i)) }
        match c {
            '"' => out.extend_from_array(b"\\\"")
            '\\' => out.extend_from_array(b"\\\\")
            '\u{8}' => out.extend_from_array(b"\\b")
            '\u{c}' => out.extend_from_array(b"\\f")
            '\n' => out.extend_from_array(b"\\n")
            '\r' => out.extend_from_array(b"\\r")
            '\t' => out.extend_from_array(b"\\t")
            _ => {
                let hex = b"0123456789abcdef"
                let byte: usize = data[i]
                out.extend_from_array(b"\\u00")
                out.push(hex[byte / 16])
                out.push(hex[byte % 16])
            }
        }
        run = i + 1
    }
    if run < data.len() { out.extend_from_array(data.section(run, data.len())) }
    out.push(BYTE_QUOTE)
}

fn finite(x: f64) -> Bool {
    x >= (0.0 - MAX_FINITE_F64) and x <= MAX_FINITE_F64
}

// Keep whole-valued floats distinguishable from integers on a round trip.
fn write_float(mut out: Buffer, x: f64) {
    if not x.finite() {
        out.extend_from_array(b"null")
        return
    }
    let text = x.to_str()
    out.push_str(text)
    for c in text {
        if c == '.' or c == 'e' or c == 'E' { return }
    }
    out.extend_from_array(b".0")
}

fn newline(mut out: Buffer, indent: usize, level: usize) {
    if indent == 0 { return }
    out.push(BYTE_LF)
    for _ in 0..(indent * level) { out.push(BYTE_SPACE) }
}

fn write_value(mut out: Buffer, value: Json, indent: usize, level: usize) {
    match value {
        Json(#Null) => out.extend_from_array(b"null")
        Json(#Bool(true)) => out.extend_from_array(b"true")
        Json(#Bool(false)) => out.extend_from_array(b"false")
        Json(#Int(n)) => out.push_str(n.to_str())
        Json(#Float(x)) => out.write_float(x)
        Json(#Str(s)) => out.write_string(s)
        Json(#Array(items)) => {
            out.push(BYTE_LBRACKET)
            for i in 0..items.len() {
                if i > 0 { out.push(BYTE_COMMA) }
                out.newline(indent, level + 1)
                out.write_value(items[i], indent, level + 1)
            }
            if not items.is_empty() { out.newline(indent, level) }
            out.push(BYTE_RBRACKET)
        }
        Json(#Object(entries)) => {
            out.push(BYTE_LBRACE)
            for i in 0..entries.len() {
                if i > 0 { out.push(BYTE_COMMA) }
                out.newline(indent, level + 1)
                let (key, item) = entries[i]
                out.write_string(key)
                out.push(BYTE_COLON)
                if indent > 0 { out.push(BYTE_SPACE) }
                out.write_value(item, indent, level + 1)
            }
            if not entries.is_empty() { out.newline(indent, level) }
            out.push(BYTE_RBRACE)
        }
    }
}

/// Serialize compact RFC 8259 JSON. Non-finite floats serialize as `null`.
pub fn stringify(val: Json) -> Str { stringify_pretty(val, 0) }

/// Indent each level by `indent` spaces. Zero selects compact output.
/// Non-finite floats serialize as `null`.
pub fn stringify_pretty(val: Json, indent: usize) -> Str {
    let mut out = Buffer.with_capacity(64)
    out.write_value(val, indent, 0)
    match out.to_str_utf8() {
        #Ok(s) => s
        #InvalidUtf8(_) => panic("invalid JSON writer output")
    }
}

// Typed structural codecs

/// Project a structural value into a JSON tree in canonical field order.
pub fn to_value[T](value: T) -> CodecResult[Json] {
    meta.dispatch[T](value, {
        lift: ToJson, unit: encode_unit, bool: encode_bool,
        str: encode_str, i8: encode_i8,
        i16: encode_i16, i32: encode_i32, i64: encode_i64,
        i128: encode_i128, isize: encode_isize, u8: encode_u8,
        u16: encode_u16, u32: encode_u32, u64: encode_u64,
        u128: encode_u128, usize: encode_usize, f32: encode_f32,
        f64: encode_f64, nullable: encode_nullable, dyn_array: encode_dyn_array,
        array: encode_fixed, record: encode_record, tuple: encode_tuple,
        variant: encode_variant, newtype: encode_newtype
    })
}

/// Construct T from JSON. Missing nullable fields become null. Extra keys are ignored.
pub fn from_value[T](value: Json) -> CodecResult[T] {
    meta.dispatch[T](value, {
        via: FromJson, unit: decode_unit, bool: decode_bool,
        str: decode_str, i8: decode_i8,
        i16: decode_i16, i32: decode_i32, i64: decode_i64,
        i128: decode_i128, isize: decode_isize, u8: decode_u8,
        u16: decode_u16, u32: decode_u32, u64: decode_u64,
        u128: decode_u128, usize: decode_usize, f32: decode_f32,
        f64: decode_f64, nullable: decode_nullable, dyn_array: decode_dyn_array,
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

/// Decode a UTF-8 byte array using the same rules as decode.
pub fn decode_bytes[T](src: Array[u8]) -> CodecResult[T] {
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

impl[T] ToJson for Vec[T] {
    fn to_json(self) -> Json {
        let mut items = Vec.with_capacity[Json](self.len())
        for i in 0..self.len() {
            items.push(to_json[T](self[i]))
        }
        array_val(items)
    }
}

impl[T] FromJson for Vec[T] {
    fn from_json(value: Json) -> CodecResult[Self] {
        decode_vec[T](value)
    }
}

impl ToJson for Buffer {
    fn to_json(self) -> Json {
        let mut items = Vec.with_capacity[Json](self.len())
        for i in 0..self.len() {
            items.push(int_val(self[i]))
        }
        array_val(items)
    }
}

impl FromJson for Buffer {
    fn from_json(value: Json) -> CodecResult[Self] {
        let items = decode_vec[u8](value)?
        #Ok(Buffer.from_vec(items))
    }
}

// Each field is visited at its concrete type. JSON chooses to retain its name.
fn object_entry[T](name: Str, index: usize, value: T) -> CodecResult[(Str, Json)] {
    let _ = index
    let tree = to_value(value)?
    #Ok((name, tree))
}

fn encode_record[T](value: T) -> CodecResult[Json] {
    let fields = meta.try_map_fields[(Str, Json)](value, object_entry)
    #Ok(object_val(Vec.from(fields)))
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
    #Ok(array_val(Vec.from(items)))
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

fn encode_dyn_array[T](value: Array[T]) -> CodecResult[Json] {
    let mut items = Vec.with_capacity[Json](value.len())
    for i in 0..value.len() {
        match to_value[T](value[i]) {
            #Ok(v) => items.push(v)
            #JsonError(e) => { return #JsonError("[{i}]: {e}") }
        }
    }
    #Ok(array_val(items))
}

fn decode_dyn_array[T](value: Json) -> CodecResult[Array[T]] {
    let items = decode_vec[T](value)?
    #Ok(items.to_array())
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

fn encode_str(value: Str) -> CodecResult[Json] { #Ok(str_val(value)) }
fn encode_bool(value: Bool) -> CodecResult[Json] { #Ok(bool_val(value)) }
fn encode_i64(value: Int) -> CodecResult[Json] { #Ok(int_val(value)) }

fn encode_f64(value: f64) -> CodecResult[Json] {
    if not value.finite() { return #JsonError("expected finite number") }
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
    if not v.finite() { return #JsonError("expected finite number") }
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
