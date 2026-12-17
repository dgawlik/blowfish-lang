//! Perceus CoW `Vec[T]` runtime (`LANGUAGE.md §3.1 & §8.2`).
//!
//! Layout: `[ header: i64 | cap: usize | len: usize | <pad to align(T)> | data: T[cap] ]`.
//! - For `align(T) <= 8` (including `u8`), data starts at byte 24 — 100% layout-identical to
//!   `Bytes` backing buffer so `Bytes.from(v: Vec[u8])` is zero-copy!
//! - 1.5x geometric growth (min capacity 4) backed by `mimalloc`.
//! - In-place mutation when `header == 1`; automatic CoW clone when `header != 1`.

use crate::hash::SipHash13;
use crate::mem::{BfBufHeader, align_up, bf_alloc, bf_free, empty_buf_ptr};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::ptr;

const BUF_HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

#[inline]
const fn vec_data_offset(elem_align: usize) -> usize {
    align_up(BUF_HDR_SIZE, elem_align)
}

#[inline]
const fn vec_alloc_size(cap: usize, elem_size: usize, elem_align: usize) -> usize {
    vec_data_offset(elem_align) + cap * elem_size
}

#[inline]
unsafe fn vec_elem_ptr(v: *const BfBufHeader, idx: usize, ops: &TypeOps) -> *const u8 {
    unsafe { (v as *const u8).add(vec_data_offset(ops.align) + idx * ops.size) }
}

#[inline]
unsafe fn vec_elem_ptr_mut(v: *mut BfBufHeader, idx: usize, ops: &TypeOps) -> *mut u8 {
    unsafe { (v as *mut u8).add(vec_data_offset(ops.align) + idx * ops.size) }
}

unsafe fn alloc_vec_buf(cap: usize, ops: &TypeOps) -> *mut BfBufHeader {
    if cap == 0 {
        return empty_buf_ptr();
    }
    let total = vec_alloc_size(cap, ops.size, ops.align);
    let raw = unsafe { bf_alloc(total, ops.align.max(8)) };
    let hdr = raw as *mut BfBufHeader;
    unsafe {
        (*hdr).header = 1;
        (*hdr).cap = cap;
        (*hdr).len = 0;
    }
    hdr
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_vec_new() -> *mut BfBufHeader {
    empty_buf_ptr()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_with_capacity(cap: usize, ops: *const TypeOps) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    unsafe { alloc_vec_buf(cap, ops) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_len(v: *const BfBufHeader) -> usize {
    if v.is_null() { 0 } else { unsafe { (*v).len } }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_cap(v: *const BfBufHeader) -> usize {
    if v.is_null() { 0 } else { unsafe { (*v).cap } }
}

/// Drops one strong reference to a `Vec[T]`, dropping all initialized elements before freeing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_vec_drop(v: *mut BfBufHeader, ops: *const TypeOps) {
    if v.is_null() {
        return;
    }
    unsafe {
        crate::weak::release(v.cast(), || {
            let hdr = &*v;
            let ops = &*ops;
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
/// Returns the (possibly newly allocated) unique `*mut BfBufHeader`.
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
        // In-place 1.5x growth (min capacity 4): move elements without dup/drop!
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

/// Pushes an **owned** element (read from `item_ptr`) onto `v`, returning the updated `Vec` handle.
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

/// Pops the last element into `out_item` (returns `1` for `#Ok(T)`, `0` for `#Empty`).
/// Updates `*v_inout` with the new `Vec` handle.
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

/// Swap-removes element at `idx` into `out_item` (`1` = `#Ok(T)`, `0` = `#OutOfBounds`).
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

/// Clears all elements. When unique (`header == 1`), retains capacity in-place; otherwise drops
/// the shared reference and returns the empty sentinel.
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

/// Shrinks capacity to exact `len` (in-place realloc+free when unique, CoW-clone when shared).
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
            let old_total = vec_alloc_size(cap, ops.size, ops.align);
            bf_free(v as *mut u8, old_total);
        } else {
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

/// Reads element at `idx` into `out_item` (dupping RC elements). Returns `1` on hit, `0` on OOB.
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

/// Bounds-checked indexing `v[idx]` (traps exit `101` on OOB; dups RC elements).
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

/// Sets `v[idx] = item` (bounds-checked, CoW if shared, drops replaced element, consumes `item`).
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
        ops.drop_elem(slot);
        if ops.size > 0 {
            ptr::copy_nonoverlapping(item_ptr, slot, ops.size);
        }
    }
    v
}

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

/// # Safety
/// Caller owns v and must pair this move with restore on the returned unique
/// buffer before observing, sharing or dropping it. out has room for one T.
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
            ptr::copy_nonoverlapping(vec_elem_ptr(v, idx, &*ops), out, (*ops).size);
        }
        v
    }
}

/// # Safety
/// v and idx must identify an open slot from vec_take. Consumes the value at item.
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
