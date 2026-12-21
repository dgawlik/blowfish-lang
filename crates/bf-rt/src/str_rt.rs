//! Perceus RC `Str` runtime (`LANGUAGE.md §2.1, §3.1, §8.2`).
//!
//! Memory layout: `[ header: i64 | cap: usize | len: usize | utf8_bytes: u8[cap] ]`.
//! - `header == 0`: immortal `.rodata` string literal (zero heap allocation; `dup`/`drop` no-op).
//! - `header > 0`: thread-local non-atomic RC allocated via `mimalloc`.

use crate::hash::siphash_bytes;
use crate::mem::{BfBufHeader, BfHeader, bf_alloc, bf_free, bf_rt_rc_dup, empty_buf_ptr};
use std::io::{self, Write};
use std::ptr;

const BUF_HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

#[inline]
pub unsafe fn str_data_ptr(s: *const BfBufHeader) -> *const u8 {
    unsafe { (s as *const u8).add(BUF_HDR_SIZE) }
}

#[inline]
pub unsafe fn str_data_ptr_mut(s: *mut BfBufHeader) -> *mut u8 {
    unsafe { (s as *mut u8).add(BUF_HDR_SIZE) }
}

/// Returns the UTF-8 `&str` view of a live `Str` pointer.
///
/// # Safety
/// `s` must be null or point to a valid `BfBufHeader` containing valid UTF-8.
pub unsafe fn str_as_rust<'a>(s: *const BfBufHeader) -> &'a str {
    if s.is_null() {
        return "";
    }
    let len = unsafe { (*s).len };
    if len == 0 {
        return "";
    }
    let bytes = unsafe { std::slice::from_raw_parts(str_data_ptr(s), len) };
    std::str::from_utf8(bytes).unwrap_or("<invalid utf-8>")
}

/// Allocates a fresh `header = 1` Perceus `Str` copying `len` UTF-8 bytes from `ptr`
/// (`RUNTIME.md §7.2`). Returns the immortal empty sentinel when `len == 0`.
///
/// # Safety
/// `ptr` must be valid for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_alloc_str(ptr: *const u8, len: usize) -> *mut BfBufHeader {
    if len == 0 || ptr.is_null() {
        return empty_buf_ptr();
    }
    let total = BUF_HDR_SIZE + len;
    let raw = unsafe { bf_alloc(total, 8) };
    let hdr = raw as *mut BfBufHeader;
    unsafe {
        (*hdr).header = 1;
        (*hdr).cap = len;
        (*hdr).len = len;
        ptr::copy_nonoverlapping(ptr, raw.add(BUF_HDR_SIZE), len);
    }
    hdr
}

/// Helper to allocate a Blowfish `Str` from a Rust `&str`.
pub fn alloc_str_from_rust(s: &str) -> *mut BfBufHeader {
    unsafe { bf_alloc_str(s.as_ptr(), s.len()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_dup(s: *mut BfBufHeader) {
    unsafe { bf_rt_rc_dup(s as *mut BfHeader) };
}

/// Drops one strong reference to a `Str` (or `Bytes` backing buffer).
///
/// # Safety
/// `s` must be null or a valid `BfBufHeader` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_drop(s: *mut BfBufHeader) {
    if s.is_null() {
        return;
    }
    unsafe {
        crate::weak::release(s.cast(), || {
            let hdr = &*s;
            let total = BUF_HDR_SIZE + hdr.cap;
            bf_free(s as *mut u8, total);
        });
    }
    // `header == 0` is immortal `.rodata` -> no-op.
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_len(s: *const BfBufHeader) -> usize {
    if s.is_null() { 0 } else { unsafe { (*s).len } }
}

// The shared buffer header and bf_rt_str_len always count bytes. Language
// operations on Str use scalar offsets without changing the FFI layout.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_char_count(s: *const BfBufHeader) -> usize {
    unsafe { str_as_rust(s) }.chars().count()
}

/// A valid UTF-8 string can be split anywhere except inside a continuation
/// sequence. Inspect only the requested byte so a boundary walk stays linear.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_is_char_boundary(s: *const BfBufHeader, i: usize) -> u8 {
    let len = unsafe { bf_rt_str_len(s) };
    u8::from(i == len || (i < len && unsafe { *str_data_ptr(s).add(i) } & 0xc0 != 0x80))
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_char_is_whitespace(value: u32) -> u8 {
    u8::from(char::from_u32(value).is_some_and(char::is_whitespace))
}

/// Whole-string casing preserves contextual mappings such as Greek final
/// sigma and expansions such as sharp S. The result owns its UTF-8 buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_case(s: *const BfBufHeader, upper: u8) -> *mut BfBufHeader {
    let text = unsafe { str_as_rust(s) };
    let mapped = if upper != 0 {
        text.to_uppercase()
    } else {
        text.to_lowercase()
    };
    alloc_str_from_rust(&mapped)
}

/// u32::MAX is outside the Unicode scalar range, leaving U+0000 available.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_get(s: *const BfBufHeader, index: usize) -> u32 {
    unsafe { str_as_rust(s) }
        .chars()
        .nth(index)
        .map_or(u32::MAX, u32::from)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_index(s: *const BfBufHeader, index: usize) -> u32 {
    let value = unsafe { bf_rt_str_get(s, index) };
    if value == u32::MAX {
        crate::panic_str(&format!("Str index out of bounds: index {index}"));
    }
    value
}

/// Decode just the next scalar. Revalidating the remaining string on every
/// step would make a sequential loop quadratic. Check the cursor as well,
/// since an iterator record can be modified by the program.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_decode(s: *const BfBufHeader, offset: usize) -> u32 {
    let len = unsafe { bf_rt_str_len(s) };
    if offset >= len {
        crate::panic_str("Str iterator out of bounds");
    }
    let ptr = unsafe { str_data_ptr(s).add(offset) };
    let width = match unsafe { *ptr } {
        ascii @ 0..=127 => return u32::from(ascii),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => crate::panic_str("invalid Str iterator offset"),
    };
    let bytes = unsafe { std::slice::from_raw_parts(ptr, width.min(len - offset)) };
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.chars().next())
        .map_or_else(
            || crate::panic_str("invalid Str iterator offset"),
            u32::from,
        )
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_char_utf8_len(value: u32) -> usize {
    char::from_u32(value).map_or_else(|| crate::panic_str("invalid Char"), char::len_utf8)
}

