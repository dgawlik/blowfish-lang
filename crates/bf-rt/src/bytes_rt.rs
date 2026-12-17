//! `Bytes` runtime: 24-byte zero-copy sliceable view with Perceus CoW mutation (`LANGUAGE.md §3.1`).
//!
//! Value layout: `BfBytes { buf: *mut BfBufHeader, offset: usize, len: usize }` (24 bytes).
//! Backing buffer layout: `[ header: i64 | cap: usize | init_len: usize | data: u8[cap] ]`.
//!
//! In-Place vs CoW Rule:
//! Mutation runs in-place iff `buf.header == 1 && offset == 0 && len == buf.len` (`init_len`).
//! Otherwise (shared `header > 1`, `.rodata` `header == 0`, or sub-slice `offset > 0` / `len < init_len`),
//! CoW-clones only `[offset .. offset + len]` into a fresh `header == 1, offset == 0` buffer.

use crate::hash::siphash_bytes;
use crate::mem::{BfBufHeader, bf_alloc, bf_free, empty_buf_ptr};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, bf_rt_str_dup, str_data_ptr, str_data_ptr_mut};
use std::fmt::Write as _;
use std::ptr;

const BUF_HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

/// Unboxed 24-byte `Bytes` view handle (`buf == null` is the `Bytes?` null-pointer niche).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BfBytes {
    pub buf: *mut BfBufHeader,
    pub offset: usize,
    pub len: usize,
}

#[inline]
pub unsafe fn bytes_as_slice<'a>(b: &BfBytes) -> &'a [u8] {
    if b.len == 0 || b.buf.is_null() {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(str_data_ptr(b.buf).add(b.offset), b.len) }
}

/// Allocates a fresh `header = 1` backing byte buffer copying `len` bytes (`RUNTIME.md §7.2`).
///
/// # Safety
/// `ptr` must be valid for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_alloc_bytes(ptr: *const u8, len: usize) -> *mut BfBufHeader {
    if len == 0 || ptr.is_null() {
        return empty_buf_ptr();
    }
    let raw = unsafe { bf_alloc(BUF_HDR_SIZE + len, 8) };
    let hdr = raw as *mut BfBufHeader;
    unsafe {
        (*hdr).header = 1;
        (*hdr).cap = len;
        (*hdr).len = len;
        ptr::copy_nonoverlapping(ptr, raw.add(BUF_HDR_SIZE), len);
    }
    hdr
}

