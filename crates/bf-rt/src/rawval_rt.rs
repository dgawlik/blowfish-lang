//! Perceus `RawVal[T]` single-value heap box runtime (`LANGUAGE.md §3.1, §4, §8.2`).
//!
//! Each `RawVal[T]` is a heap-allocated box with the layout:
//! `[ header: i64 | <pad to align(T)> | value: T ]`
//!
//! Offset `0` stores the standard 8-byte signed biased RC [`crate::mem::BfHeader`]
//! (`> 0` for thread-local inline counts with `1` meaning unique, `0` for immortal
//! sentinels, `< 0` even for shared-immutable atomic counts, and `< 0` odd for a
//! tagged pointer to a weak-reference [`crate::weak::SideTableEntry`]). The inner
//! value `T` begins at [`rawval_val_offset`] so arbitrary alignments are respected.
//!
//! Generic element operations (`dup`, `drop`, `==`, `hash`, `to_str`) are dispatched
//! through a caller-supplied [`TypeOps`] descriptor, keeping this module agnostic to
//! the concrete payload type. All functions are exported with C ABI for generated
//! code (`crates/bf-codegen/src/rt_abi.rs`) and [`TypeOps`] vtables
//! (`crates/bf-rt/src/type_ops.rs`).
//!
//! ## In-place reuse (Perceus FBIP)
//! Two reuse paths avoid allocating a fresh box when updating a unique cell:
//! - Standard `drop_reuse` + `alloc_reuse` ([`bf_rt_rawval_drop_reuse`] paired with
//!   [`bf_rt_rawval_alloc_reuse`]), which reuses strictly inline-unique cells
//!   (`header == 1`).
//! - Explicit observed writes ([`bf_rt_rawval_write_prepare`] paired with
//!   [`bf_rt_rawval_alloc_reuse`]), which may also reuse a sidecar-tagged cell
//!   whose strong count is `1` while keeping its existing header intact so weak
//!   observers stay valid.

use crate::mem::{BfBufHeader, align_up, bf_alloc, bf_free, bf_rt_record_fbip_reuse};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::ptr;

/// Returns the byte offset of the inner `T` payload past the 8-byte RC header.
///
/// Rounds `8` up to `elem_align` so the payload is properly aligned within the box.
#[inline]
const fn rawval_val_offset(elem_align: usize) -> usize {
    align_up(8, elem_align)
}

/// Computes the total heap allocation size for a `RawVal[T]` box.
///
/// Rounds `rawval_val_offset(elem_align) + elem_size` up to `max(elem_align, 8)` so
/// both the 8-byte header and payload satisfy alignment invariants and [`bf_free`]
/// always receives the exact size originally passed to [`bf_alloc`].
#[inline]
const fn rawval_alloc_size(elem_size: usize, elem_align: usize) -> usize {
    let a = if elem_align > 8 { elem_align } else { 8 };
    align_up(rawval_val_offset(elem_align) + elem_size, a)
}

/// Allocates a fresh `header = 1` `RawVal[T]` box by moving an owned value from `val_ptr`.
///
/// For zero-sized types (`ops.size == 0`), the payload copy is skipped while still
/// allocating the 8-byte RC header box.
///
/// # Arguments
/// * `val_ptr` - Source pointer to an owned value of the type described by `ops`.
///   Ownership transfers into the returned box; the caller must not drop `val_ptr`.
/// * `ops` - Type descriptor providing payload `size` and `align`.
///
/// # Returns
/// A non-null pointer to a newly allocated `RawVal[T]` with inline RC `1`.
///
/// # Safety
/// * `ops` must be a valid, aligned pointer to a [`TypeOps`] matching the payload.
/// * When `ops.size > 0`, `val_ptr` must be valid for reading `ops.size` bytes and
///   must not overlap the newly allocated box.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_alloc(val_ptr: *const u8, ops: *const TypeOps) -> *mut u8 {
    let ops = unsafe { &*ops };
    let total = rawval_alloc_size(ops.size, ops.align);
    // Box alignment must be at least 8 bytes so the leading i64 RC header is aligned.
    let raw = unsafe { bf_alloc(total, ops.align.max(8)) };
    unsafe {
        *(raw as *mut i64) = 1;
        if ops.size > 0 {
            ptr::copy_nonoverlapping(val_ptr, raw.add(rawval_val_offset(ops.align)), ops.size);
        }
    }
    raw
}

