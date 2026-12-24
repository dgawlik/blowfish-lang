//! Perceus RC `Str` runtime (`LANGUAGE.md §2.1, §3.1, §8.2`).
//!
//! This module implements Blowfish's immutable, UTF-8-validated `Str` representation and
//! the C-ABI entry points emitted by `bf-codegen::rt_abi`. Strings share the same
//! [`BfBufHeader`] backing layout as `Array[u8]` (`crates/bf-rt/src/array_rt.rs`), allowing
//! zero-copy header/RC helpers to operate across both types.
//!
//! # Memory Layout & RC Encoding
//! ```text
//! [ header: i64 | cap: usize | len: usize | utf8_bytes: u8[cap] ]
//! ```
//! - `header == 0`: immortal `.rodata` literal or [`empty_buf_ptr`] sentinel (zero heap
//!   allocation; `dup`/`drop` are no-ops).
//! - `header > 0`: thread-local inline non-atomic RC allocated via `mimalloc`
//!   (`header == 1` is uniquely owned).
//! - `header < 0`: shared-immutable atomic RC (even values) or tagged pointer to a
//!   weak-reference sidecar table (odd values); see [`crate::weak`].
//!
//! # Byte vs. Scalar Indexing
//! The buffer header (`cap`, `len`) and [`bf_rt_str_len`] always measure **UTF-8 bytes**.
//! Language-level `Str` operations (counting, indexing, slicing) operate on **Unicode
//! scalar values** (`char`) without altering the underlying FFI layout.
//!
//! # Key Sections
//! - **Pointer & Rust interop**: [`str_data_ptr`], [`str_data_ptr_mut`], [`str_as_rust`].
//! - **Allocation & RC lifecycle**: [`bf_alloc_str`], [`alloc_str_from_rust`],
//!   [`bf_rt_str_dup`], [`bf_rt_str_drop`].
//! - **Inspection, casing & iteration**: [`bf_rt_str_len`], [`bf_rt_str_char_count`],
//!   [`bf_rt_str_is_char_boundary`], [`bf_rt_char_is_whitespace`], [`bf_rt_str_case`],
//!   [`bf_rt_str_get`], [`bf_rt_str_index`], [`bf_rt_str_decode`], [`bf_rt_char_utf8_len`].
//! - **Slicing, concatenation, comparison & hashing**: [`bf_rt_str_slice`],
//!   [`bf_rt_str_concat`], [`bf_rt_str_eq`], [`bf_rt_str_cmp`], [`bf_rt_str_hash`].
//! - **Validation, parsing & I/O**: [`bf_rt_str_from_utf8`], [`bf_rt_int_parse`],
//!   [`bf_rt_float_parse`], [`bf_rt_print_bf_str`], [`bf_rt_panic_bf_str`].
//! - **Universal `to_str` formatters**: `bf_rt_*_to_str` routines for primitives, `char`,
//!   unit, and `null`.

use crate::hash::siphash_bytes;
use crate::mem::{BfBufHeader, BfHeader, bf_alloc, bf_free, bf_rt_rc_dup, empty_buf_ptr};
use std::io::{self, Write};
use std::ptr;

/// Byte offset from the start of a [`BfBufHeader`] to its inline payload bytes (`24` bytes).
const BUF_HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

/// Returns a read-only pointer to the inline payload bytes immediately following `s`.
///
/// Shared by both `Str` (UTF-8 bytes) and `Array[u8]` backing buffers.
///
/// # Safety
/// `s` must be a non-null pointer to a valid [`BfBufHeader`] allocation (or sentinel).
#[inline]
pub unsafe fn str_data_ptr(s: *const BfBufHeader) -> *const u8 {
    unsafe { (s as *const u8).add(BUF_HDR_SIZE) }
}

