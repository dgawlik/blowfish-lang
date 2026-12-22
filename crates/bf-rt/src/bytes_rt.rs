//! `Bytes` runtime: 24-byte zero-copy sliceable byte view with Perceus CoW mutation (`LANGUAGE.md §3.1`).
//!
//! # Memory Layout
//! - Value handle: `BfBytes { buf: *mut BfBufHeader, offset: usize, len: usize }` (24 bytes,
//!   `#[repr(C)]`). A null `buf` pointer is reserved as the `Bytes?` optional niche; empty values
//!   instead point to the non-null immortal [`EMPTY_BUF_SENTINEL`](crate::mem::EMPTY_BUF_SENTINEL).
//! - Backing buffer: `[ header: i64 | cap: usize | init_len: usize | data: u8[cap] ]`, shared with
//!   `Str` and `Vec[u8]` so refcount operations reuse [`bf_rt_str_dup`] and [`bf_rt_str_drop`].
//!
//! # Reference-Count & CoW Invariant
//! Buffer headers follow the biased Perceus RC encoding read via [`crate::weak::header`]:
//! - `header == 1`: uniquely owned thread-local buffer.
//! - `header > 1`: shared thread-local buffer.
//! - `header == 0`: immortal static `.rodata` sentinel (never mutated or freed).
//! - `header < 0`: shared-immutable atomic or sidecar-table refcount (never mutated in place).
//!
//! Mutation runs in-place **if and only if** `header == 1 && offset == 0 && len == buf.len`
//! (`init_len`). In every other case (shared buffer, immortal `.rodata`, atomic/sidecar RC, or
//! sub-slice with `offset > 0` or `len < init_len`), the backing buffer is left untouched and
//! mutation CoW-clones only the visible window `[offset .. offset + len]` into a fresh
//! `header == 1, offset == 0` buffer.
//!
//! # ABI Conventions
//! All `#[unsafe(no_mangle)] extern "C"` functions form the runtime ABI consumed by generated
//! code (`bf-codegen::rt_abi`). Operations returning `Bytes` write through an `out: *mut BfBytes`
//! out-pointer; fallible operations return `u8` (`1` for success / `#Ok`, `0` for out-of-bounds /
//! `#OutOfBounds`). Unrecoverable errors (index out of bounds, capacity overflow, OOM) terminate
//! the process via [`crate::panic_str`] with exit code `101`.

use crate::hash::siphash_bytes;
use crate::mem::{BfBufHeader, bf_alloc, bf_free, empty_buf_ptr};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, bf_rt_str_dup, str_data_ptr, str_data_ptr_mut};
use std::fmt::Write as _;
use std::ptr;

/// Byte size of the 24-byte [`BfBufHeader`] prefix preceding the raw byte payload.
const BUF_HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

/// Unboxed 24-byte `Bytes` view handle (`buf == null` is the `Bytes?` null-pointer niche).
///
/// Collaborators pass `BfBytes` by pointer across the C ABI. The visible byte sequence is
/// `buf.data[offset .. offset + len]`; non-empty views must satisfy
/// `offset + len <= (*buf).len <= (*buf).cap`. When `buf` is non-null, ownership of one strong
/// reference to `buf` is governed by [`bf_rt_str_dup`] and [`bf_rt_str_drop`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BfBytes {
    /// Backing Perceus RC buffer header, or null solely to represent the `Bytes?` `None` niche.
    pub buf: *mut BfBufHeader,
    /// Start byte offset of this view relative to the backing buffer's payload start.
    pub offset: usize,
    /// Number of bytes visible through this view.
    pub len: usize,
}

/// Borrows the visible `[offset .. offset + len]` window of `b` as a Rust byte slice.
///
/// Returns an empty slice when `b.len == 0` or `b.buf` is null (the `Bytes?` niche).
///
/// # Safety
/// - When `b.len > 0` and `b.buf` is non-null, `b.buf` must point to a valid [`BfBufHeader`]
///   whose payload remains allocated and unmutated for lifetime `'a`.
/// - `b.offset + b.len` must not exceed the backing buffer's allocated capacity.
#[inline]
pub unsafe fn bytes_as_slice<'a>(b: &BfBytes) -> &'a [u8] {
    if b.len == 0 || b.buf.is_null() {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(str_data_ptr(b.buf).add(b.offset), b.len) }
}

