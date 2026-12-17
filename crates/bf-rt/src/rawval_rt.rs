//! Perceus `RawVal[T]` single-value heap box runtime (`LANGUAGE.md §3.1, §4, §8.2`).
//!
//! Layout: `[ header: i64 | <pad to align(T)> | value: T ]`.
//! Supports Perceus FBIP `drop_reuse` + `alloc_reuse` so updating a unique `RawVal` reuses
//! its existing heap cell in-place with zero new allocations.

use crate::mem::{BfBufHeader, align_up, bf_alloc, bf_free, bf_rt_record_fbip_reuse};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::ptr;

#[inline]
const fn rawval_val_offset(elem_align: usize) -> usize {
    align_up(8, elem_align)
}

#[inline]
const fn rawval_alloc_size(elem_size: usize, elem_align: usize) -> usize {
    let a = if elem_align > 8 { elem_align } else { 8 };
    align_up(rawval_val_offset(elem_align) + elem_size, a)
}

/// Allocates a fresh `header = 1` `RawVal[T]` moving owned value from `val_ptr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_alloc(val_ptr: *const u8, ops: *const TypeOps) -> *mut u8 {
    let ops = unsafe { &*ops };
    let total = rawval_alloc_size(ops.size, ops.align);
    let raw = unsafe { bf_alloc(total, ops.align.max(8)) };
    unsafe {
        *(raw as *mut i64) = 1;
        if ops.size > 0 {
            ptr::copy_nonoverlapping(val_ptr, raw.add(rawval_val_offset(ops.align)), ops.size);
        }
    }
    raw
}

/// Perceus `alloc_reuse %tok, RawVal[T](%val)`: if `tok != null`, writes `val` into `tok` in-place
/// (preserves the header, zero heap allocation, records `fbip_reuse`); otherwise allocates a fresh box.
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
        // Both normal reuse and an observed write retain the existing header.
        if ops.size > 0 {
            ptr::copy_nonoverlapping(val_ptr, tok.add(rawval_val_offset(ops.align)), ops.size);
        }
    }
    tok
}

/// Perceus `drop_reuse %x, RawVal[T] -> %tok`:
/// - If `x != null && x->header == 1`: drops inner `T` and returns `x` as a live reuse token!
/// - Otherwise: drops `x` normally and returns `null` token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_drop_reuse(cell: *mut u8, ops: *const TypeOps) -> *mut u8 {
    if cell.is_null() {
        return ptr::null_mut();
    }
    if unsafe { crate::weak::header(cell.cast()) } == 1 {
        let ops = unsafe { &*ops };
        unsafe { ops.drop_elem(cell.add(rawval_val_offset(ops.align))) };
        return cell;
    }
    unsafe { bf_rt_rawval_drop(cell, ops) };
    ptr::null_mut()
}

/// Only explicit writes may reuse an observed, thread-local strong-unique cell.
/// The replacement is already evaluated and owned before the old value drops.
///
/// # Safety
/// Consumes one owner of a cell matching ops. The caller must immediately
/// fill a non-null result with bf_rt_rawval_alloc_reuse.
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

/// Drops one strong reference to `RawVal[T]`, dropping inner `T` and freeing when `header` hits `0`.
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

/// Reads inner `T` out of a borrowed `RawVal[T]` (dupping if `T` is RC-managed).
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

/// Consumes an owned `RawVal[T]` and extracts its inner `T`:
/// - When unique (`header == 1`), moves `T` out with zero `dup` and frees the box immediately.
/// - When shared (`header != 1`), `dup`s `T` and drops `cell`.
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

/// Allocates a distinct fresh `header = 1` clone of `RawVal[T]` with a `dup`'d inner value.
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rawval_hash(cell: *const u8, ops: *const TypeOps) -> u64 {
    let ops = unsafe { &*ops };
    let off = rawval_val_offset(ops.align);
    unsafe { ops.hash_elem(cell.add(off)) }
}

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