/// Returns a mutable pointer to the inline payload bytes immediately following `s`.
///
/// # Safety
/// `s` must be a non-null pointer to a uniquely owned, writable heap [`BfBufHeader`]
/// allocation—never an immortal `.rodata` literal or [`empty_buf_ptr`].
#[inline]
pub unsafe fn str_data_ptr_mut(s: *mut BfBufHeader) -> *mut u8 {
    unsafe { (s as *mut u8).add(BUF_HDR_SIZE) }
}

/// Returns the UTF-8 `&str` view of a live `Str` pointer.
///
/// Treats null pointers and zero-length buffers as `""`. If the backing bytes are not
/// valid UTF-8, returns `"<invalid utf-8>"` rather than panicking so diagnostic and
/// runtime helpers remain total.
///
/// # Safety
/// `s` must be null or point to a valid [`BfBufHeader`] whose `len` bytes remain
/// initialized and unmutated for lifetime `'a`.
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

/// Allocates a fresh `header = 1` Perceus `Str` copying `len` bytes from `ptr`
/// (`RUNTIME.md §7.2`).
///
/// Returns the immortal [`empty_buf_ptr`] sentinel without allocating when `len == 0`
/// or `ptr` is null. The allocation is exact-sized (`cap == len`).
///
/// # Safety
/// `ptr` must be valid for reads of `len` bytes when non-null and `len > 0`. Callers
/// constructing a `Str` are responsible for ensuring the copied bytes are valid UTF-8.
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

/// Allocates an owned Blowfish `Str` copying the UTF-8 contents of a Rust `&str`.
///
/// Returns the immortal [`empty_buf_ptr`] sentinel when `s` is empty.
pub fn alloc_str_from_rust(s: &str) -> *mut BfBufHeader {
    unsafe { bf_alloc_str(s.as_ptr(), s.len()) }
}

/// Retains one strong reference to a `Str` (or `Array[u8]` backing buffer).
///
/// Delegates to [`bf_rt_rc_dup`], so null pointers and immortal `.rodata` sentinels
/// (`header == 0`) are no-ops, thread-local objects increment inline, and shared/sidecar
/// objects retain atomically.
///
/// # Safety
/// `s` must be null or point to a live [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_dup(s: *mut BfBufHeader) {
    unsafe { bf_rt_rc_dup(s as *mut BfHeader) };
}

/// Drops one strong reference to a `Str` (or `Array[u8]` backing buffer).
///
/// Delegates to [`crate::weak::release`], which handles thread-local, shared atomic,
/// and sidecar-backed reference counts. When the last strong owner drops, frees
/// `BUF_HDR_SIZE + cap` bytes via [`bf_free`].
///
/// # Safety
/// `s` must be null or a valid [`BfBufHeader`] pointer representing an owned strong
/// reference (or an immortal `.rodata` sentinel).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_drop(s: *mut BfBufHeader) {
    if s.is_null() {
        return;
    }
    unsafe {
        crate::weak::release(s.cast(), || {
            let hdr = &*s;
            // Free using allocated `cap` rather than `len` because backing buffers shared
            // with `Bytes` or growable builders may have `len < cap`.
            let total = BUF_HDR_SIZE + hdr.cap;
            bf_free(s as *mut u8, total);
        });
    }
    // `header == 0` is immortal `.rodata` -> no-op.
}

/// Returns the byte length of `s`, or `0` if `s` is null.
///
/// # Safety
/// `s` must be null or point to a valid [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_len(s: *const BfBufHeader) -> usize {
    if s.is_null() { 0 } else { unsafe { (*s).len } }
}

/// Returns the number of Unicode scalar values (`char`s) in `s`.
///
/// The shared buffer header and [`bf_rt_str_len`] always count bytes; language-level
/// `Str` operations use scalar offsets without changing the FFI layout.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_char_count(s: *const BfBufHeader) -> usize {
    unsafe { str_as_rust(s) }.chars().count()
}