/// Allocates a fresh `header = 1` backing byte buffer copying `len` bytes (`RUNTIME.md §7.2`).
///
/// Returns the immortal [`empty_buf_ptr`] sentinel without allocating when `len == 0` or `ptr` is
/// null. Otherwise the returned buffer has exact capacity and initialized length equal to `len`.
///
/// # Safety
/// - `ptr` must be valid for reads of `len` bytes when `len > 0` and `ptr` is non-null.
/// - The caller owns the returned strong reference and must pair it with [`bf_rt_str_drop`]
///   (unless it is the immortal empty sentinel, for which drop is a no-op).
///
/// # Panics
/// Aborts the process via [`bf_alloc`] / [`crate::panic_str`] on out-of-memory.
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

/// Allocates a fresh uniquely owned (`header = 1`) backing buffer with `cap` bytes of capacity
/// and initialized length `0`.
///
/// Returns the immortal [`empty_buf_ptr`] sentinel without allocating when `cap == 0`.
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

/// Initializes `out` to an empty `Bytes` view backed by the immortal empty sentinel.
///
/// # Safety
/// `out` must be a valid, writable pointer to an uninitialized or overwritten [`BfBytes`].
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

/// Initializes `out` to an empty `Bytes` view pre-allocated with capacity for at least `cap` bytes.
///
/// When `cap == 0`, no heap allocation is performed and the view references the immortal empty
/// sentinel.
///
/// # Safety
/// `out` must be a valid, writable pointer to a [`BfBytes`].
///
/// # Panics
/// Aborts the process via [`bf_alloc`] / [`crate::panic_str`] on out-of-memory.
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
///
/// Transfers ownership of `buf` into `out` without copying bytes or adjusting the reference count.
/// If `buf` is null, `out` receives the immortal empty sentinel so the `Bytes?` niche stays
/// reserved for actual `None` values.
///
/// # Safety
/// - `buf` must be null or an owned strong reference to a valid [`BfBufHeader`] whose payload is
///   initialized for `(*buf).len` bytes.
/// - `out` must be a valid, writable pointer to a [`BfBytes`].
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
///
/// Produces an exact-capacity `header = 1, offset = 0` view (or the immortal empty sentinel when
/// `len == 0` or `ptr` is null).
///
/// # Safety
/// - `ptr` must be valid for reads of `len` bytes when `len > 0` and `ptr` is non-null.
/// - `out` must be a valid, writable pointer to a [`BfBytes`].
///
/// # Panics
/// Aborts the process via [`bf_alloc`] / [`crate::panic_str`] on out-of-memory.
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

