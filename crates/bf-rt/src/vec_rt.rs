//! Perceus copy-on-write (CoW) `Vec[T]` runtime (`LANGUAGE.md §3.1 & §8.2`).
//!
//! This module implements Blowfish's generic, heap-allocated growable array representation and
//! the `extern "C"` entry points wired up in `bf-codegen::rt_abi` and `crate::type_ops`.
//! Element operations (`dup`, `drop`, `eq`, `hash`, `to_str`) and layout metadata (`size`,
//! `align`) are supplied dynamically via [`TypeOps`] rather than monomorphization.
//!
//! # Memory Layout
//! ```text
//! [ header: i64 | cap: usize | len: usize | <pad to align(T)> | data: T[cap] ]
//! ```
//! - For `align(T) <= 8` (including `u8`), element data starts immediately at byte 24—matching
//!   the `Str`/`Bytes` backing buffer layout so `Bytes.from(v: Vec[u8])` is zero-copy.
//! - Empty vectors with zero capacity share the immortal [`empty_buf_ptr`] sentinel (`header == 0`,
//!   `cap == 0`, `len == 0`) without allocating on the heap.
//! - Non-empty allocations are backed by `mimalloc` and grow geometrically by `1.5x` (minimum
//!   capacity `4`).
//!
//! # Ownership & CoW Invariants
//! - `header == 1`: uniquely owned thread-local buffer; mutations, growth, and `clear` operate
//!   in-place without per-element `dup`/`drop`.
//! - `header != 1` (shared inline RC `> 1`, immortal sentinel `0`, or shared/sidecar atomic RC
//!   `< 0`): logically immutable; mutating entry points call [`ensure_unique_vec`] to clone
//!   elements into a fresh `header == 1` buffer before writing.
//!
//! # Key Sections
//! - **Layout & allocation helpers**: [`vec_data_offset`], [`vec_alloc_size`], [`vec_elem_ptr`],
//!   [`vec_elem_ptr_mut`], [`alloc_vec_buf`].
//! - **Lifecycle & CoW**: [`bf_rt_vec_new`], [`bf_rt_vec_with_capacity`], [`bf_rt_vec_len`],
//!   [`bf_rt_vec_cap`], [`bf_rt_vec_drop`], [`ensure_unique_vec`].
//! - **Mutation**: [`bf_rt_vec_push`], [`bf_rt_vec_pop`], [`bf_rt_vec_swap_remove`],
//!   [`bf_rt_vec_clear`], [`bf_rt_vec_shrink_to_fit`], [`bf_rt_vec_set`].
//! - **Access & in-place borrow**: [`bf_rt_vec_get`], [`bf_rt_vec_index`], [`bf_rt_vec_take`],
//!   [`bf_rt_vec_restore`].
//! - **Comparison, hashing & formatting**: [`bf_rt_vec_eq`], [`bf_rt_vec_hash`],
//!   [`bf_rt_vec_to_str`].

use crate::hash::SipHash13;
use crate::mem::{BfBufHeader, align_up, bf_alloc, bf_free, empty_buf_ptr};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::ptr;

/// Byte size of the leading [`BfBufHeader`] (`24` bytes) preceding alignment padding and data.
const BUF_HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

/// Computes the byte offset from a `Vec` allocation base to element `0`.
///
/// Rounds [`BUF_HDR_SIZE`] up to `elem_align`. Any element type with `align <= 8` lands
/// directly at byte `24`, preserving layout compatibility with `Bytes` and `Str`.
#[inline]
const fn vec_data_offset(elem_align: usize) -> usize {
    align_up(BUF_HDR_SIZE, elem_align)
}

/// Computes the total byte size of a `Vec` allocation holding `cap` elements of `T`.
///
/// Both allocation (`bf_alloc`) and deallocation (`bf_free`) must use this exact value so
/// `mimalloc` byte telemetry remains balanced.
#[inline]
const fn vec_alloc_size(cap: usize, elem_size: usize, elem_align: usize) -> usize {
    vec_data_offset(elem_align) + cap * elem_size
}