/// Checks whether byte offset `i` lies on a UTF-8 scalar boundary in `s`.
///
/// A valid UTF-8 string can be split anywhere except inside a continuation sequence
/// (`0b10xx_xxxx`). Inspecting only the requested byte keeps boundary walks linear.
/// Returns `1` for valid boundaries (including `i == len`, and `i == 0` for a null `s`)
/// and `0` otherwise.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_is_char_boundary(s: *const BfBufHeader, i: usize) -> u8 {
    let len = unsafe { bf_rt_str_len(s) };
    // In UTF-8, continuation bytes match `0b10xx_xxxx`; any other byte starts a scalar.
    // Checking `i == len` first also avoids dereferencing `s` when it is null and `i == 0`.
    u8::from(i == len || (i < len && unsafe { *str_data_ptr(s).add(i) } & 0xc0 != 0x80))
}

/// Returns `1` if `value` is a valid Unicode scalar value with the `White_Space`
/// property, or `0` otherwise (including out-of-range or surrogate code points).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_char_is_whitespace(value: u32) -> u8 {
    u8::from(char::from_u32(value).is_some_and(char::is_whitespace))
}

/// Converts the entire string `s` to Unicode uppercase (`upper != 0`) or lowercase
/// (`upper == 0`), returning a newly owned `Str`.
///
/// Whole-string casing preserves contextual mappings such as Greek final sigma and
/// expansions such as sharp S (`ß` -> `SS`).
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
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

/// Returns the Unicode scalar value at scalar index `index`, or `u32::MAX` if out of bounds.
///
/// `u32::MAX` lies outside the Unicode scalar range (`0..=0x10_FFFF`), leaving `U+0000`
/// representable without ambiguity.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_get(s: *const BfBufHeader, index: usize) -> u32 {
    unsafe { str_as_rust(s) }
        .chars()
        .nth(index)
        .map_or(u32::MAX, u32::from)
}

/// Returns the Unicode scalar value at scalar index `index`, panicking if out of bounds.
///
/// Aborts the process via [`crate::panic_str`] when `index` is at or past the scalar count.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_index(s: *const BfBufHeader, index: usize) -> u32 {
    let value = unsafe { bf_rt_str_get(s, index) };
    if value == u32::MAX {
        crate::panic_str(&format!("Str index out of bounds: index {index}"));
    }
    value
}

/// Decodes the single Unicode scalar value starting at byte offset `offset`.
///
/// Decodes only the next scalar so sequential iterator loops stay linear instead of
/// revalidating the trailing slice on every step. Bounds and UTF-8 lead/continuation bytes
/// are checked explicitly because an iterator record can be mutated by user code.
///
/// # Panics
/// Aborts the process via [`crate::panic_str`] if `offset >= len`, the byte at `offset`
/// is not a valid UTF-8 leading byte, or the slice does not begin with a complete valid
/// scalar.
///
/// # Safety
/// `s` must be null or point to a valid [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_decode(s: *const BfBufHeader, offset: usize) -> u32 {
    let len = unsafe { bf_rt_str_len(s) };
    if offset >= len {
        crate::panic_str("Str iterator out of bounds");
    }
    let ptr = unsafe { str_data_ptr(s).add(offset) };
    // Reject continuation bytes and overlong/out-of-range lead bytes (`0xc0`, `0xc1`, `0xf5..`).
    let width = match unsafe { *ptr } {
        ascii @ 0..=127 => return u32::from(ascii),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => crate::panic_str("invalid Str iterator offset"),
    };
    // Clamp the window to the remaining buffer length so `from_utf8` reports truncated
    // sequences safely without reading past the allocation.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, width.min(len - offset)) };
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.chars().next())
        .map_or_else(
            || crate::panic_str("invalid Str iterator offset"),
            u32::from,
        )
}

/// Returns the UTF-8 encoded byte length (`1..=4`) of Unicode scalar value `value`.
///
/// Aborts the process via [`crate::panic_str`] if `value` is not a valid Unicode scalar.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_char_utf8_len(value: u32) -> usize {
    char::from_u32(value).map_or_else(|| crate::panic_str("invalid Char"), char::len_utf8)
}

