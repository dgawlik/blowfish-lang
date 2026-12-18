//! Perceus CoW `Map[K, V]` runtime (`LANGUAGE.md §3.1 & §8.2`).
//!
//! Single-allocation open-addressing linear-probing hash table with backward-shift deletion
//! (zero tombstones) and per-process SipHash-1-3 hashing:
//! `[ header: i64 | cap: usize | len: usize | states: u8[cap] | <pad> | keys: K[cap] | <pad> | vals: V[cap] ]`.
//! - `cap` is always `0` (immortal empty sentinel) or a power of two (`>= 8`).
//! - In-place mutation when `header == 1`, automatic CoW clone when `header != 1`.

use crate::hash::{SipHash13, bf_rt_hash_combine};
use crate::mem::{BfBufHeader, align_up, bf_alloc, bf_free, empty_buf_ptr};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::ptr;

const HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

pub(crate) struct MapLayout {
    states_off: usize,
    keys_off: usize,
    vals_off: usize,
    total_size: usize,
    align: usize,
}

pub(crate) fn map_layout(cap: usize, k_ops: &TypeOps, v_ops: &TypeOps) -> MapLayout {
    let states_off = HDR_SIZE;
    let keys_off = align_up(states_off + cap, k_ops.align.max(1));
    let vals_off = align_up(keys_off + cap * k_ops.size, v_ops.align.max(1));
    let align = 8.max(k_ops.align).max(v_ops.align);
    let total_size = align_up(vals_off + cap * v_ops.size, align);
    MapLayout {
        states_off,
        keys_off,
        vals_off,
        total_size,
        align,
    }
}

#[inline]
pub(crate) unsafe fn state_ptr(m: *const BfBufHeader, idx: usize, lay: &MapLayout) -> *const u8 {
    unsafe { (m as *const u8).add(lay.states_off + idx) }
}
#[inline]
unsafe fn state_ptr_mut(m: *mut BfBufHeader, idx: usize, lay: &MapLayout) -> *mut u8 {
    unsafe { (m as *mut u8).add(lay.states_off + idx) }
}
#[inline]
pub(crate) unsafe fn key_ptr(
    m: *const BfBufHeader,
    idx: usize,
    lay: &MapLayout,
    k_ops: &TypeOps,
) -> *const u8 {
    unsafe { (m as *const u8).add(lay.keys_off + idx * k_ops.size) }
}
#[inline]
unsafe fn key_ptr_mut(m: *mut BfBufHeader, idx: usize, lay: &MapLayout, k_ops: &TypeOps) -> *mut u8 {
    unsafe { (m as *mut u8).add(lay.keys_off + idx * k_ops.size) }
}
#[inline]
pub(crate) unsafe fn val_ptr(
    m: *const BfBufHeader,
    idx: usize,
    lay: &MapLayout,
    v_ops: &TypeOps,
) -> *const u8 {
    unsafe { (m as *const u8).add(lay.vals_off + idx * v_ops.size) }
}
#[inline]
unsafe fn val_ptr_mut(m: *mut BfBufHeader, idx: usize, lay: &MapLayout, v_ops: &TypeOps) -> *mut u8 {
    unsafe { (m as *mut u8).add(lay.vals_off + idx * v_ops.size) }
}