/// Returns a read-only pointer to the element slot at `idx`.
///
/// For zero-sized types (`ops.size == 0`), all indices resolve to the aligned payload base.
///
/// # Safety
/// `v` must be a non-null pointer to a valid `Vec` buffer matching `ops`, and `idx` must lie
/// within the buffer's capacity (or length when dereferenced as an initialized element).
#[inline]
unsafe fn vec_elem_ptr(v: *const BfBufHeader, idx: usize, ops: &TypeOps) -> *const u8 {
    unsafe { (v as *const u8).add(vec_data_offset(ops.align) + idx * ops.size) }
}

/// Returns a mutable pointer to the element slot at `idx`.
///
/// For zero-sized types (`ops.size == 0`), all indices resolve to the aligned payload base.
///
/// # Safety
/// `v` must be a non-null pointer to a uniquely owned (`header == 1`), writable heap `Vec`
/// buffer matching `ops` (never [`empty_buf_ptr`]), and `idx` must be `< (*v).cap`.
#[inline]
unsafe fn vec_elem_ptr_mut(v: *mut BfBufHeader, idx: usize, ops: &TypeOps) -> *mut u8 {
    unsafe { (v as *mut u8).add(vec_data_offset(ops.align) + idx * ops.size) }
}

/// Allocates a uniquely owned (`header == 1`), empty (`len == 0`) `Vec` buffer with `cap` slots.
///
/// Returns the immortal [`empty_buf_ptr`] sentinel without allocating when `cap == 0`.
///
/// # Safety
/// `ops` must describe a valid element layout (`align` a power of two).
unsafe fn alloc_vec_buf(cap: usize, ops: &TypeOps) -> *mut BfBufHeader {
    if cap == 0 {
        return empty_buf_ptr();
    }
    let total = vec_alloc_size(cap, ops.size, ops.align);
    // Clamp alignment to at least 8 so the leading BfBufHeader stays naturally aligned even for
    // elements with smaller alignment (e.g., u8 or bool).
    let raw = unsafe { bf_alloc(total, ops.align.max(8)) };
    let hdr = raw as *mut BfBufHeader;
    unsafe {
        (*hdr).header = 1;
        (*hdr).cap = cap;
        (*hdr).len = 0;
    }
    hdr
}

/// Creates a new empty `Vec[T]` referencing the immortal [`empty_buf_ptr`] sentinel.
///
/// Performs no heap allocation; the first insertion allocates a fresh buffer via CoW.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_vec_new() -> *mut BfBufHeader {
    empty_buf_ptr()
}

/// Creates a new empty `Vec[T]` with backing storage reserved for at least `cap` elements.
///
/// Returns [`empty_buf_ptr`] without allocating when `cap == 0`.
///
/// # Safety
/// `ops` must be a non-null pointer to a valid [`TypeOps`] descriptor for `T`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_with_capacity(cap: usize, ops: *const TypeOps) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    unsafe { alloc_vec_buf(cap, ops) }
}

/// Returns the number of initialized elements in `v`, or `0` if `v` is null.
///
/// # Safety
/// When non-null, `v` must point to a valid [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_len(v: *const BfBufHeader) -> usize {
    if v.is_null() { 0 } else { unsafe { (*v).len } }
}

/// Returns the allocated element capacity of `v`, or `0` if `v` is null.
///
/// # Safety
/// When non-null, `v` must point to a valid [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_cap(v: *const BfBufHeader) -> usize {
    if v.is_null() { 0 } else { unsafe { (*v).cap } }
}

/// Drops one strong reference to a `Vec[T]`, dropping all initialized elements before freeing.
///
/// Null pointers and immortal sentinels (`header == 0`) are no-ops. Release coordination runs
/// through [`crate::weak::release`] so shared atomic and sidecar-backed buffers run element
/// destructors and [`bf_free`] exactly once on the winning final release.
///
/// # Safety
/// When non-null, the caller must own one strong reference to `v`, and `ops` must point to the
/// [`TypeOps`] descriptor matching `v`'s elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_drop(v: *mut BfBufHeader, ops: *const TypeOps) {
    if v.is_null() {
        return;
    }
    unsafe {
        crate::weak::release(v.cast(), || {
            let hdr = &*v;
            let ops = &*ops;
            // Skip the element loop entirely for trivial types without a drop hook.
            if ops.drop_fn.is_some() {
                for i in 0..hdr.len {
                    ops.drop_elem(vec_elem_ptr_mut(v, i, ops));
                }
            }
            let total = vec_alloc_size(hdr.cap, ops.size, ops.align);
            bf_free(v as *mut u8, total);
        });
    }
}