/// Extracts a substring by Unicode scalar indices in a single forward scan.
///
/// # Parameters
/// - `start`: inclusive starting scalar index.
/// - `end`: ending scalar index (ignored when `has_end == 0`).
/// - `has_end`: if `0`, slices through the end of `s`.
/// - `inclusive`: if non-zero (and `has_end != 0`), treats `end` as inclusive (`start..=end`);
///   otherwise exclusive (`start..end`).
///
/// # Returns
/// A retained pointer to `s` when the slice spans the entire non-null input, a newly
/// owned `Str` (or the non-null [`empty_buf_ptr`] sentinel for empty slices) on valid
/// bounds, or **null** if the bounds are out of range, reversed, or overflow `usize`.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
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
    // Advance `bounds` once to `start`, then continue from that iterator position to
    // locate `end` without rescanning from byte 0.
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
    // Avoid allocating when the slice covers the entire existing buffer.
    if lo == 0 && hi == text.len() && !s.is_null() {
        unsafe { bf_rt_str_dup(s.cast_mut()) };
        return s.cast_mut();
    }
    alloc_str_from_rust(&text[lo..hi])
}

/// Concatenates two borrowed `Str` values into an owned `Str`.
///
/// When either operand is empty or null, retains and returns the other operand directly
/// (or [`empty_buf_ptr`] if both are empty/null) without allocating. Aborts via
/// [`crate::panic_str`] on `usize` length overflow.
///
/// # Safety
/// `a` and `b` must each be null or point to a valid UTF-8 [`BfBufHeader`].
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

/// Compares two `Str` values for equality (`1` if equal, `0` otherwise).
///
/// Short-circuits on pointer identity before comparing UTF-8 contents.
///
/// # Safety
/// `a` and `b` must each be null or point to a valid UTF-8 [`BfBufHeader`].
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
///
/// # Safety
/// `a` and `b` must each be null or point to a valid UTF-8 [`BfBufHeader`].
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

/// Hashes the UTF-8 bytes of `s` with the process-wide SipHash-1-3 key.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_hash(s: *const BfBufHeader) -> u64 {
    let text = unsafe { str_as_rust(s) };
    siphash_bytes(text.as_bytes())
}

/// Copies the UTF-8 byte sequence of `s` into a freshly allocated `Array[u8]` buffer
/// (returning [`empty_buf_ptr`] without allocating when `s` is empty).
///
/// # Safety
/// `s` must be a valid `Str` buffer pointer or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_str_as_bytes(s: *const BfBufHeader) -> *mut BfBufHeader {
    if s.is_null() {
        return empty_buf_ptr();
    }
    let len = unsafe { (*s).len };
    if len == 0 {
        return empty_buf_ptr();
    }
    unsafe { crate::array_rt::alloc_u8_array(str_data_ptr(s), len) }
}

/// Validates a byte buffer slice as UTF-8 (`Str.from_utf8(b) -> [#Ok(Str) | #InvalidUtf8(usize)]`).
///
/// Returns `1` on `#Ok` (writing an owned `Str`, or [`empty_buf_ptr`] when `len == 0`, to
/// `*out_str`) or `0` on `#InvalidUtf8` (writing the byte index `valid_up_to` relative to
/// `offset` to `*out_err_idx`).
///
/// # Safety
/// `out_str` and `out_err_idx` must be valid writable pointers for the respective branch.
/// When `len > 0`, `buf` must be a valid [`BfBufHeader`] with at least `offset + len`
/// readable payload bytes.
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
///
/// Uses Rust's strict base-10 [`str::parse::<i64>`] grammar (no surrounding whitespace).
/// Returns `1` on `#Ok` (writing `*out_val`), or `0` on `#InvalidInt`.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`], and `out_val` must be a
/// valid writable `i64` slot when parsing succeeds.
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