unsafe fn alloc_map_buf(cap: usize, k_ops: &TypeOps, v_ops: &TypeOps) -> *mut BfBufHeader {
    if cap == 0 {
        return empty_buf_ptr();
    }
    let lay = map_layout(cap, k_ops, v_ops);
    let raw = unsafe { bf_alloc(lay.total_size, lay.align) };
    let hdr = raw as *mut BfBufHeader;
    unsafe {
        (*hdr).header = 1;
        (*hdr).cap = cap;
        (*hdr).len = 0;
        ptr::write_bytes(raw.add(lay.states_off), 0, cap);
    }
    hdr
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_map_new() -> *mut BfBufHeader {
    empty_buf_ptr()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_len(m: *const BfBufHeader) -> usize {
    if m.is_null() { 0 } else { unsafe { (*m).len } }
}

/// Drops one strong reference to `Map[K, V]`, dropping all occupied `(K, V)` entries before freeing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_drop(
    m: *mut BfBufHeader,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) {
    if m.is_null() {
        return;
    }
    unsafe {
        crate::weak::release(m.cast(), || {
            let hdr = &*m;
            let k_ops = &*k_ops;
            let v_ops = &*v_ops;
            let lay = map_layout(hdr.cap, k_ops, v_ops);
            if k_ops.drop_fn.is_some() || v_ops.drop_fn.is_some() {
                for i in 0..hdr.cap {
                    if *state_ptr(m, i, &lay) != 0 {
                        k_ops.drop_elem(key_ptr_mut(m, i, &lay, k_ops));
                        v_ops.drop_elem(val_ptr_mut(m, i, &lay, v_ops));
                    }
                }
            }
            bf_free(m as *mut u8, lay.total_size);
        });
    }
}

#[inline]
unsafe fn find_slot(
    m: *const BfBufHeader,
    key: *const u8,
    k_ops: &TypeOps,
    v_ops: &TypeOps,
) -> Option<usize> {
    let cap = unsafe { (*m).cap };
    if cap == 0 {
        return None;
    }
    let lay = map_layout(cap, k_ops, v_ops);
    let mask = cap - 1;
    let mut idx = (unsafe { k_ops.hash_elem(key) } as usize) & mask;
    for _ in 0..cap {
        if unsafe { *state_ptr(m, idx, &lay) } == 0 {
            return None;
        }
        if unsafe { k_ops.eq_elem(key_ptr(m, idx, &lay, k_ops), key) } {
            return Some(idx);
        }
        idx = (idx + 1) & mask;
    }
    None
}

/// Inserts an owned `(key, val)` pair into a unique `Map` that is guaranteed to have spare room.
unsafe fn insert_unique_no_grow(
    m: *mut BfBufHeader,
    key: *const u8,
    val: *const u8,
    k_ops: &TypeOps,
    v_ops: &TypeOps,
) {
    let cap = unsafe { (*m).cap };
    let lay = map_layout(cap, k_ops, v_ops);
    let mask = cap - 1;
    let mut idx = (unsafe { k_ops.hash_elem(key) } as usize) & mask;
    loop {
        if unsafe { *state_ptr(m, idx, &lay) } == 0 {
            unsafe {
                *state_ptr_mut(m, idx, &lay) = 1;
                if k_ops.size > 0 {
                    ptr::copy_nonoverlapping(key, key_ptr_mut(m, idx, &lay, k_ops), k_ops.size);
                }
                if v_ops.size > 0 {
                    ptr::copy_nonoverlapping(val, val_ptr_mut(m, idx, &lay, v_ops), v_ops.size);
                }
                (*m).len += 1;
            }
            return;
        }
        if unsafe { k_ops.eq_elem(key_ptr(m, idx, &lay, k_ops), key) } {
            // Overwrite existing entry: drop old key & old val, move in new key & val.
            unsafe {
                let kp = key_ptr_mut(m, idx, &lay, k_ops);
                let vp = val_ptr_mut(m, idx, &lay, v_ops);
                k_ops.drop_elem(kp);
                v_ops.drop_elem(vp);
                if k_ops.size > 0 {
                    ptr::copy_nonoverlapping(key, kp, k_ops.size);
                }
                if v_ops.size > 0 {
                    ptr::copy_nonoverlapping(val, vp, v_ops.size);
                }
            }
            return;
        }
        idx = (idx + 1) & mask;
    }
}

/// Ensures `m` is unique (`header == 1`) and has capacity for `min_entries` at <= 70% load factor.
unsafe fn ensure_unique_map(
    m: *mut BfBufHeader,
    min_entries: usize,
    k_ops: &TypeOps,
    v_ops: &TypeOps,
) -> *mut BfBufHeader {
    let cap = unsafe { (*m).cap };
    let needs_grow = cap == 0 || (min_entries * 10 > cap * 7);

    if unsafe { crate::weak::header(m.cast()) } == 1 && !needs_grow {
        return m;
    }

    let mut new_cap = cap.max(8);
    while min_entries * 10 > new_cap * 7 {
        new_cap = new_cap
            .checked_mul(2)
            .unwrap_or_else(|| crate::panic_str("Map capacity overflow"));
    }

    let new_m = unsafe { alloc_map_buf(new_cap, k_ops, v_ops) };
    let old_lay = map_layout(cap, k_ops, v_ops);

    if unsafe { crate::weak::header(m.cast()) } == 1 {
        // Unique grow: move entries directly into `new_m` without dup/drop!
        for i in 0..cap {
            if unsafe { *state_ptr(m, i, &old_lay) } != 0 {
                unsafe {
                    insert_unique_no_grow(
                        new_m,
                        key_ptr(m, i, &old_lay, k_ops),
                        val_ptr(m, i, &old_lay, v_ops),
                        k_ops,
                        v_ops,
                    );
                }
            }
        }
        if cap > 0 {
            unsafe { bf_free(m as *mut u8, old_lay.total_size) };
        }
    } else {
        // Shared CoW clone: dup every occupied `(key, val)` into `new_m` and drop old `m`.
        for i in 0..cap {
            if unsafe { *state_ptr(m, i, &old_lay) } != 0 {
                unsafe {
                    let kp = key_ptr(m, i, &old_lay, k_ops);
                    let vp = val_ptr(m, i, &old_lay, v_ops);
                    k_ops.dup_elem(kp);
                    v_ops.dup_elem(vp);
                    insert_unique_no_grow(new_m, kp, vp, k_ops, v_ops);
                }
            }
        }
        unsafe { bf_rt_map_drop(m, k_ops as *const TypeOps, v_ops as *const TypeOps) };
    }

    new_m
}

/// Inserts owned `(key, val)` into `m`, returning updated `Map` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_insert(
    m: *mut BfBufHeader,
    key: *const u8,
    val: *const u8,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) -> *mut BfBufHeader {
    let k_ops = unsafe { &*k_ops };
    let v_ops = unsafe { &*v_ops };
    let old_len = unsafe { (*m).len };
    let m = unsafe { ensure_unique_map(m, old_len + 1, k_ops, v_ops) };
    unsafe { insert_unique_no_grow(m, key, val, k_ops, v_ops) };
    m
}