/// Translate character boundaries to byte offsets in a single forward scan.
/// A null result denotes invalid bounds. Empty strings have a non-null sentinel.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_slice(
    s: *const BfBufHeader,
    start: usize,
    end: usize,
    has_end: u8,
    inclusive: u8,
) -> *mut BfBufHeader {
    let text = unsafe { str_as_rust(s) };
    let mut bounds = text.char_indices().map(|(i, _)| i).chain([text.len()]);
    let Some(lo) = bounds.nth(start) else {
        return ptr::null_mut();
    };
    let hi = if has_end == 0 {
        text.len()
    } else {
        let Some(end) = end.checked_add(usize::from(inclusive != 0)) else {
            return ptr::null_mut();
        };
        match end.checked_sub(start) {
            Some(0) => lo,
            Some(n) => match bounds.nth(n - 1) {
                Some(i) => i,
                None => return ptr::null_mut(),
            },
            None => return ptr::null_mut(),
        }
    };
    if lo == 0 && hi == text.len() && !s.is_null() {
        unsafe { bf_rt_str_dup(s.cast_mut()) };
        return s.cast_mut();
    }
    alloc_str_from_rust(&text[lo..hi])
}

/// Concatenates two borrowed `Str` values into a fresh owned `Str`.
///
/// # Safety
/// `a` and `b` must be valid `BfBufHeader` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_concat(
    a: *mut BfBufHeader,
    b: *mut BfBufHeader,
) -> *mut BfBufHeader {
    let a_len = if a.is_null() { 0 } else { unsafe { (*a).len } };
    let b_len = if b.is_null() { 0 } else { unsafe { (*b).len } };
    if a_len == 0 {
        unsafe { bf_rt_str_dup(b) };
        return if b.is_null() { empty_buf_ptr() } else { b };
    }
    if b_len == 0 {
        unsafe { bf_rt_str_dup(a) };
        return a;
    }
    let total_len = a_len
        .checked_add(b_len)
        .unwrap_or_else(|| crate::panic_str("string concatenation length overflow"));
    let raw = unsafe { bf_alloc(BUF_HDR_SIZE + total_len, 8) };
    let hdr = raw as *mut BfBufHeader;
    unsafe {
        (*hdr).header = 1;
        (*hdr).cap = total_len;
        (*hdr).len = total_len;
        ptr::copy_nonoverlapping(str_data_ptr(a), raw.add(BUF_HDR_SIZE), a_len);
        ptr::copy_nonoverlapping(str_data_ptr(b), raw.add(BUF_HDR_SIZE + a_len), b_len);
    }
    hdr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_eq(a: *const BfBufHeader, b: *const BfBufHeader) -> u8 {
    if ptr::eq(a, b) {
        return 1;
    }
    let sa = unsafe { str_as_rust(a) };
    let sb = unsafe { str_as_rust(b) };
    if sa == sb { 1 } else { 0 }
}

/// Lexicographical UTF-8 comparison (`-1` if `a < b`, `0` if `a == b`, `1` if `a > b`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_cmp(a: *const BfBufHeader, b: *const BfBufHeader) -> i32 {
    let sa = unsafe { str_as_rust(a) };
    let sb = unsafe { str_as_rust(b) };
    match sa.cmp(sb) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_hash(s: *const BfBufHeader) -> u64 {
    let text = unsafe { str_as_rust(s) };
    siphash_bytes(text.as_bytes())
}

/// Validates a `Bytes` slice as UTF-8 (`Str.from_utf8(b) -> [#Ok(Str) | #InvalidUtf8(usize)]`).
/// Returns `1` on `#Ok` (writing owned `Str` to `*out_str`) or `0` on `#InvalidUtf8` (writing byte index to `*out_err_idx`).
///
/// # Safety
/// `buf`, `out_str`, and `out_err_idx` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_from_utf8(
    buf: *const BfBufHeader,
    offset: usize,
    len: usize,
    out_str: *mut *mut BfBufHeader,
    out_err_idx: *mut usize,
) -> u8 {
    if len == 0 {
        unsafe { *out_str = empty_buf_ptr() };
        return 1;
    }
    let bytes = unsafe { std::slice::from_raw_parts(str_data_ptr(buf).add(offset), len) };
    match std::str::from_utf8(bytes) {
        Ok(valid) => {
            unsafe { *out_str = alloc_str_from_rust(valid) };
            1
        }
        Err(err) => {
            unsafe { *out_err_idx = err.valid_up_to() };
            0
        }
    }
}