/// Ensures `v` is uniquely owned (`header == 1`) with capacity for at least `min_cap` elements.
///
/// Handles three cases:
/// 1. **Unique with enough room** (`header == 1 && min_cap <= cap`): returns `v` unchanged.
/// 2. **Unique needing growth** (`header == 1 && min_cap > cap`): allocates a buffer sized to
///    `max(min_cap, cap + cap / 2, 4)`, moves elements bitwise without `dup`/`drop`, and frees
///    the old buffer.
/// 3. **Shared or immortal** (`header != 1`): allocates a fresh unique buffer, copies elements,
///    retains RC elements via [`TypeOps::dup_elem`], and drops the caller's old reference.
///
/// # Returns
/// The (possibly newly allocated) uniquely owned `*mut BfBufHeader`, consuming ownership of `v`.
///
/// # Safety
/// `v` must be a non-null owned `Vec` reference matching `ops`. Callers must ensure
/// `min_cap >= (*v).len` so the returned buffer can hold all existing elements (in particular,
/// `min_cap == 0` is only valid when `(*v).len == 0`).
unsafe fn ensure_unique_vec(
    v: *mut BfBufHeader,
    min_cap: usize,
    ops: &TypeOps,
) -> *mut BfBufHeader {
    let cap = unsafe { (*v).cap };
    let len = unsafe { (*v).len };
    if unsafe { crate::weak::header(v.cast()) } == 1 {
        if min_cap <= cap {
            return v;
        }
        // In-place 1.5x growth (min capacity 4): ownership of elements moves bitwise into `new_v`,
        // so we neither dup nor drop them before freeing the old backing store.
        let grown = cap.saturating_add(cap / 2).max(4);
        let new_cap = min_cap.max(grown);
        let new_v = unsafe { alloc_vec_buf(new_cap, ops) };
        unsafe {
            (*new_v).len = len;
            if len > 0 && ops.size > 0 {
                ptr::copy_nonoverlapping(
                    vec_elem_ptr(v, 0, ops),
                    vec_elem_ptr_mut(new_v, 0, ops),
                    len * ops.size,
                );
            }
            let old_total = vec_alloc_size(cap, ops.size, ops.align);
            bf_free(v as *mut u8, old_total);
        }
        return new_v;
    }

    // CoW-clone elements (`dup_elem` each!) into a fresh `header == 1` buffer.
    let new_cap = if min_cap == 0 {
        0
    } else {
        min_cap.max(len).max(4)
    };
    let new_v = unsafe { alloc_vec_buf(new_cap, ops) };
    unsafe {
        (*new_v).len = len;
        if len > 0 && ops.size > 0 {
            ptr::copy_nonoverlapping(
                vec_elem_ptr(v, 0, ops),
                vec_elem_ptr_mut(new_v, 0, ops),
                len * ops.size,
            );
            // Retain each copied element before releasing `v` so nested RC payloads stay alive
            // throughout the clone.
            if ops.dup_fn.is_some() {
                for i in 0..len {
                    ops.dup_elem(vec_elem_ptr(new_v, i, ops));
                }
            }
        }
        bf_rt_vec_drop(v, ops as *const TypeOps);
    }
    new_v
}

/// Pushes an **owned** element (moved bitwise from `item_ptr`) onto `v`.
///
/// Reuses `v` in-place when unique with spare capacity; otherwise grows or CoW-clones first.
///
/// # Returns
/// The updated (possibly relocated) `Vec` handle.
///
/// # Panics
/// Aborts via [`crate::panic_str`] on `usize` length overflow.
///
/// # Safety
/// `v` must be a non-null owned `Vec` reference matching `ops`, and `item_ptr` must hold a valid,
/// owned value of `T` whose ownership transfers into the vector (caller must not drop it).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_push(
    v: *mut BfBufHeader,
    item_ptr: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let old_len = unsafe { (*v).len };
    let needed = old_len
        .checked_add(1)
        .unwrap_or_else(|| crate::panic_str("Vec length overflow"));
    let v = unsafe { ensure_unique_vec(v, needed, ops) };
    unsafe {
        if ops.size > 0 {
            ptr::copy_nonoverlapping(item_ptr, vec_elem_ptr_mut(v, old_len, ops), ops.size);
        }
        (*v).len = needed;
    }
    v
}