/// Removes `key` (borrowed), moving removed value into `out_val` (`1` = `#Ok(V)`, `0` = `#Missing`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_remove(
    m_inout: *mut *mut BfBufHeader,
    key: *const u8,
    out_val: *mut u8,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) -> u8 {
    let k_ops = unsafe { &*k_ops };
    let v_ops = unsafe { &*v_ops };
    let m = unsafe { *m_inout };
    if unsafe { find_slot(m, key, k_ops, v_ops) }.is_none() {
        return 0;
    }
    let len = unsafe { (*m).len };
    let m = unsafe { ensure_unique_map(m, len, k_ops, v_ops) };
    let slot = unsafe { find_slot(m, key, k_ops, v_ops) }.expect("slot must exist after CoW");
    let cap = unsafe { (*m).cap };
    let lay = map_layout(cap, k_ops, v_ops);
    let mask = cap - 1;

    unsafe {
        k_ops.drop_elem(key_ptr_mut(m, slot, &lay, k_ops));
        if v_ops.size > 0 {
            ptr::copy_nonoverlapping(val_ptr(m, slot, &lay, v_ops), out_val, v_ops.size);
        }
        *state_ptr_mut(m, slot, &lay) = 0;
        (*m).len -= 1;

        // Backward-shift deletion preserves linear-probing invariant with zero tombstones.
        let mut hole = slot;
        let mut cur = (slot + 1) & mask;
        while *state_ptr(m, cur, &lay) != 0 {
            let home = (k_ops.hash_elem(key_ptr(m, cur, &lay, k_ops)) as usize) & mask;
            let dist_cur = cur.wrapping_sub(home) & mask;
            let dist_hole = hole.wrapping_sub(home) & mask;
            if dist_hole < dist_cur {
                *state_ptr_mut(m, hole, &lay) = 1;
                *state_ptr_mut(m, cur, &lay) = 0;
                if k_ops.size > 0 {
                    ptr::copy_nonoverlapping(
                        key_ptr(m, cur, &lay, k_ops),
                        key_ptr_mut(m, hole, &lay, k_ops),
                        k_ops.size,
                    );
                }
                if v_ops.size > 0 {
                    ptr::copy_nonoverlapping(
                        val_ptr(m, cur, &lay, v_ops),
                        val_ptr_mut(m, hole, &lay, v_ops),
                        v_ops.size,
                    );
                }
                hole = cur;
            }
            cur = (cur + 1) & mask;
        }

        *m_inout = m;
    }
    1
}