/// Implements Perceus `alloc_reuse %tok, RawVal[T](%val)`.
///
/// When `tok` is non-null, moves `val_ptr` directly into `tok`'s payload slot with
/// zero heap allocation, preserves `tok`'s existing RC header, and records an FBIP
/// reuse telemetry event via [`bf_rt_record_fbip_reuse`]. When `tok` is null, falls
/// back to [`bf_rt_rawval_alloc`].
///
/// # Arguments
/// * `tok` - Reuse token returned by [`bf_rt_rawval_drop_reuse`] or
///   [`bf_rt_rawval_write_prepare`], or null if no cell could be reused.
/// * `val_ptr` - Source pointer to the owned replacement value.
/// * `ops` - Type descriptor matching both the replacement value and `tok`'s layout.
///
/// # Returns
/// `tok` if reused in-place, or a newly allocated `header = 1` box otherwise.
///
/// # Safety
/// * `ops` must be a valid pointer to a [`TypeOps`] matching the payload type.
/// * If `tok` is non-null, it must be a live, unpopulated reuse token allocated with
///   the same `(ops.size, ops.align)` layout (its old inner value must already have
///   been dropped).
/// * When `ops.size > 0`, `val_ptr` must be valid for `ops.size` bytes and must not
///   overlap `tok`'s payload slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_alloc_reuse(
    tok: *mut u8,
    val_ptr: *const u8,
    ops: *const TypeOps,
) -> *mut u8 {
    if tok.is_null() {
        return unsafe { bf_rt_rawval_alloc(val_ptr, ops) };
    }
    bf_rt_record_fbip_reuse();
    let ops = unsafe { &*ops };
    unsafe {
        // Both normal reuse (`header == 1`) and an observed write (sidecar-tagged
        // strong-unique header) must preserve the existing header so ownership state
        // and any weak-observer sidecar remain intact.
        if ops.size > 0 {
            ptr::copy_nonoverlapping(val_ptr, tok.add(rawval_val_offset(ops.align)), ops.size);
        }
    }
    tok
}

/// Implements Perceus `drop_reuse %x, RawVal[T] -> %tok`.
///
/// Checks whether `cell` is strictly inline-unique (`header == 1`):
/// - If so, drops the inner `T` value and returns `cell` itself as a live reuse
///   token without freeing the box or modifying its header.
/// - Otherwise (shared, immortal, or sidecar-backed), releases one strong reference
///   via [`bf_rt_rawval_drop`] and returns null.
///
/// Sidecar-backed cells (`header < 0`) are intentionally excluded here; only
/// explicit writes through [`bf_rt_rawval_write_prepare`] may reuse an observed cell.
///
/// # Arguments
/// * `cell` - Owned `RawVal[T]` pointer, or null (returns null).
/// * `ops` - Type descriptor for the boxed element type.
///
/// # Returns
/// `cell` as an uninitialized reuse token if it was inline-unique, or null otherwise.
///
/// # Safety
/// * If non-null, `cell` must represent one owned strong reference to a `RawVal[T]`
///   matching `ops`.
/// * If a non-null token is returned, the caller must immediately repopulate it with
///   [`bf_rt_rawval_alloc_reuse`] (its inner value has already been dropped).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_drop_reuse(cell: *mut u8, ops: *const TypeOps) -> *mut u8 {
    if cell.is_null() {
        return ptr::null_mut();
    }
    // Use `weak::header` (acquire load) so inline counts cannot race with sidecar installation.
    if unsafe { crate::weak::header(cell.cast()) } == 1 {
        let ops = unsafe { &*ops };
        unsafe { ops.drop_elem(cell.add(rawval_val_offset(ops.align))) };
        return cell;
    }
    unsafe { bf_rt_rawval_drop(cell, ops) };
    ptr::null_mut()
}