/// Pops the last element of `*v_inout`, moving ownership into `out_item`.
///
/// Updates `*v_inout` in place because CoW cloning may produce a new backing handle when the
/// vector is shared.
///
/// # Returns
/// `1` (`#Ok(T)`) if an element was popped and written to `out_item`, or `0` (`#Empty`) when empty.
///
/// # Safety
/// `v_inout` must point to an owned non-null `Vec` handle matching `ops`, and `out_item` must
/// have room for one aligned value of `T` (written only when returning `1`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_pop(
    v_inout: *mut *mut BfBufHeader,
    out_item: *mut u8,
    ops: *const TypeOps,
) -> u8 {
    let ops = unsafe { &*ops };
    let v = unsafe { *v_inout };
    let len = unsafe { (*v).len };
    if len == 0 {
        return 0;
    }
    let v = unsafe { ensure_unique_vec(v, len, ops) };
    let new_len = len - 1;
    unsafe {
        if ops.size > 0 {
            ptr::copy_nonoverlapping(vec_elem_ptr(v, new_len, ops), out_item, ops.size);
        }
        (*v).len = new_len;
        *v_inout = v;
    }
    1
}

/// Removes the element at `idx` in O(1) time by moving the last element into its slot.
///
/// The removed element's ownership moves into `out_item`, and `*v_inout` is updated in case
/// CoW cloning allocates a new unique buffer. Element ordering is not preserved.
///
/// # Returns
/// `1` (`#Ok(T)`) if `idx < len`, or `0` (`#OutOfBounds`) without modifying `*v_inout`.
///
/// # Safety
/// `v_inout` must point to an owned non-null `Vec` handle matching `ops`, and `out_item` must
/// have room for one aligned value of `T` (written only when returning `1`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_swap_remove(
    v_inout: *mut *mut BfBufHeader,
    idx: usize,
    out_item: *mut u8,
    ops: *const TypeOps,
) -> u8 {
    let ops = unsafe { &*ops };
    let v = unsafe { *v_inout };
    let len = unsafe { (*v).len };
    if idx >= len {
        return 0;
    }
    let v = unsafe { ensure_unique_vec(v, len, ops) };
    let last = len - 1;
    unsafe {
        if ops.size > 0 {
            ptr::copy_nonoverlapping(vec_elem_ptr(v, idx, ops), out_item, ops.size);
            // Guard against self-copy: `copy_nonoverlapping` is UB when source and dest overlap.
            if idx != last {
                ptr::copy_nonoverlapping(
                    vec_elem_ptr(v, last, ops),
                    vec_elem_ptr_mut(v, idx, ops),
                    ops.size,
                );
            }
        }
        (*v).len = last;
        *v_inout = v;
    }
    1
}

/// Clears all elements from `v`.
///
/// When uniquely owned (`header == 1`), drops each element and resets `len` to `0` while
/// retaining allocated capacity. Otherwise drops the shared reference and returns the immortal
/// [`empty_buf_ptr`] sentinel.
///
/// # Safety
/// `v` must be a non-null owned `Vec` reference matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_clear(
    v: *mut BfBufHeader,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    if unsafe { crate::weak::header(v.cast()) } == 1 {
        let hdr = unsafe { &mut *v };
        if ops.drop_fn.is_some() {
            for i in 0..hdr.len {
                unsafe { ops.drop_elem(vec_elem_ptr_mut(v, i, ops)) };
            }
        }
        hdr.len = 0;
        v
    } else {
        unsafe { bf_rt_vec_drop(v, ops as *const TypeOps) };
        empty_buf_ptr()
    }
}