/// Ensures `b` is a uniquely owned, full-slice buffer with room for at least `extra` additional
/// bytes.
///
/// When `b` already satisfies `header == 1 && offset == 0 && len == buf.len`, it is reused in
/// place (growing geometrically by 1.5x with a minimum capacity of 4 if `len + extra > cap`).
/// Otherwise, only the visible window `[offset .. offset + len]` is CoW-cloned into a fresh
/// `header == 1, offset = 0` buffer, dropping the previous reference via [`bf_rt_str_drop`].
///
/// # Safety
/// `b.buf` must be a non-null, valid [`BfBufHeader`] pointer representing an owned reference
/// (or the immortal empty sentinel).
///
/// # Panics
/// Aborts the process via [`crate::panic_str`] if `b.len + extra` overflows `usize` or if
/// allocation fails.
unsafe fn ensure_unique_for_write(b: &mut BfBytes, extra: usize) {
    let needed = b
        .len
        .checked_add(extra)
        .unwrap_or_else(|| crate::panic_str("Bytes capacity overflow"));

    let init_len = unsafe { (*b.buf).len };
    // Use `weak::header` (acquire load) so checking uniqueness is race-free even when a shared
    // inline RC is concurrently transitioning or pointing to read-only `.rodata`.
    let is_unique_full =
        unsafe { crate::weak::header(b.buf.cast()) } == 1 && b.offset == 0 && b.len == init_len;

    if is_unique_full {
        let hdr = unsafe { &*b.buf };
        if needed <= hdr.cap {
            return;
        }
        // In-place 1.5x geometric growth (min capacity 4) amortizes repeated appends while keeping
        // memory overhead lower than 2x doubling.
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
    // Growing operations (`extra > 0`) round up to at least 4 bytes to avoid thrashing on tiny
    // buffers; fixed-size writes (`extra == 0`, e.g. `set`) allocate exact `needed`.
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
///
/// The range bounds are encoded with flag bytes:
/// - `has_start != 0`: lower bound is `start`; otherwise `0`.
/// - `has_end != 0`: upper bound is `end` (or `end + 1` when `inclusive != 0`); otherwise `b.len`.
///
/// On success, increments the backing buffer's refcount via [`bf_rt_str_dup`], writes a new
/// sub-view sharing `b.buf` to `out`, and returns `1` (`#Ok(Bytes)`). Returns `0`
/// (`#OutOfBounds`) without writing `out` or adjusting refcounts when `lo > hi`, `hi > b.len`,
/// or `end + 1` overflows `usize`.
///
/// # Safety
/// - `b` must be a valid pointer to a live [`BfBytes`].
/// - `out` must be a valid, writable pointer to a [`BfBytes`].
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
            // Checked add rejects `..=usize::MAX` as out of bounds instead of wrapping to 0.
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
///
/// Sheds any unreferenced prefix/suffix bytes and spare capacity retained by slicing or prior
/// growth. Returns an empty sentinel view when `b.len == 0`. Does not consume or drop `b`.
///
/// # Safety
/// - `b` must be a valid pointer to a live [`BfBytes`].
/// - `out` must be a valid, writable pointer to a [`BfBytes`].
///
/// # Panics
/// Aborts the process via [`bf_alloc`] / [`crate::panic_str`] on out-of-memory.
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

/// Performs a bounds-checked read of the byte at `idx`.
///
/// Writes the byte to `out` and returns `1` when `idx < b.len`; returns `0` without writing `out`
/// when `idx` is out of bounds.
///
/// # Safety
/// - `b` must be a valid pointer to a live [`BfBytes`].
/// - `out` must be a valid, writable pointer to a `u8`.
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

/// Reads the byte at `idx`, aborting on out-of-bounds access.
///
/// # Safety
/// `b` must be a valid pointer to a live [`BfBytes`].
///
/// # Panics
/// Aborts the process via [`crate::panic_str`] if `idx >= b.len`.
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

/// Overwrites the byte at `idx` with `val`, CoW-cloning if `b` is not a unique full-slice view.
///
/// # Safety
/// `b` must be a valid, mutable pointer to a live [`BfBytes`] with a non-null `buf`.
///
/// # Panics
/// Aborts the process via [`crate::panic_str`] if `idx >= b.len` or on allocation failure.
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

/// Appends a single byte `val` to the end of `b`.
///
/// Mutates in place when `b` is uniquely owned and full-slice (growing geometrically if needed),
/// otherwise CoW-clones `[offset .. offset + len]` first. Updates both `b.len` and
/// `(*b.buf).len` (`init_len`) so subsequent mutations remain eligible for in-place execution.
///
/// # Safety
/// `b` must be a valid, mutable pointer to a live [`BfBytes`] with a non-null `buf`.
///
/// # Panics
/// Aborts the process via [`crate::panic_str`] on length overflow or allocation failure.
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

/// Appends all visible bytes of `other` onto the end of `b`.
///
/// Returns immediately without checking uniqueness when `other.len == 0`. Safely handles aliasing,
/// including self-append (`b.buf == other.buf`), by retaining an extra reference to `other.buf`
/// before calling [`ensure_unique_for_write`].
///
/// # Safety
/// - `b` must be a valid, mutable pointer to a live [`BfBytes`] with a non-null `buf`.
/// - `other` must be a valid pointer to a live [`BfBytes`].
///
/// # Panics
/// Aborts the process via [`crate::panic_str`] on length overflow or allocation failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_append(b: *mut BfBytes, other: *const BfBytes) {
    let b = unsafe { &mut *b };
    let other = unsafe { *other };
    if other.len == 0 {
        return;
    }
    // Pin `other.buf` across `ensure_unique_for_write`: when `b.buf == other.buf` (self-append),
    // the bumped RC forces a CoW clone into a fresh allocation rather than freeing or reallocating
    // the source buffer in place, keeping `other.buf` live and guaranteeing non-overlapping copy.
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

/// Clears `b` to zero length.
///
/// When `b` is uniquely owned and full-slice, resets both `(*b.buf).len` and `b.len` to `0` in
/// place, retaining the allocated capacity for reuse. Otherwise drops the reference to `b.buf`
/// and replaces it with the immortal empty sentinel.
///
/// # Safety
/// `b` must be a valid, mutable pointer to a live [`BfBytes`] with a non-null `buf`.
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

/// Truncates `b` to at most `new_len` bytes (no-op if `new_len >= b.len`).
///
/// - Unique full-slice: shrinks both `(*b.buf).len` and `b.len` in place so future pushes/appends
///   remain unique and reuse capacity.
/// - Shared or sub-slice with `new_len == 0`: drops `b.buf` and resets to the immortal empty
///   sentinel to avoid retaining an unused backing allocation.
/// - Shared or sub-slice with `0 < new_len < b.len`: narrows `b.len` without touching the shared
///   header; later mutations still observe `len < init_len` or `header != 1` and CoW-clone.
///
/// # Safety
/// `b` must be a valid, mutable pointer to a live [`BfBytes`] with a non-null `buf`.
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

/// Generates a bounds-checked C-ABI reader function decoding a fixed-width scalar of type `$ty`
/// (`$size` bytes) from `b` at byte offset `off` using endianness constructor `$conv`.
///
/// Generated functions write the decoded value to `out` and return `1` on success, or return `0`
/// without writing `out` if `off + $size` overflows `usize` or exceeds `b.len`.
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

// Fixed-width big-endian and little-endian readers returning `1` on `#Ok(T)` or `0` on `#OutOfBounds`.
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

/// Generates a C-ABI writer function appending a fixed-width integer of type `$ty` (`$size`
/// bytes) onto `b` in the byte order given by `$conv`.
///
/// Generated functions call [`ensure_unique_for_write`] (preserving CoW semantics and growing in
/// place when uniquely owned and full-slice) and update both `b.len` and `(*b.buf).len`.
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

// Fixed-width big-endian and little-endian integer writers appending to the end of `b`.
def_bytes_writer!(bf_rt_bytes_write_u16_be, u16, 2, to_be_bytes);
def_bytes_writer!(bf_rt_bytes_write_u16_le, u16, 2, to_le_bytes);
def_bytes_writer!(bf_rt_bytes_write_u32_be, u32, 4, to_be_bytes);
def_bytes_writer!(bf_rt_bytes_write_u32_le, u32, 4, to_le_bytes);
def_bytes_writer!(bf_rt_bytes_write_u64_be, u64, 8, to_be_bytes);
def_bytes_writer!(bf_rt_bytes_write_u64_le, u64, 8, to_le_bytes);

/// Tests byte-for-byte content equality between the visible windows of `a` and `b`.
///
/// Ignores backing buffer identity, capacity, and slice offsets. Returns `1` if equal and `0`
/// otherwise.
///
/// # Safety
/// `a` and `b` must be valid pointers to live [`BfBytes`] values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_eq(a: *const BfBytes, b: *const BfBytes) -> u8 {
    let sa = unsafe { bytes_as_slice(&*a) };
    let sb = unsafe { bytes_as_slice(&*b) };
    if sa == sb { 1 } else { 0 }
}

/// Computes the per-process keyed SipHash-1-3 hash of the visible bytes in `b`.
///
/// Depends strictly on the visible byte sequence so equal views hash identically regardless of
/// backing buffer identity or slice offset, matching [`bf_rt_bytes_eq`].
///
/// # Safety
/// `b` must be a valid pointer to a live [`BfBytes`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_bytes_hash(b: *const BfBytes) -> u64 {
    let s = unsafe { bytes_as_slice(&*b) };
    siphash_bytes(s)
}

/// Formats `b` as a Blowfish byte-string literal (`b"..."`) stored in a newly allocated `Str`.
///
/// Escapes `\`, `"`, `\n`, `\r`, and `\t`, emits printable ASCII (`0x20..=0x7E`) verbatim, and
/// formats all other bytes as lowercase two-digit hex escapes (`\xNN`).
///
/// # Safety
/// `b` must be a valid pointer to a live [`BfBytes`].
///
/// # Panics
/// Aborts the process via [`bf_alloc`] / [`crate::panic_str`] on out-of-memory.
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
