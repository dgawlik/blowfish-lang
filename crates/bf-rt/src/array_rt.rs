//! Perceus copy-on-write (CoW) runtime-sized `Array[T]` implementation (`LANGUAGE.md §3.1 & §8.2`).
//!
//! `Array[T]` is Blowfish's sole runtime-sized built-in collection primitive: a fixed-length-at-creation,
//! heap-allocated, Perceus-reference-counted contiguous array whose element operations (`dup`, `drop`,
//! `eq`, `hash`, `to_str`) and layout metadata (`size`, `align`) are supplied via [`TypeOps`].
//! Higher-level resizable collections (`Vec[T]`, `Map[K, V]`, `Buffer`) are built in pure Blowfish
//! on top of `Array[T]`.
//!
//! # Memory Layout
//! ```text
//! [ header: i64 | cap: usize | len: usize | <pad to align(T)> | data: T[len] ]
//! ```
//! - Shares [`BfBufHeader`] with `cap == len`, so `Array.empty()` reuses the static immortal
//!   [`empty_buf_ptr`] sentinel (`header == 0`, `cap == 0`, `len == 0`) with zero heap allocation
//!   while keeping the `0x0` null-pointer niche available for `Array[T]?`.
//! - For `align(T) <= 8` (including `u8`), element data starts at byte `24`, matching the `Str`
//!   buffer layout.
//!
//! # FBIP Update Token Protocol
//! Element assignments `arr[idx] = val` lower in `bf-ir::fbip` to a linear reuse-token pair:
//! 1. [`bf_rt_array_reuse_prepare`] (`DropReuse`): consumes `arr`; when uniquely owned (`header == 1`),
//!    records an FBIP reuse via [`bf_rt_record_fbip_reuse`] and hands back `arr` in-place; otherwise
//!    clones the elements into a fresh `header == 1` buffer and releases `arr`.
//! 2. [`bf_rt_array_write_reuse`] (`AllocReuseArray`): consumes the linear token and owned `item_ptr`,
//!    bounds-checks `idx < len`, drops the displaced element, writes the replacement in-place, and
//!    returns the updated array handle.

use crate::hash::SipHash13;
use crate::mem::{BfBufHeader, align_up, bf_alloc, bf_free, bf_rt_record_fbip_reuse, empty_buf_ptr};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::ptr;

/// Byte size of the leading [`BfBufHeader`] (`24` bytes) preceding alignment padding and elements.
const BUF_HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

/// Computes the byte offset from an `Array[T]` allocation base to element `0`.
#[inline]
pub(crate) const fn array_data_offset(elem_align: usize) -> usize {
    align_up(BUF_HDR_SIZE, elem_align)
}

/// Computes the total byte size of an `Array[T]` allocation holding `len` elements.
#[inline]
const fn array_alloc_size(len: usize, elem_size: usize, elem_align: usize) -> usize {
    array_data_offset(elem_align) + len * elem_size
}

/// Returns a read-only pointer to element slot `idx`.
///
/// # Safety
/// `a` must be a valid non-null `Array[T]` header matching `ops` and `idx < (*a).len`.
#[inline]
unsafe fn array_elem_ptr(a: *const BfBufHeader, idx: usize, ops: &TypeOps) -> *const u8 {
    unsafe { (a as *const u8).add(array_data_offset(ops.align) + idx * ops.size) }
}

/// Returns a mutable pointer to element slot `idx`.
///
/// # Safety
/// `a` must be a uniquely owned (`header == 1`) non-empty `Array[T]` header matching `ops`
/// and `idx < (*a).len`.
#[inline]
unsafe fn array_elem_ptr_mut(a: *mut BfBufHeader, idx: usize, ops: &TypeOps) -> *mut u8 {
    unsafe { (a as *mut u8).add(array_data_offset(ops.align) + idx * ops.size) }
}