/// Prepares a `RawVal[T]` cell for an explicit in-place write.
///
/// Unlike [`bf_rt_rawval_drop_reuse`], explicit writes may reuse an observed,
/// thread-local strong-unique cell: [`crate::weak::observer_unique`] accepts both
/// inline `header == 1` and a sidecar-tagged cell whose `strong_rc == 1`. When
/// unique, the old inner `T` is dropped and `cell` is returned with its header
/// preserved so any weak observers continue pointing to the same cell. Otherwise
/// one strong reference is dropped via [`bf_rt_rawval_drop`] and null is returned
/// so the caller allocates a fresh box (detaching from shared/weakly observed state).
///
/// The replacement value must already be evaluated and owned before calling this
/// function so dropping the old value cannot observe a half-written cell or abort
/// before the replacement exists.
///
/// # Arguments
/// * `cell` - Non-null owned `RawVal[T]` pointer to prepare for overwrite.
/// * `ops` - Type descriptor for the boxed element type.
///
/// # Returns
/// `cell` as an unpopulated reuse token when strong-unique, or null if detached.
///
/// # Safety
/// Consumes one owner of a non-null `cell` matching `ops`. The caller must
/// immediately fill a non-null result with [`bf_rt_rawval_alloc_reuse`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_write_prepare(cell: *mut u8, ops: *const TypeOps) -> *mut u8 {
    if unsafe { crate::weak::observer_unique(cell.cast()) } {
        let ops = unsafe { &*ops };
        unsafe { ops.drop_elem(cell.add(rawval_val_offset(ops.align))) };
        cell
    } else {
        unsafe { bf_rt_rawval_drop(cell, ops) };
        ptr::null_mut()
    }
}

/// Releases one strong reference to a `RawVal[T]` box.
///
/// Null pointers are ignored. Delegates reference-count decrement and sidecar
/// synchronization to [`crate::weak::release`]; only the winning last strong owner
/// drops the inner `T` payload and frees the allocation.
///
/// # Arguments
/// * `cell` - Owned `RawVal[T]` pointer, or null.
/// * `ops` - Type descriptor for the boxed element type.
///
/// # Safety
/// If non-null, `cell` must represent one valid strong reference to a `RawVal[T]`
/// allocated with [`bf_rt_rawval_alloc`] using a compatible `ops` layout.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_drop(cell: *mut u8, ops: *const TypeOps) {
    if cell.is_null() {
        return;
    }
    unsafe {
        crate::weak::release(cell.cast(), || {
            let ops = &*ops;
            ops.drop_elem(cell.add(rawval_val_offset(ops.align)));
            bf_free(cell, rawval_alloc_size(ops.size, ops.align));
        });
    }
}

/// Reads the inner `T` value from a borrowed `RawVal[T]` without consuming the box.
///
/// Copies `ops.size` bytes from `cell`'s payload slot into `out_val` and calls
/// [`TypeOps::dup_elem`] on `out_val` so any nested RC-managed values gain an
/// independent strong reference.
///
/// # Arguments
/// * `cell` - Borrowed, non-null `RawVal[T]` pointer.
/// * `out_val` - Destination buffer that receives an owned copy of `T`.
/// * `ops` - Type descriptor for the boxed element type.
///
/// # Safety
/// * `cell` and `ops` must be valid non-null pointers matching the payload type.
/// * When `ops.size > 0`, `out_val` must be valid for writing `ops.size` bytes and
///   must not overlap `cell`'s payload slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_read(
    cell: *const u8,
    out_val: *mut u8,
    ops: *const TypeOps,
) {
    let ops = unsafe { &*ops };
    unsafe {
        let src = cell.add(rawval_val_offset(ops.align));
        if ops.size > 0 {
            ptr::copy_nonoverlapping(src, out_val, ops.size);
        }
        ops.dup_elem(out_val);
    }
}

/// Consumes an owned `RawVal[T]` box and extracts its inner `T` value into `out_val`.
///
/// - When strictly inline-unique (`header == 1`), moves `T` out with zero `dup`
///   calls and frees the box immediately.
/// - Otherwise (shared, immortal, or sidecar-backed), copies `T` into `out_val`,
///   invokes [`TypeOps::dup_elem`] so the remaining owners stay valid, and drops
///   one strong reference via [`bf_rt_rawval_drop`].
///
/// # Arguments
/// * `cell` - Non-null owned `RawVal[T]` pointer consumed by this call.
/// * `out_val` - Destination buffer that receives the extracted owned `T`.
/// * `ops` - Type descriptor for the boxed element type.
///
/// # Safety
/// * `cell` must represent one valid strong reference to a `RawVal[T]` matching `ops`.
/// * When `ops.size > 0`, `out_val` must be valid for writing `ops.size` bytes and
///   must not overlap `cell`'s payload slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_into_inner(
    cell: *mut u8,
    out_val: *mut u8,
    ops: *const TypeOps,
) {
    let ops = unsafe { &*ops };
    let val_off = rawval_val_offset(ops.align);
    if unsafe { crate::weak::header(cell.cast()) } == 1 {
        unsafe {
            if ops.size > 0 {
                ptr::copy_nonoverlapping(cell.add(val_off), out_val, ops.size);
            }
            // Payload ownership moved to `out_val`, so free the box without calling `drop_elem`.
            bf_free(cell, rawval_alloc_size(ops.size, ops.align));
        }
    } else {
        unsafe {
            if ops.size > 0 {
                ptr::copy_nonoverlapping(cell.add(val_off), out_val, ops.size);
            }
            ops.dup_elem(out_val);
            bf_rt_rawval_drop(cell, ops as *const TypeOps);
        }
    }
}