/// Parses an `Int` (`i64`) from a `Str` (`Int.parse(raw) -> [#Ok(Int) | #InvalidInt(Str)]`).
/// Returns `1` on `#Ok` (writing `*out_val`), `0` on `#InvalidInt`.
///
/// # Safety
/// `s` and `out_val` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_int_parse(s: *const BfBufHeader, out_val: *mut i64) -> u8 {
    let text = unsafe { str_as_rust(s) };
    match text.parse::<i64>() {
        Ok(v) => {
            unsafe { *out_val = v };
            1
        }
        Err(_) => 0,
    }
}

/// Parse a finite binary64 with a single rounding step, including subnormals.
/// The JSON lexer separately enforces the narrower JSON number grammar.
///
/// # Safety
/// `s` must reference a live Str and `out_val` a writable f64 slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_float_parse(s: *const BfBufHeader, out_val: *mut f64) -> u8 {
    if let Ok(value) = unsafe { str_as_rust(s) }.parse::<f64>()
        && value.is_finite()
    {
        unsafe { *out_val = value };
        return 1;
    }
    0
}

/// Prints a Blowfish `Str` followed by newline (`is_err == 0` -> stdout, `!= 0` -> stderr).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_print_bf_str(is_err: u8, s: *const BfBufHeader) {
    let text = unsafe { str_as_rust(s) };
    if is_err != 0 {
        let _ = writeln!(io::stderr(), "{text}");
        let _ = io::stderr().flush();
    } else {
        let _ = writeln!(io::stdout(), "{text}");
        let _ = io::stdout().flush();
    }
}

/// Fail-fast process-wide panic taking a Blowfish `Str`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_panic_bf_str(s: *const BfBufHeader) -> ! {
    let text = unsafe { str_as_rust(s) };
    crate::panic_str(text)
}

// -----------------------------------------------------------------------------
// Universal `to_str` formatters (LANGUAGE.md §3.1)
// -----------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_i64_to_str(val: i64) -> *mut BfBufHeader {
    alloc_str_from_rust(&val.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_u64_to_str(val: u64) -> *mut BfBufHeader {
    alloc_str_from_rust(&val.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_i128_to_str(lo: u64, hi: u64) -> *mut BfBufHeader {
    let v = (((hi as u128) << 64) | (lo as u128)) as i128;
    alloc_str_from_rust(&v.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_u128_to_str(lo: u64, hi: u64) -> *mut BfBufHeader {
    let v = ((hi as u128) << 64) | (lo as u128);
    alloc_str_from_rust(&v.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_f32_to_str(val: f32) -> *mut BfBufHeader {
    alloc_str_from_rust(&val.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_f64_to_str(val: f64) -> *mut BfBufHeader {
    alloc_str_from_rust(&val.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_bool_to_str(val: u8) -> *mut BfBufHeader {
    alloc_str_from_rust(if val != 0 { "true" } else { "false" })
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_char_to_str(code: u32) -> *mut BfBufHeader {
    let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
    let mut buf = [0u8; 4];
    alloc_str_from_rust(ch.encode_utf8(&mut buf))
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_unit_to_str() -> *mut BfBufHeader {
    alloc_str_from_rust("()")
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_null_to_str() -> *mut BfBufHeader {
    alloc_str_from_rust("null")
}