/// Allocates a uniquely owned (`header == 1`) `Array[T]` buffer with `len` uninitialized slots.
///
/// Returns the immortal [`empty_buf_ptr`] sentinel without allocating when `len == 0`.
///
/// # Safety
/// `ops` must describe a valid element layout (`align` a power of two).
unsafe fn alloc_array_buf(len: usize, ops: &TypeOps) -> *mut BfBufHeader {
    if len == 0 {
        return empty_buf_ptr();
    }
    let total = array_alloc_size(len, ops.size, ops.align);
    let raw = unsafe { bf_alloc(total, ops.align.max(8)) };
    let hdr = raw as *mut BfBufHeader;
    unsafe {
        (*hdr).header = 1;
        (*hdr).cap = len;
        (*hdr).len = len;
    }
    hdr
}

/// Allocates a uniquely owned `Array[u8]` initialized by copying `len` bytes from `ptr`.
/// Returns [`empty_buf_ptr`] without allocating when `len == 0` or `ptr` is null.
///
/// # Safety
/// When `len > 0` and `ptr` is non-null, `ptr` must be valid for `len` readable bytes.
pub(crate) unsafe fn alloc_u8_array(ptr: *const u8, len: usize) -> *mut BfBufHeader {
    if len == 0 || ptr.is_null() {
        return empty_buf_ptr();
    }
    let arr = unsafe { alloc_array_buf(len, &crate::type_ops::OPS_U8) };
    unsafe {
        ptr::copy_nonoverlapping(ptr, (arr as *mut u8).add(BUF_HDR_SIZE), len);
    }
    arr
}

/// C-ABI entry point backing [`crate::FFI_API`] `alloc_bytes`: allocates a uniquely owned
/// `Array[u8]` initialized by copying `len` bytes from `ptr`, or returns the immortal empty
/// sentinel when `len == 0` or `ptr` is null.
///
/// # Safety
/// - `ptr` must be valid for reads of `len` bytes when `len > 0` and `ptr` is non-null.
/// - The caller owns the returned strong reference and must release it via `bf_rt_array_drop`
///   (or `bf_rt_str_drop`, since `u8` has no element destructor).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_alloc_bytes(ptr: *const u8, len: usize) -> *mut BfBufHeader {
    unsafe { alloc_u8_array(ptr, len) }
}

/// Allocates a uniquely owned `Array[Str]` from a slice of owned `*mut BfBufHeader` string pointers.
/// Ownership of every string pointer transfers into the returned array (no extra `dup`).
pub(crate) unsafe fn alloc_str_array(ptrs: &[*mut BfBufHeader]) -> *mut BfBufHeader {
    if ptrs.is_empty() {
        return empty_buf_ptr();
    }
    let arr = unsafe { alloc_array_buf(ptrs.len(), &crate::type_ops::OPS_STR) };
    unsafe {
        let dst = (arr as *mut u8).add(BUF_HDR_SIZE) as *mut *mut BfBufHeader;
        ptr::copy_nonoverlapping(ptrs.as_ptr(), dst, ptrs.len());
    }
    arr
}

/// Returns the immortal zero-length `Array[T]` sentinel (`Array.empty()`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_array_empty() -> *mut BfBufHeader {
    empty_buf_ptr()
}

/// Allocates a length-`len` `Array[T]` initialized with `fill_ptr` (`Array.new(len, fill)`).
///
/// Consumes ownership of `*fill_ptr`:
/// - When `len == 0`, drops `*fill_ptr` and returns [`empty_buf_ptr`].
/// - When `len >= 1`, moves `*fill_ptr` into slot `0` and copies + `dup`s it into slots `1..len`.
///
/// # Safety
/// `fill_ptr` must point to an initialized owned element matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_new(
    len: usize,
    fill_ptr: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    if len == 0 {
        // Ownership of `fill_ptr` transferred into this constructor; release it when unused.
        unsafe { ops.drop_elem(fill_ptr as *mut u8) };
        return empty_buf_ptr();
    }
    let arr = unsafe { alloc_array_buf(len, ops) };
    unsafe {
        let base = array_elem_ptr_mut(arr, 0, ops);
        if ops.size > 0 {
            ptr::copy_nonoverlapping(fill_ptr, base, ops.size);
        }
        for i in 1..len {
            let dst = base.add(i * ops.size);
            if ops.size > 0 {
                ptr::copy_nonoverlapping(base, dst, ops.size);
            }
            ops.dup_elem(dst);
        }
    }
    arr
}