fn alloc_empty_bytes_buf(cap: usize) -> *mut BfBufHeader {
    if cap == 0 {
        return empty_buf_ptr();
    }
    let raw = unsafe { bf_alloc(BUF_HDR_SIZE + cap, 8) };
    let hdr = raw as *mut BfBufHeader;
    unsafe {
        (*hdr).header = 1;
        (*hdr).cap = cap;
        (*hdr).len = 0;
    }
    hdr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_new(out: *mut BfBytes) {
    unsafe {
        *out = BfBytes {
            buf: empty_buf_ptr(),
            offset: 0,
            len: 0,
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_with_capacity(cap: usize, out: *mut BfBytes) {
    unsafe {
        *out = BfBytes {
            buf: alloc_empty_bytes_buf(cap),
            offset: 0,
            len: 0,
        };
    }
}

/// Consumes an owned `Str` (or `Vec[u8]`) buffer zero-copy into a `Bytes` view.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_from_buf_owned(buf: *mut BfBufHeader, out: *mut BfBytes) {
    let b = if buf.is_null() { empty_buf_ptr() } else { buf };
    let len = unsafe { (*b).len };
    unsafe {
        *out = BfBytes {
            buf: b,
            offset: 0,
            len,
        };
    }
}

/// Copies `len` raw bytes from `ptr` into a fresh unique `Bytes` view (`Bytes.from([u8; N])`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_from_raw(
    ptr: *const u8,
    len: usize,
    out: *mut BfBytes,
) {
    let b = unsafe { bf_alloc_bytes(ptr, len) };
    unsafe {
        *out = BfBytes {
            buf: b,
            offset: 0,
            len,
        };
    }
}

/// Ensures `b` is a unique full-slice buffer with room for at least `extra` additional bytes.
/// Performs in-place growth when unique full-slice, or CoW-clones `[offset..offset+len]` otherwise.
unsafe fn ensure_unique_for_write(b: &mut BfBytes, extra: usize) {
    let needed = b
        .len
        .checked_add(extra)
        .unwrap_or_else(|| crate::panic_str("Bytes capacity overflow"));

    let init_len = unsafe { (*b.buf).len };
    let is_unique_full =
        unsafe { crate::weak::header(b.buf.cast()) } == 1 && b.offset == 0 && b.len == init_len;

    if is_unique_full {
        let hdr = unsafe { &*b.buf };
        if needed <= hdr.cap {
            return;
        }
        // In-place 1.5x geometric growth (min capacity 4).
        let grown = hdr.cap.saturating_add(hdr.cap / 2).max(4);
        let new_cap = needed.max(grown);
        let new_raw = unsafe { bf_alloc(BUF_HDR_SIZE + new_cap, 8) };
        let new_hdr = new_raw as *mut BfBufHeader;
        unsafe {
            (*new_hdr).header = 1;
            (*new_hdr).cap = new_cap;
            (*new_hdr).len = b.len;
            if b.len > 0 {
                ptr::copy_nonoverlapping(str_data_ptr(b.buf), new_raw.add(BUF_HDR_SIZE), b.len);
            }
            let old_total = BUF_HDR_SIZE + hdr.cap;
            bf_free(b.buf as *mut u8, old_total);
        }
        b.buf = new_hdr;
        return;
    }

    // CoW-clone ONLY `[offset .. offset + len]` into a fresh `header == 1, offset == 0` buffer.
    let new_cap = if needed == 0 {
        0
    } else if extra > 0 {
        needed.max(4)
    } else {
        needed
    };
    let new_buf = if new_cap == 0 {
        empty_buf_ptr()
    } else {
        let raw = unsafe { bf_alloc(BUF_HDR_SIZE + new_cap, 8) };
        let new_hdr = raw as *mut BfBufHeader;
        unsafe {
            (*new_hdr).header = 1;
            (*new_hdr).cap = new_cap;
            (*new_hdr).len = b.len;
            if b.len > 0 {
                ptr::copy_nonoverlapping(
                    str_data_ptr(b.buf).add(b.offset),
                    raw.add(BUF_HDR_SIZE),
                    b.len,
                );
            }
        }
        new_hdr
    };
    unsafe { bf_rt_str_drop(b.buf) };
    b.buf = new_buf;
    b.offset = 0;
}

/// $O(1)$ zero-copy slicing accepting all 6 range kinds (`LANGUAGE.md §3.1`).
/// Returns `1` on `#Ok(Bytes)` (writing `out`) or `0` on `#OutOfBounds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_slice(
    b: *const BfBytes,
    has_start: u8,
    start: usize,
    has_end: u8,
    end: usize,
    inclusive: u8,
    out: *mut BfBytes,
) -> u8 {
    let b = unsafe { &*b };
    let lo = if has_start != 0 { start } else { 0 };
    let hi = if has_end != 0 {
        if inclusive != 0 {
            match end.checked_add(1) {
                Some(h) => h,
                None => return 0,
            }
        } else {
            end
        }
    } else {
        b.len
    };
    if lo > hi || hi > b.len {
        return 0;
    }
    let new_len = hi - lo;
    let new_offset = b.offset + lo;
    unsafe {
        bf_rt_str_dup(b.buf);
        *out = BfBytes {
            buf: b.buf,
            offset: new_offset,
            len: new_len,
        };
    }
    1
}

/// Copies `[offset .. offset + len]` into an exact-size `header == 1, offset == 0` buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_compact(b: *const BfBytes, out: *mut BfBytes) {
    let b = unsafe { &*b };
    if b.len == 0 {
        unsafe { bf_rt_bytes_new(out) };
        return;
    }
    let slice = unsafe { bytes_as_slice(b) };
    let buf = unsafe { bf_alloc_bytes(slice.as_ptr(), slice.len()) };
    unsafe {
        *out = BfBytes {
            buf,
            offset: 0,
            len: slice.len(),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_get(b: *const BfBytes, idx: usize, out: *mut u8) -> u8 {
    let slice = unsafe { bytes_as_slice(&*b) };
    if let Some(&byte) = slice.get(idx) {
        unsafe { *out = byte };
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_index(b: *const BfBytes, idx: usize) -> u8 {
    let slice = unsafe { bytes_as_slice(&*b) };
    match slice.get(idx) {
        Some(&byte) => byte,
        None => crate::panic_str(&format!(
            "Bytes index out of bounds: index {idx} >= len {}",
            slice.len()
        )),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_set(b: *mut BfBytes, idx: usize, val: u8) {
    let b = unsafe { &mut *b };
    if idx >= b.len {
        crate::panic_str(&format!(
            "Bytes index out of bounds: index {idx} >= len {}",
            b.len
        ));
    }
    unsafe {
        ensure_unique_for_write(b, 0);
        *str_data_ptr_mut(b.buf).add(idx) = val;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_push(b: *mut BfBytes, val: u8) {
    let b = unsafe { &mut *b };
    unsafe {
        ensure_unique_for_write(b, 1);
        *str_data_ptr_mut(b.buf).add(b.len) = val;
        b.len += 1;
        (*b.buf).len = b.len;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_append(b: *mut BfBytes, other: *const BfBytes) {
    let b = unsafe { &mut *b };
    let other = unsafe { *other };
    if other.len == 0 {
        return;
    }
    // Keep `other.buf` alive across `ensure_unique_for_write` even if `b.buf == other.buf`.
    unsafe { bf_rt_str_dup(other.buf) };
    unsafe {
        ensure_unique_for_write(b, other.len);
        ptr::copy_nonoverlapping(
            str_data_ptr(other.buf).add(other.offset),
            str_data_ptr_mut(b.buf).add(b.len),
            other.len,
        );
        b.len += other.len;
        (*b.buf).len = b.len;
        bf_rt_str_drop(other.buf);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_clear(b: *mut BfBytes) {
    let b = unsafe { &mut *b };
    let init_len = unsafe { (*b.buf).len };
    if unsafe { crate::weak::header(b.buf.cast()) } == 1 && b.offset == 0 && b.len == init_len {
        // In-place clear preserves capacity and uniqueness (`LANGUAGE.md §3.1`).
        unsafe { (*b.buf).len = 0 };
        b.len = 0;
    } else {
        unsafe { bf_rt_str_drop(b.buf) };
        b.buf = empty_buf_ptr();
        b.offset = 0;
        b.len = 0;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_truncate(b: *mut BfBytes, new_len: usize) {
    let b = unsafe { &mut *b };
    if new_len >= b.len {
        return;
    }
    let init_len = unsafe { (*b.buf).len };
    if unsafe { crate::weak::header(b.buf.cast()) } == 1 && b.offset == 0 && b.len == init_len {
        // In-place truncate updates `buf.init_len` so subsequent push/append stays unique!
        unsafe { (*b.buf).len = new_len };
        b.len = new_len;
    } else if new_len == 0 {
        unsafe { bf_rt_str_drop(b.buf) };
        b.buf = empty_buf_ptr();
        b.offset = 0;
        b.len = 0;
    } else {
        // Shrink sub-slice view; any later mutation sees `len < init_len` or `header != 1` and CoW-clones.
        b.len = new_len;
    }
}

// -----------------------------------------------------------------------------
// Endian binary readers & writers (`LANGUAGE.md §3.1`)
// -----------------------------------------------------------------------------

macro_rules! def_bytes_reader {
    ($name:ident, $ty:ty, $size:expr, $conv:ident) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(b: *const BfBytes, off: usize, out: *mut $ty) -> u8 {
            let slice = unsafe { bytes_as_slice(&*b) };
            let Some(end) = off.checked_add($size) else {
                return 0;
            };
            if end > slice.len() {
                return 0;
            }
            let arr: [u8; $size] = slice[off..end].try_into().unwrap();
            unsafe { *out = <$ty>::$conv(arr) };
            1
        }
    };
}

def_bytes_reader!(bf_rt_bytes_read_u16_be, u16, 2, from_be_bytes);
def_bytes_reader!(bf_rt_bytes_read_u16_le, u16, 2, from_le_bytes);
def_bytes_reader!(bf_rt_bytes_read_u32_be, u32, 4, from_be_bytes);
def_bytes_reader!(bf_rt_bytes_read_u32_le, u32, 4, from_le_bytes);
def_bytes_reader!(bf_rt_bytes_read_u64_be, u64, 8, from_be_bytes);
def_bytes_reader!(bf_rt_bytes_read_u64_le, u64, 8, from_le_bytes);
def_bytes_reader!(bf_rt_bytes_read_f32_be, f32, 4, from_be_bytes);
def_bytes_reader!(bf_rt_bytes_read_f32_le, f32, 4, from_le_bytes);
def_bytes_reader!(bf_rt_bytes_read_f64_be, f64, 8, from_be_bytes);
def_bytes_reader!(bf_rt_bytes_read_f64_le, f64, 8, from_le_bytes);

macro_rules! def_bytes_writer {
    ($name:ident, $ty:ty, $size:expr, $conv:ident) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(b: *mut BfBytes, val: $ty) {
            let b = unsafe { &mut *b };
            let raw_bytes = val.$conv();
            unsafe {
                ensure_unique_for_write(b, $size);
                ptr::copy_nonoverlapping(
                    raw_bytes.as_ptr(),
                    str_data_ptr_mut(b.buf).add(b.len),
                    $size,
                );
                b.len += $size;
                (*b.buf).len = b.len;
            }
        }
    };
}

def_bytes_writer!(bf_rt_bytes_write_u16_be, u16, 2, to_be_bytes);
def_bytes_writer!(bf_rt_bytes_write_u16_le, u16, 2, to_le_bytes);
def_bytes_writer!(bf_rt_bytes_write_u32_be, u32, 4, to_be_bytes);
def_bytes_writer!(bf_rt_bytes_write_u32_le, u32, 4, to_le_bytes);
def_bytes_writer!(bf_rt_bytes_write_u64_be, u64, 8, to_be_bytes);
def_bytes_writer!(bf_rt_bytes_write_u64_le, u64, 8, to_le_bytes);

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_eq(a: *const BfBytes, b: *const BfBytes) -> u8 {
    let sa = unsafe { bytes_as_slice(&*a) };
    let sb = unsafe { bytes_as_slice(&*b) };
    if sa == sb { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_hash(b: *const BfBytes) -> u64 {
    let s = unsafe { bytes_as_slice(&*b) };
    siphash_bytes(s)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_to_str(b: *const BfBytes) -> *mut BfBufHeader {
    let s = unsafe { bytes_as_slice(&*b) };
    let mut out = String::with_capacity(s.len() * 2 + 3);
    out.push_str("b\"");
    for &byte in s {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7E => out.push(byte as char),
            _ => {
                let _ = write!(out, "\\x{byte:02x}");
            }
        }
    }
    out.push('"');
    alloc_str_from_rust(&out)
}