/// Lookup for byte keys and plain 64-bit integer values. Both signed and
/// unsigned values have the same layout and require no ownership operations.
/// Use the ordinary probe so insertion, removal and lookup always agree.
///
/// # Safety
/// The map and borrowed key must have these layouts and out must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_get_bytes_word(
    m: *const BfBufHeader,
    key: *const u8,
    out: *mut u64,
) -> u8 {
    let k = &crate::OPS_BYTES;
    let v = crate::OPS_U64;
    let Some(slot) = (unsafe { find_slot(m, key, k, v) }) else {
        return 0;
    };
    unsafe {
        let lay = map_layout((*m).cap, k, v);
        *out = *val_ptr(m, slot, &lay, v).cast::<u64>();
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_get(
    m: *const BfBufHeader,
    key: *const u8,
    out_val: *mut u8,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) -> u8 {
    let k_ops = unsafe { &*k_ops };
    let v_ops = unsafe { &*v_ops };
    let Some(slot) = (unsafe { find_slot(m, key, k_ops, v_ops) }) else {
        return 0;
    };
    let lay = map_layout(unsafe { (*m).cap }, k_ops, v_ops);
    unsafe {
        if v_ops.size > 0 {
            ptr::copy_nonoverlapping(val_ptr(m, slot, &lay, v_ops), out_val, v_ops.size);
        }
        v_ops.dup_elem(out_val);
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_contains_key(
    m: *const BfBufHeader,
    key: *const u8,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) -> u8 {
    let k_ops = unsafe { &*k_ops };
    let v_ops = unsafe { &*v_ops };
    if unsafe { find_slot(m, key, k_ops, v_ops) }.is_some() {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_index(
    m: *const BfBufHeader,
    key: *const u8,
    out_val: *mut u8,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) {
    let hit = unsafe { bf_rt_map_get(m, key, out_val, k_ops, v_ops) };
    if hit == 0 {
        let ks = unsafe { (*k_ops).to_str_elem(key) };
        let msg = format!("Map key not found: {}", unsafe { str_as_rust(ks) });
        unsafe { bf_rt_str_drop(ks) };
        crate::panic_str(&msg);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_clear(
    m: *mut BfBufHeader,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) -> *mut BfBufHeader {
    let k_ops = unsafe { &*k_ops };
    let v_ops = unsafe { &*v_ops };
    if unsafe { crate::weak::header(m.cast()) } == 1 {
        let hdr = unsafe { &mut *m };
        let lay = map_layout(hdr.cap, k_ops, v_ops);
        for i in 0..hdr.cap {
            if unsafe { *state_ptr(m, i, &lay) } != 0 {
                unsafe {
                    k_ops.drop_elem(key_ptr_mut(m, i, &lay, k_ops));
                    v_ops.drop_elem(val_ptr_mut(m, i, &lay, v_ops));
                    *state_ptr_mut(m, i, &lay) = 0;
                }
            }
        }
        hdr.len = 0;
        m
    } else {
        unsafe { bf_rt_map_drop(m, k_ops as *const TypeOps, v_ops as *const TypeOps) };
        empty_buf_ptr()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_eq(
    a: *const BfBufHeader,
    b: *const BfBufHeader,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) -> u8 {
    if ptr::eq(a, b) {
        return 1;
    }
    let la = unsafe { (*a).len };
    let lb = unsafe { (*b).len };
    if la != lb {
        return 0;
    }
    if la == 0 {
        return 1;
    }
    let k_ops = unsafe { &*k_ops };
    let v_ops = unsafe { &*v_ops };
    let cap_a = unsafe { (*a).cap };
    let cap_b = unsafe { (*b).cap };
    let lay_a = map_layout(cap_a, k_ops, v_ops);
    let lay_b = map_layout(cap_b, k_ops, v_ops);

    for i in 0..cap_a {
        if unsafe { *state_ptr(a, i, &lay_a) } != 0 {
            let ka = unsafe { key_ptr(a, i, &lay_a, k_ops) };
            let Some(slot_b) = (unsafe { find_slot(b, ka, k_ops, v_ops) }) else {
                return 0;
            };
            let va = unsafe { val_ptr(a, i, &lay_a, v_ops) };
            let vb = unsafe { val_ptr(b, slot_b, &lay_b, v_ops) };
            if !unsafe { v_ops.eq_elem(va, vb) } {
                return 0;
            }
        }
    }
    1
}

/// Order-independent structural hash for `Map[K, V]` so `a == b => hash(a) == hash(b)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_hash(
    m: *const BfBufHeader,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) -> u64 {
    let k_ops = unsafe { &*k_ops };
    let v_ops = unsafe { &*v_ops };
    let cap = unsafe { (*m).cap };
    let len = unsafe { (*m).len };
    let lay = map_layout(cap, k_ops, v_ops);
    let mut acc: u64 = 0;
    for i in 0..cap {
        if unsafe { *state_ptr(m, i, &lay) } != 0 {
            let kh = unsafe { k_ops.hash_elem(key_ptr(m, i, &lay, k_ops)) };
            let vh = unsafe { v_ops.hash_elem(val_ptr(m, i, &lay, v_ops)) };
            acc = acc.wrapping_add(bf_rt_hash_combine(kh, vh));
        }
    }
    let mut h = SipHash13::new();
    h.write_u64(len as u64);
    h.write_u64(acc);
    h.finish()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_to_str(
    m: *const BfBufHeader,
    k_ops: *const TypeOps,
    v_ops: *const TypeOps,
) -> *mut BfBufHeader {
    let k_ops = unsafe { &*k_ops };
    let v_ops = unsafe { &*v_ops };
    let cap = unsafe { (*m).cap };
    let lay = map_layout(cap, k_ops, v_ops);
    let mut entries = Vec::new();
    for i in 0..cap {
        if unsafe { *state_ptr(m, i, &lay) } != 0 {
            let ks = unsafe { k_ops.to_str_elem(key_ptr(m, i, &lay, k_ops)) };
            let vs = unsafe { v_ops.to_str_elem(val_ptr(m, i, &lay, v_ops)) };
            entries.push(format!("{}: {}", unsafe { str_as_rust(ks) }, unsafe {
                str_as_rust(vs)
            }));
            unsafe {
                bf_rt_str_drop(ks);
                bf_rt_str_drop(vs);
            }
        }
    }
    // Sort rendered entries for deterministic `to_str` output across per-process SipHash seeds!
    entries.sort();
    let mut out = String::from("{");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(e);
    }
    out.push('}');
    alloc_str_from_rust(&out)
}