/// Copies `len` strided elements from `src_ptr` into a freshly allocated `Array[T]` (`Array.from([T; N])`).
///
/// Borrows `src_ptr`, retaining each copied element via [`TypeOps::dup_elem`].
///
/// # Safety
/// When `len > 0`, `src_ptr` must be valid for `len` initialized elements spaced by `stride` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_from_raw(
    src_ptr: *const u8,
    len: usize,
    stride: usize,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    if len == 0 {
        return empty_buf_ptr();
    }
    let arr = unsafe { alloc_array_buf(len, ops) };
    unsafe {
        let dst_base = array_elem_ptr_mut(arr, 0, ops);
        for i in 0..len {
            let src = src_ptr.add(i * stride);
            let dst = dst_base.add(i * ops.size);
            if ops.size > 0 {
                ptr::copy_nonoverlapping(src, dst, ops.size);
            }
            ops.dup_elem(dst);
        }
    }
    arr
}

/// Returns the number of elements in `a` (`a.len()`).
///
/// # Safety
/// `a` must be a valid non-null `Array[T]` header pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_len(a: *const BfBufHeader) -> usize {
    unsafe { (*a).len }
}

/// Releases one Perceus reference to `a`, dropping all elements and freeing storage at RC `0`.
///
/// # Safety
/// `a` must be a valid owned `Array[T]` pointer matching `ops` (or null / immortal sentinel).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_drop(a: *mut BfBufHeader, ops: *const TypeOps) {
    if a.is_null() {
        return;
    }
    unsafe {
        crate::weak::release(a.cast(), || {
            let ops = &*ops;
            let len = (*a).len;
            let cap = (*a).cap;
            if ops.drop_fn.is_some() {
                for i in 0..len {
                    ops.drop_elem(array_elem_ptr_mut(a, i, ops));
                }
            }
            let total = array_alloc_size(cap, ops.size, ops.align);
            bf_free(a as *mut u8, total);
        });
    }
}

/// Ensures `a` is uniquely owned (`header == 1`), cloning elements into a fresh buffer if shared.
///
/// When `a` is already uniquely owned (`header == 1`), records an FBIP reuse when `count_fbip`
/// is `true` and returns `a` in-place. When `len == 0`, releases `a` and returns [`empty_buf_ptr`].
unsafe fn ensure_unique_array(
    a: *mut BfBufHeader,
    ops: &TypeOps,
    count_fbip: bool,
) -> *mut BfBufHeader {
    let hdr = unsafe { crate::weak::header(a.cast()) };
    if hdr == 1 {
        if count_fbip {
            bf_rt_record_fbip_reuse();
        }
        return a;
    }
    let len = unsafe { (*a).len };
    if len == 0 {
        unsafe { bf_rt_array_drop(a, ops as *const TypeOps) };
        return empty_buf_ptr();
    }
    let fresh = unsafe { alloc_array_buf(len, ops) };
    unsafe {
        if ops.size > 0 {
            ptr::copy_nonoverlapping(
                array_elem_ptr(a, 0, ops),
                array_elem_ptr_mut(fresh, 0, ops),
                len * ops.size,
            );
        }
        if ops.dup_fn.is_some() {
            for i in 0..len {
                ops.dup_elem(array_elem_ptr(fresh, i, ops));
            }
        }
        bf_rt_array_drop(a, ops as *const TypeOps);
    }
    fresh
}