/// Shrinks `v`'s backing capacity to exactly match its current `len`.
///
/// - If `len == 0`, releases `v` and returns [`empty_buf_ptr`].
/// - If uniquely owned and already tight (`cap == len`), returns `v` unchanged.
/// - If uniquely owned and oversized, moves elements bitwise into a tight buffer and frees the
///   old storage without calling element `dup`/`drop`.
/// - If shared, clones elements with [`TypeOps::dup_elem`] into a tight buffer and drops `v`.
///
/// # Safety
/// `v` must be a non-null owned `Vec` reference matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_shrink_to_fit(
    v: *mut BfBufHeader,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let cap = unsafe { (*v).cap };
    let len = unsafe { (*v).len };
    if len == 0 {
        unsafe { bf_rt_vec_drop(v, ops as *const TypeOps) };
        return empty_buf_ptr();
    }
    if unsafe { crate::weak::header(v.cast()) } == 1 && cap == len {
        return v;
    }
    let new_v = unsafe { alloc_vec_buf(len, ops) };
    unsafe {
        (*new_v).len = len;
        if ops.size > 0 {
            ptr::copy_nonoverlapping(
                vec_elem_ptr(v, 0, ops),
                vec_elem_ptr_mut(new_v, 0, ops),
                len * ops.size,
            );
        }
        if crate::weak::header(v.cast()) == 1 {
            // Unique owner: elements moved bitwise, so free old backing memory directly.
            let old_total = vec_alloc_size(cap, ops.size, ops.align);
            bf_free(v as *mut u8, old_total);
        } else {
            // Shared owner: retain each copied element before releasing our reference to `v`.
            if ops.dup_fn.is_some() {
                for i in 0..len {
                    ops.dup_elem(vec_elem_ptr(new_v, i, ops));
                }
            }
            bf_rt_vec_drop(v, ops as *const TypeOps);
        }
    }
    new_v
}

/// Fallibly copies the element at `idx` into `out_item`, retaining RC state via `dup_elem`.
///
/// # Returns
/// `1` if `idx < len` (caller owns the value written to `out_item`), or `0` when out of bounds.
///
/// # Safety
/// `v` must be a non-null valid `Vec` pointer matching `ops`, and `out_item` must have room for
/// one aligned value of `T`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_get(
    v: *const BfBufHeader,
    idx: usize,
    out_item: *mut u8,
    ops: *const TypeOps,
) -> u8 {
    let ops = unsafe { &*ops };
    let len = unsafe { (*v).len };
    if idx >= len {
        return 0;
    }
    unsafe {
        let src = vec_elem_ptr(v, idx, ops);
        if ops.size > 0 {
            ptr::copy_nonoverlapping(src, out_item, ops.size);
        }
        ops.dup_elem(out_item);
    }
    1
}

/// Bounds-checked indexing `v[idx]`, copying and retaining the element into `out_item`.
///
/// # Panics
/// Aborts via [`crate::panic_str`] (exit code `101`) when `idx >= len`.
///
/// # Safety
/// `v` must be a non-null valid `Vec` pointer matching `ops`, and `out_item` must have room for
/// one aligned value of `T`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_index(
    v: *const BfBufHeader,
    idx: usize,
    out_item: *mut u8,
    ops: *const TypeOps,
) {
    let hit = unsafe { bf_rt_vec_get(v, idx, out_item, ops) };
    if hit == 0 {
        let len = unsafe { (*v).len };
        crate::panic_str(&format!(
            "Vec index out of bounds: index {idx} >= len {len}"
        ));
    }
}

/// Replaces `v[idx]` with the owned element at `item_ptr` (CoW-cloning if `v` is shared).
///
/// Drops the displaced element before moving the new value into the slot. Ownership of
/// `item_ptr` transfers into the vector.
///
/// # Returns
/// The updated (possibly relocated) unique `Vec` handle.
///
/// # Panics
/// Aborts via [`crate::panic_str`] when `idx >= len`.
///
/// # Safety
/// `v` must be a non-null owned `Vec` reference matching `ops`, and `item_ptr` must hold a valid,
/// owned value of `T` that does not alias the slot being overwritten.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_set(
    v: *mut BfBufHeader,
    idx: usize,
    item_ptr: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let len = unsafe { (*v).len };
    if idx >= len {
        crate::panic_str(&format!(
            "Vec index out of bounds: index {idx} >= len {len}"
        ));
    }
    let v = unsafe { ensure_unique_vec(v, len, ops) };
    unsafe {
        let slot = vec_elem_ptr_mut(v, idx, ops);
        // Drop the old occupant before overwriting so its RC resources are released cleanly.
        ops.drop_elem(slot);
        if ops.size > 0 {
            ptr::copy_nonoverlapping(item_ptr, slot, ops.size);
        }
    }
    v
}