/// Allocates a distinct `header = 1` clone of a borrowed `RawVal[T]` box.
///
/// Copies the inner `T` payload into a newly allocated box and invokes
/// [`TypeOps::dup_elem`] on the new copy so the clone owns independent references
/// to any nested RC-managed values.
///
/// # Arguments
/// * `cell` - Borrowed, non-null `RawVal[T]` pointer to clone.
/// * `ops` - Type descriptor for the boxed element type.
///
/// # Returns
/// A non-null pointer to a new `RawVal[T]` box with inline RC `1`.
///
/// # Safety
/// `cell` and `ops` must be valid non-null pointers matching the payload type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_clone(cell: *const u8, ops: *const TypeOps) -> *mut u8 {
    let ops = unsafe { &*ops };
    let total = rawval_alloc_size(ops.size, ops.align);
    let val_off = rawval_val_offset(ops.align);
    let raw = unsafe { bf_alloc(total, ops.align.max(8)) };
    unsafe {
        *(raw as *mut i64) = 1;
        if ops.size > 0 {
            ptr::copy_nonoverlapping(cell.add(val_off), raw.add(val_off), ops.size);
        }
        ops.dup_elem(raw.add(val_off));
    }
    raw
}

/// Compares two borrowed `RawVal[T]` boxes for equality.
///
/// Short-circuits on pointer identity (`ptr::eq`) before delegating to
/// [`TypeOps::eq_elem`] on the inner payloads.
///
/// # Arguments
/// * `a`, `b` - Borrowed pointers to `RawVal[T]` boxes with the same element type.
/// * `ops` - Type descriptor providing payload alignment and equality comparison.
///
/// # Returns
/// `1` if equal, `0` otherwise.
///
/// # Safety
/// If `a` and `b` differ, both must be valid non-null pointers to `RawVal[T]` boxes
/// matching `ops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_eq(
    a: *const u8,
    b: *const u8,
    ops: *const TypeOps,
) -> u8 {
    if ptr::eq(a, b) {
        return 1;
    }
    let ops = unsafe { &*ops };
    let off = rawval_val_offset(ops.align);
    if unsafe { ops.eq_elem(a.add(off), b.add(off)) } {
        1
    } else {
        0
    }
}

/// Hashes a borrowed `RawVal[T]` by delegating directly to [`TypeOps::hash_elem`].
///
/// # Arguments
/// * `cell` - Borrowed, non-null `RawVal[T]` pointer.
/// * `ops` - Type descriptor providing payload alignment and hashing.
///
/// # Returns
/// The 64-bit hash produced for the boxed inner value.
///
/// # Safety
/// `cell` and `ops` must be valid non-null pointers matching the payload type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_hash(cell: *const u8, ops: *const TypeOps) -> u64 {
    let ops = unsafe { &*ops };
    let off = rawval_val_offset(ops.align);
    unsafe { ops.hash_elem(cell.add(off)) }
}

/// Formats a borrowed `RawVal[T]` as a newly allocated Blowfish `Str` of the form `"RawVal(<inner>)"`.
///
/// Calls [`TypeOps::to_str_elem`] for the inner representation, copies the formatted
/// string into a new `BfBufHeader` allocation, and drops the temporary inner `Str`.
///
/// # Arguments
/// * `cell` - Borrowed, non-null `RawVal[T]` pointer.
/// * `ops` - Type descriptor providing payload alignment and string formatting.
///
/// # Returns
/// An owned pointer to a Blowfish `Str` containing `"RawVal(<inner>)"`.
///
/// # Safety
/// `cell` and `ops` must be valid non-null pointers matching the payload type, and
/// `ops.to_str_elem` must return an owned valid UTF-8 `BfBufHeader` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_to_str(
    cell: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let off = rawval_val_offset(ops.align);
    let inner = unsafe { ops.to_str_elem(cell.add(off)) };
    let res = alloc_str_from_rust(&format!("RawVal({})", unsafe { str_as_rust(inner) }));
    unsafe { bf_rt_str_drop(inner) };
    res
}