/// Perceus FBIP `DropReuse` step for `Array[T]` element assignment (`arr[idx] = val`).
///
/// Consumes `arr` and returns a linear writable array token:
/// - Fast path (`header == 1`): records an FBIP reuse and returns `arr` in-place with zero allocs.
/// - Slow path (`header != 1`): shallow-clones elements into a new `header == 1` array, releases
///   `arr`, and returns the fresh writable buffer.
///
/// # Safety
/// `arr` must be a valid owned `Array[T]` handle matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_reuse_prepare(
    arr: *mut BfBufHeader,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    unsafe { ensure_unique_array(arr, &*ops, true) }
}

/// Perceus FBIP `AllocReuseArray` step for `Array[T]` element assignment (`arr[idx] = val`).
///
/// Consumes the linear token produced by [`bf_rt_array_reuse_prepare`] and owned `*item_ptr`,
/// verifies `idx < len`, drops the previous element at `idx`, writes `*item_ptr` in-place, and
/// returns the updated `Array[T]` handle.
///
/// # Panics
/// Traps via [`crate::bf_rt_array_oob_trap`] (exit code `101`) if `idx >= len`.
///
/// # Safety
/// `tok` must be a linear reuse token from [`bf_rt_array_reuse_prepare`] and `item_ptr` must hold
/// an initialized owned `T`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_write_reuse(
    tok: *mut BfBufHeader,
    idx: usize,
    item_ptr: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let len = unsafe { (*tok).len };
    if idx >= len {
        crate::bf_rt_array_oob_trap(idx, len);
    }
    unsafe {
        let slot = array_elem_ptr_mut(tok, idx, ops);
        ops.drop_elem(slot);
        if ops.size > 0 {
            ptr::copy_nonoverlapping(item_ptr, slot, ops.size);
        }
    }
    tok
}

/// Fallibly copies `a[idx]` into `out_item`, retaining RC state via `dup_elem`.
///
/// Returns `1` on hit (`idx < len`), or `0` when out of bounds.
///
/// # Safety
/// `a` must be a valid non-null `Array[T]` matching `ops`, and `out_item` must fit one aligned `T`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_get(
    a: *const BfBufHeader,
    idx: usize,
    out_item: *mut u8,
    ops: *const TypeOps,
) -> u8 {
    let ops = unsafe { &*ops };
    let len = unsafe { (*a).len };
    if idx >= len {
        return 0;
    }
    unsafe {
        let src = array_elem_ptr(a, idx, ops);
        if ops.size > 0 {
            ptr::copy_nonoverlapping(src, out_item, ops.size);
        }
        ops.dup_elem(out_item);
    }
    1
}

/// Bounds-checked indexing `a[idx]`, copying and retaining the element into `out_item`.
///
/// # Panics
/// Traps via [`crate::bf_rt_array_oob_trap`] when `idx >= len`.
///
/// # Safety
/// `a` must be a valid non-null `Array[T]` matching `ops`, and `out_item` must fit one aligned `T`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_index(
    a: *const BfBufHeader,
    idx: usize,
    out_item: *mut u8,
    ops: *const TypeOps,
) {
    let hit = unsafe { bf_rt_array_get(a, idx, out_item, ops) };
    if hit == 0 {
        let len = unsafe { (*a).len };
        crate::bf_rt_array_oob_trap(idx, len);
    }
}

/// Slices `a[start..end]` into a freshly allocated `Array[T]`, retaining each copied element.
///
/// # Panics
/// Traps via [`crate::panic_str`] when `start > end` or `end > len`.
///
/// # Safety
/// `a` must be a valid non-null `Array[T]` pointer matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_slice(
    a: *const BfBufHeader,
    start: usize,
    end: usize,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let len = unsafe { (*a).len };
    if start > end || end > len {
        crate::panic_str(&format!(
            "Array slice out of bounds: {start}..{end} for len {len}"
        ));
    }
    let slice_len = end - start;
    if slice_len == 0 {
        return empty_buf_ptr();
    }
    let out = unsafe { alloc_array_buf(slice_len, ops) };
    unsafe {
        if ops.size > 0 {
            ptr::copy_nonoverlapping(
                array_elem_ptr(a, start, ops),
                array_elem_ptr_mut(out, 0, ops),
                slice_len * ops.size,
            );
        }
        if ops.dup_fn.is_some() {
            for i in 0..slice_len {
                ops.dup_elem(array_elem_ptr(out, i, ops));
            }
        }
    }
    out
}