/// Parses a finite IEEE-754 binary64 from `s` with a single rounding step, including
/// subnormals.
///
/// Rejects `NaN`, infinities, and malformed strings (returning `0` without writing
/// `*out_val`). Returns `1` on success after storing the value in `*out_val`. The JSON
/// lexer separately enforces the narrower JSON number grammar.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`], and `out_val` must be a
/// valid writable `f64` slot.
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

/// Prints a Blowfish `Str` followed by a newline and flushes the stream.
///
/// Writes to stdout when `is_err == 0` and to stderr otherwise. I/O errors are ignored.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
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

/// Fail-fast process-wide panic taking a Blowfish `Str` message.
///
/// Delegates to [`crate::panic_str`], which prints to stderr, flushes streams, and exits
/// with code `101` without unwinding.
///
/// # Safety
/// `s` must be null or point to a valid UTF-8 [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_panic_bf_str(s: *const BfBufHeader) -> ! {
    let text = unsafe { str_as_rust(s) };
    crate::panic_str(text)
}

// -----------------------------------------------------------------------------
// Universal `to_str` formatters (LANGUAGE.md §3.1)
// -----------------------------------------------------------------------------

/// Formats a signed 64-bit integer as an owned base-10 `Str`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_i64_to_str(val: i64) -> *mut BfBufHeader {
    alloc_str_from_rust(&val.to_string())
}

/// Formats an unsigned 64-bit integer as an owned base-10 `Str`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_u64_to_str(val: u64) -> *mut BfBufHeader {
    alloc_str_from_rust(&val.to_string())
}

/// Formats a signed 128-bit integer (passed as `(lo, hi)` `u64` words for C-ABI
/// portability) as an owned base-10 `Str`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_i128_to_str(lo: u64, hi: u64) -> *mut BfBufHeader {
    let v = (((hi as u128) << 64) | (lo as u128)) as i128;
    alloc_str_from_rust(&v.to_string())
}

/// Formats an unsigned 128-bit integer (passed as `(lo, hi)` `u64` words for C-ABI
/// portability) as an owned base-10 `Str`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_u128_to_str(lo: u64, hi: u64) -> *mut BfBufHeader {
    let v = ((hi as u128) << 64) | (lo as u128);
    alloc_str_from_rust(&v.to_string())
}

/// Formats a 32-bit IEEE-754 float as an owned `Str` using Rust's shortest round-trip
/// decimal formatting.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_f32_to_str(val: f32) -> *mut BfBufHeader {
    alloc_str_from_rust(&val.to_string())
}

/// Formats a 64-bit IEEE-754 float as an owned `Str` using Rust's shortest round-trip
/// decimal formatting.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_f64_to_str(val: f64) -> *mut BfBufHeader {
    alloc_str_from_rust(&val.to_string())
}

/// Formats a boolean byte (`0` -> `"false"`, non-zero -> `"true"`) as an owned `Str`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_bool_to_str(val: u8) -> *mut BfBufHeader {
    alloc_str_from_rust(if val != 0 { "true" } else { "false" })
}

/// Formats a Unicode scalar value as a single-character owned UTF-8 `Str`.
///
/// Substitutes the Unicode replacement character (`U+FFFD`) if `code` is not a valid
/// scalar value.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_char_to_str(code: u32) -> *mut BfBufHeader {
    let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
    let mut buf = [0u8; 4];
    alloc_str_from_rust(ch.encode_utf8(&mut buf))
}

/// Returns an owned `Str` containing `"()"`, the canonical representation of unit.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_unit_to_str() -> *mut BfBufHeader {
    alloc_str_from_rust("()")
}

/// Returns an owned `Str` containing `"null"`, the canonical representation of null.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_null_to_str() -> *mut BfBufHeader {
    alloc_str_from_rust("null")
}