/// Compares two `Vec[T]` values for structural element-wise equality.
///
/// Uses pointer identity as an O(1) fast path (including identical shared empty sentinels), then
/// checks equal length before delegating each pair to [`TypeOps::eq_elem`].
///
/// # Returns
/// `1` if equal, `0` otherwise.
///
/// # Safety
/// Both `a` and `b` must be non-null valid `Vec` pointers matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_eq(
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
        let ea = unsafe { vec_elem_ptr(a, i, ops) };
        let eb = unsafe { vec_elem_ptr(b, i, ops) };
        if !unsafe { ops.eq_elem(ea, eb) } {
            return 0;
        }
    }
    1
}

/// Computes the intra-process SipHash-1-3 hash of a `Vec[T]` over its length and element hashes.
///
/// Mixes `len` into the hasher before element hashes so vectors of differing lengths do not
/// collide purely by sharing element-hash prefixes.
///
/// # Safety
/// `v` must be a non-null valid `Vec` pointer matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_hash(v: *const BfBufHeader, ops: *const TypeOps) -> u64 {
    let ops = unsafe { &*ops };
    let len = unsafe { (*v).len };
    let mut h = SipHash13::new();
    h.write_u64(len as u64);
    for i in 0..len {
        let elem_h = unsafe { ops.hash_elem(vec_elem_ptr(v, i, ops)) };
        h.write_u64(elem_h);
    }
    h.finish()
}

/// Formats `v` as a newly owned Blowfish `Str` in `[e0, e1, ...]` syntax.
///
/// Each element is formatted via [`TypeOps::to_str_elem`] and its temporary string handle is
/// immediately released after copying its UTF-8 text into the output buffer.
///
/// # Safety
/// `v` must be a non-null valid `Vec` pointer matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_to_str(
    v: *const BfBufHeader,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let len = unsafe { (*v).len };
    let mut out = String::from("[");
    for i in 0..len {
        if i > 0 {
            out.push_str(", ");
        }
        let s = unsafe { ops.to_str_elem(vec_elem_ptr(v, i, ops)) };
        out.push_str(unsafe { str_as_rust(s) });
        unsafe { bf_rt_str_drop(s) };
    }
    out.push(']');
    alloc_str_from_rust(&out)
}

/// Moves `v[idx]` out into `out` without `dup`/`drop` to support in-place `mut` element access.
///
/// Ensures `v` is uniquely owned before moving so no alias can observe the temporarily open slot.
/// Generated code pairs this with [`bf_rt_vec_restore`] after updating the extracted value.
///
/// # Returns
/// The uniquely owned `Vec` handle whose slot `idx` is now logically uninitialized.
///
/// # Panics
/// Aborts via [`crate::panic_str`] when `idx >= len`.
///
/// # Safety
/// Caller owns `v` and must pair this move with [`bf_rt_vec_restore`] on the returned unique
/// buffer before observing, sharing, or dropping it. `out` must have room for one aligned `T`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_take(
    v: *mut BfBufHeader,
    idx: usize,
    out: *mut u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    unsafe {
        let len = (*v).len;
        if idx >= len {
            crate::panic_str(&format!(
                "Vec index out of bounds: index {idx} >= len {len}"
            ));
        }
        let v = ensure_unique_vec(v, len, &*ops);
        if (*ops).size > 0 {
            // Bitwise move out: leaves slot `idx` logically empty until `bf_rt_vec_restore`.
            ptr::copy_nonoverlapping(vec_elem_ptr(v, idx, &*ops), out, (*ops).size);
        }
        v
    }
}

/// Moves an owned value from `item` back into a slot previously opened by [`bf_rt_vec_take`].
///
/// Unlike [`bf_rt_vec_set`], this performs no bounds check, CoW check, or `drop_elem` on the
/// target slot because `take` already ensured uniqueness and left the slot logically empty.
///
/// # Returns
/// The restored `Vec` handle `v`.
///
/// # Safety
/// `v` and `idx` must identify an open slot from a paired [`bf_rt_vec_take`] call. Consumes
/// ownership of the value at `item` (which must not alias the target slot).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_restore(
    v: *mut BfBufHeader,
    idx: usize,
    item: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    unsafe {
        if (*ops).size > 0 {
            ptr::copy_nonoverlapping(item, vec_elem_ptr_mut(v, idx, &*ops), (*ops).size);
        }
    }
    v
}