/// Moves `a[idx]` out into `out` without `dup`/`drop` to support zero-extra-clone nested `mut` access.
///
/// Ensures `a` is uniquely owned before moving so no alias observes the temporarily vacant slot.
/// Generated code always pairs this with [`bf_rt_array_restore`].
///
/// # Panics
/// Traps via [`crate::bf_rt_array_oob_trap`] when `idx >= len`.
///
/// # Safety
/// Caller owns `a` and must restore slot `idx` with [`bf_rt_array_restore`] before observing or
/// dropping the returned buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_take(
    a: *mut BfBufHeader,
    idx: usize,
    out: *mut u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    unsafe {
        let len = (*a).len;
        if idx >= len {
            crate::bf_rt_array_oob_trap(idx, len);
        }
        let ops_ref = &*ops;
        let a = ensure_unique_array(a, ops_ref, true);
        if ops_ref.size > 0 {
            ptr::copy_nonoverlapping(array_elem_ptr(a, idx, ops_ref), out, ops_ref.size);
        }
        a
    }
}

/// Moves an owned replacement value from `item` back into a slot vacated by [`bf_rt_array_take`].
///
/// # Safety
/// `a` and `idx` must identify an open slot from a paired [`bf_rt_array_take`] call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_restore(
    a: *mut BfBufHeader,
    idx: usize,
    item: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    unsafe {
        let ops_ref = &*ops;
        if ops_ref.size > 0 {
            ptr::copy_nonoverlapping(item, array_elem_ptr_mut(a, idx, ops_ref), ops_ref.size);
        }
    }
    a
}

/// Compares two `Array[T]` values for structural element-wise equality.
///
/// # Safety
/// Both `a` and `b` must be valid non-null `Array[T]` pointers matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_eq(
    a: *const BfBufHeader,
    b: *const BfBufHeader,
    ops: *const TypeOps,
) -> u8 {
    if ptr::eq(a, b) {
        return 1;
    }
    let la = unsafe { (*a).len };
    let lb = unsafe { (*b).len };
    if la != lb {
        return 0;
    }
    let ops = unsafe { &*ops };
    for i in 0..la {
        let ea = unsafe { array_elem_ptr(a, i, ops) };
        let eb = unsafe { array_elem_ptr(b, i, ops) };
        if !unsafe { ops.eq_elem(ea, eb) } {
            return 0;
        }
    }
    1
}

/// Computes the intra-process SipHash-1-3 hash of an `Array[T]`.
///
/// # Safety
/// `a` must be a valid non-null `Array[T]` pointer matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_hash(a: *const BfBufHeader, ops: *const TypeOps) -> u64 {
    let ops = unsafe { &*ops };
    let len = unsafe { (*a).len };
    let mut h = SipHash13::new();
    h.write_u64(len as u64);
    for i in 0..len {
        let elem_h = unsafe { ops.hash_elem(array_elem_ptr(a, i, ops)) };
        h.write_u64(elem_h);
    }
    h.finish()
}

/// Formats `a` as a newly owned Blowfish `Str` in `[e0, e1, ...]` syntax.
///
/// # Safety
/// `a` must be a valid non-null `Array[T]` pointer matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_array_to_str(
    a: *const BfBufHeader,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let len = unsafe { (*a).len };
    let mut out = String::from("[");
    for i in 0..len {
        if i > 0 {
            out.push_str(", ");
        }
        let s = unsafe { ops.to_str_elem(array_elem_ptr(a, i, ops)) };
        out.push_str(unsafe { str_as_rust(s) });
        unsafe { bf_rt_str_drop(s) };
    }
    out.push(']');
    alloc_str_from_rust(&out)
}
