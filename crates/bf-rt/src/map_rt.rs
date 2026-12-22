//! Perceus copy-on-write `Map[K, V]` runtime (`LANGUAGE.md §3.1 & §8.2`).
//!
//! Provides a generic, single-allocation open-addressing hash table parameterized by runtime
//! [`TypeOps`] descriptors for keys and values, consumed both by generated code
//! (`bf-codegen::rt_abi`) and by [`type_ops::make_map_ops`](crate::type_ops::make_map_ops).
//!
//! # Memory Layout
//! Each non-empty map lives in a single `mimalloc` allocation laid out by [`map_layout`]:
//!
//! ```text
//! [ header: i64 | cap: usize | len: usize | states: u8[cap] | <pad> | keys: K[cap] | <pad> | vals: V[cap] ]
//! ```
//!
//! The layout helper and read-only slot pointer helpers (`state_ptr`, `key_ptr`, `val_ptr`) are
//! `pub(crate)` so [`crate::transfer`] can traverse live map entries during cross-thread value
//! tracing without duplicating offset arithmetic.
//!
//! # Structural Invariants
//! - `cap` is either `0` (the immortal [`EMPTY_BUF_SENTINEL`](crate::mem::EMPTY_BUF_SENTINEL)) or
//!   a power of two `>= 8`, allowing bucket indexing via bitmask `hash & (cap - 1)`.
//! - Each `states[i]` byte is `0` (empty) or `1` (occupied). Deletions use backward-shift
//!   compaction with zero tombstones, so linear probing can stop at the first empty slot.
//! - On growth, capacity is sized to maintain a load factor `<= 70%` (`len * 10 <= cap * 7`),
//!   guaranteeing at least one empty slot exists for probing to terminate.
//! - Hashing uses the per-process random SipHash-1-3 key initialized in `bf_rt_init`.
//!
//! # Reference-Count & CoW Invariant
//! Buffer headers use the biased Perceus RC encoding read via [`crate::weak::header`]:
//! - `header == 1`: uniquely owned thread-local buffer (mutated in place).
//! - `header > 1`: shared thread-local buffer (CoW-cloned on mutation).
//! - `header == 0`: immortal static `.rodata` sentinel (never mutated or freed).
//! - `header < 0`: shared-immutable atomic or sidecar-table RC (CoW-cloned on mutation).
//!
//! # ABI Conventions
//! All `#[unsafe(no_mangle)] extern "C"` functions form the runtime C ABI. Fallible lookup and
//! removal operations return `u8` (`1` for hit / `#Ok`, `0` for miss / `#Missing`). Unrecoverable
//! errors (missing key in [`bf_rt_map_index`], capacity overflow, OOM) abort via
//! [`crate::panic_str`].

use crate::hash::{SipHash13, bf_rt_hash_combine};
use crate::mem::{BfBufHeader, align_up, bf_alloc, bf_free, empty_buf_ptr};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::ptr;

/// Byte size of the 24-byte [`BfBufHeader`] prefix preceding the state-byte array.
const HDR_SIZE: usize = std::mem::size_of::<BfBufHeader>();

/// Precomputed byte offsets, allocation size, and alignment for a `Map[K, V]` buffer.
///
/// Computed on demand from `(cap, k_ops, v_ops)` rather than stored in the header, keeping
/// every collection header uniformly 24 bytes ([`BfBufHeader`]).
pub(crate) struct MapLayout {
    /// Byte offset from the buffer header to the `states: u8[cap]` array.
    states_off: usize,
    /// Byte offset from the buffer header to the aligned `keys: K[cap]` array.
    keys_off: usize,
    /// Byte offset from the buffer header to the aligned `vals: V[cap]` array.
    vals_off: usize,
    /// Total allocation size in bytes, rounded up to [`Self::align`].
    total_size: usize,
    /// Allocation alignment in bytes (at least 8 to satisfy [`BfBufHeader`]).
    align: usize,
}

/// Computes the single-allocation [`MapLayout`] for `cap` slots given key and value [`TypeOps`].
///
/// Alignment is clamped to at least `1` for each element array (guarding against degenerate
/// zero-alignment descriptors) and at least `8` overall so [`BfBufHeader`] remains properly
/// aligned. `total_size` is rounded up to `align` to satisfy the `bf_alloc`/`bf_free` contract.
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

/// Returns a const pointer to the occupancy state byte (`0` = empty, `1` = occupied) at `idx`.
///
/// # Safety
/// `m` must point to a valid map buffer laid out by `lay`, and `idx < (*m).cap`.
#[inline]
pub(crate) unsafe fn state_ptr(m: *const BfBufHeader, idx: usize, lay: &MapLayout) -> *const u8 {
    unsafe { (m as *const u8).add(lay.states_off + idx) }
}

/// Returns a mutable pointer to the occupancy state byte at `idx`.
///
/// # Safety
/// `m` must point to a uniquely owned map buffer laid out by `lay`, and `idx < (*m).cap`.
#[inline]
unsafe fn state_ptr_mut(m: *mut BfBufHeader, idx: usize, lay: &MapLayout) -> *mut u8 {
    unsafe { (m as *mut u8).add(lay.states_off + idx) }
}

/// Returns a const pointer to key slot `idx` (stride `k_ops.size`).
///
/// For zero-sized keys (`k_ops.size == 0`), all indices alias `lay.keys_off`; callers guard
/// raw byte copies with `k_ops.size > 0`.
///
/// # Safety
/// `m` must point to a valid map buffer laid out by `lay` for `k_ops`, and `idx < (*m).cap`.
#[inline]
pub(crate) unsafe fn key_ptr(
    m: *const BfBufHeader,
    idx: usize,
    lay: &MapLayout,
    k_ops: &TypeOps,
) -> *const u8 {
    unsafe { (m as *const u8).add(lay.keys_off + idx * k_ops.size) }
}

/// Returns a mutable pointer to key slot `idx` (stride `k_ops.size`).
///
/// # Safety
/// `m` must point to a uniquely owned map buffer laid out by `lay` for `k_ops`, and
/// `idx < (*m).cap`.
#[inline]
unsafe fn key_ptr_mut(m: *mut BfBufHeader, idx: usize, lay: &MapLayout, k_ops: &TypeOps) -> *mut u8 {
    unsafe { (m as *mut u8).add(lay.keys_off + idx * k_ops.size) }
}

/// Returns a const pointer to value slot `idx` (stride `v_ops.size`).
///
/// For zero-sized values (`v_ops.size == 0`), all indices alias `lay.vals_off`; callers guard
/// raw byte copies with `v_ops.size > 0`.
///
/// # Safety
/// `m` must point to a valid map buffer laid out by `lay` for `v_ops`, and `idx < (*m).cap`.
#[inline]
pub(crate) unsafe fn val_ptr(
    m: *const BfBufHeader,
    idx: usize,
    lay: &MapLayout,
    v_ops: &TypeOps,
) -> *const u8 {
    unsafe { (m as *const u8).add(lay.vals_off + idx * v_ops.size) }
}

/// Returns a mutable pointer to value slot `idx` (stride `v_ops.size`).
///
/// # Safety
/// `m` must point to a uniquely owned map buffer laid out by `lay` for `v_ops`, and
/// `idx < (*m).cap`.
#[inline]
unsafe fn val_ptr_mut(m: *mut BfBufHeader, idx: usize, lay: &MapLayout, v_ops: &TypeOps) -> *mut u8 {
    unsafe { (m as *mut u8).add(lay.vals_off + idx * v_ops.size) }
}

/// Allocates a fresh uniquely owned (`header = 1`) map buffer with `cap` empty slots.
///
/// Returns the immortal [`empty_buf_ptr`] sentinel without allocating when `cap == 0`.
/// Only the `states[0..cap]` array is zeroed; key and value slots remain uninitialized until
/// their corresponding state byte is set to `1`.
///
/// # Safety
/// `cap` must be `0` or a power of two `>= 8`, and `k_ops`/`v_ops` must accurately describe the
/// stored key and value types.
///
/// # Panics
/// Aborts the process via [`bf_alloc`] / [`crate::panic_str`] on out-of-memory.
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

/// Returns an empty `Map[K, V]` handle backed by the immortal static empty sentinel.
///
/// Performs no heap allocation; the returned pointer is non-null so the `Map?` null niche
/// remains distinct from an empty map.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_map_new() -> *mut BfBufHeader {
    empty_buf_ptr()
}

/// Returns the number of occupied entries in `m`, or `0` if `m` is null (`Map?` niche).
///
/// # Safety
/// `m` must be null or point to a valid map [`BfBufHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_map_len(m: *const BfBufHeader) -> usize {
    if m.is_null() { 0 } else { unsafe { (*m).len } }
}

/// Drops one strong reference to `Map[K, V]`, dropping all occupied `(K, V)` entries before freeing.
///
/// Null pointers and immortal sentinels (`header == 0`, which includes all `cap == 0` maps) are
/// no-ops handled inside [`crate::weak::release`], so the destructor closure only runs on
/// heap-allocated maps whose final strong reference has been released.
///
/// # Safety
/// `m` must be null or a valid map [`BfBufHeader`] matching `k_ops` and `v_ops`, and the caller
/// must own one strong reference to `m`.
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
            // Skip scanning every slot when neither keys nor values need destructors.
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

/// Locates the occupied slot containing `key` via linear probing.
///
/// Returns `Some(slot)` on a match or `None` when `cap == 0` or the probe chain terminates at an
/// empty slot (`0`). Relies on backward-shift deletion keeping probe chains tombstone-free; the
/// `0..cap` loop bound additionally guarantees termination even if invariants were broken.
///
/// # Safety
/// `m` must point to a valid map [`BfBufHeader`] with `cap == 0` or a power-of-two capacity
/// matching `k_ops` and `v_ops`, and `key` must point to a valid borrowed `K`.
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
///
/// If an equal key already occupies a slot, both the old key and old value are dropped before
/// overwriting with the incoming bytes (dropping the old key matters because equal keys can hold
/// distinct owned allocations or RC handles, such as `Str`, `Bytes`, or canonicalized floats).
/// Otherwise the first empty slot on the probe chain is marked occupied and `len` is incremented.
///
/// # Safety
/// `m` must be uniquely owned (`header == 1`), have at least one empty slot (`cap > len`), and
/// match `k_ops`/`v_ops`. `key` and `val` must be valid, owned values of `k_ops`/`v_ops` that
/// do not alias slots inside `m`.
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
///
/// Returns `m` unchanged when it is already uniquely owned and satisfies
/// `min_entries * 10 <= cap * 7`. Otherwise allocates a fresh power-of-two buffer (`>= 8`) and:
/// - **Unique grow** (`header == 1`): moves occupied `(key, val)` bytes verbatim into the new
///   buffer without `dup`/`drop` traffic and frees the old buffer directly.
/// - **Shared CoW clone** (`header != 1`, including immortal `header == 0` and negative
///   atomic/sidecar RC): retains each occupied `(key, val)` for the new buffer and drops the
///   caller's strong reference to `m`.
///
/// # Safety
/// `m` must be a valid map [`BfBufHeader`] matching `k_ops` and `v_ops`, and the caller must own
/// one strong reference to `m`.
///
/// # Panics
/// Aborts via [`crate::panic_str`] on capacity overflow or out-of-memory.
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
///
/// Consumes ownership of `m`, `key`, and `val`. Mutates `m` in place when it is uniquely owned
/// and has spare room; otherwise CoW-clones and/or grows first. Requests room for `old_len + 1`
/// even on key overwrite to guarantee space in a single probe pass.
///
/// # Safety
/// `m` must be a valid map [`BfBufHeader`] matching `k_ops` and `v_ops`. `key` and `val` must be
/// valid owned values of `k_ops`/`v_ops`.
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
///
/// Probes before ensuring uniqueness so removing a missing key from a shared map returns `0`
/// without triggering a CoW clone. On a hit, drops the stored key, moves the value bytes into
/// `out_val` (transferring ownership to the caller), updates `*m_inout`, and compacts subsequent
/// entries using backward-shift deletion to preserve tombstone-free linear probing.
///
/// # Safety
/// `m_inout` must be a valid pointer to an owned map [`BfBufHeader`] matching `k_ops` and
/// `v_ops`. `key` must point to a valid borrowed `K`, and `out_val` must be writable for
/// `v_ops.size` bytes when the key is found.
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
    // Check existence before CoW-cloning so missing-key removals stay allocation-free.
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
            // Shift `cur` into `hole` iff doing so strictly reduces its forward probe distance
            // modulo `cap`, which prevents pulling an entry backward past its `home` bucket.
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

/// Fast-path lookup for `Bytes` keys and plain 64-bit integer values.
///
/// Both signed (`i64`) and unsigned (`u64`) values share the same 8-byte layout and require no
/// ownership operations, avoiding indirect `TypeOps` calls. Delegates to [`find_slot`] with
/// [`crate::OPS_BYTES`] and [`crate::OPS_U64`] so insertion, removal, and lookup always share
/// identical layout and probing logic. Returns `1` on hit (writing the value to `out`) or `0` on
/// miss.
///
/// # Safety
/// The map and borrowed key must match `OPS_BYTES`/`OPS_U64` layouts, and `out` must be writable.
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

/// Looks up borrowed `key` in `m`, writing an owned clone of its value into `out_val`.
///
/// Returns `1` on hit (after calling `v_ops.dup_elem` on the copied value) or `0` on miss
/// (leaving `out_val` untouched).
///
/// # Safety
/// `m` must be a valid map [`BfBufHeader`] matching `k_ops` and `v_ops`. `key` must point to a
/// valid borrowed `K`, and `out_val` must be writable for `v_ops.size` bytes on hit.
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

/// Returns `1` if `m` contains borrowed `key`, or `0` otherwise.
///
/// Performs no allocation and does not retain or clone the associated value.
///
/// # Safety
/// `m` must be a valid map [`BfBufHeader`] matching `k_ops` and `v_ops`, and `key` must point to
/// a valid borrowed `K`.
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

/// Checked lookup for `m[key]`, writing an owned clone of the value into `out_val`.
///
/// # Safety
/// Same safety requirements as [`bf_rt_map_get`].
///
/// # Panics
/// Formats the missing key via `k_ops.to_str_elem`, releases the temporary string, and aborts via
/// [`crate::panic_str`] when `key` is not present in `m`.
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

/// Removes all entries from `m`, returning the emptied `Map` handle.
///
/// Consumes one strong reference to `m`. When `m` is uniquely owned (`header == 1`), drops every
/// occupied `(K, V)` pair in place, clears the state bytes, resets `len` to `0`, and retains the
/// existing capacity for reuse. Otherwise drops the caller's reference and returns the immortal
/// empty sentinel without allocating.
///
/// # Safety
/// `m` must be a valid map [`BfBufHeader`] matching `k_ops` and `v_ops`, and the caller must own
/// one strong reference to `m`.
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

/// Checks structural equality between maps `a` and `b`, returning `1` if equal or `0` otherwise.
///
/// Fast-paths pointer identity, mismatched lengths, and empty maps before verifying that every
/// key in `a` exists in `b` with an equal value according to `v_ops.eq_elem`. Independent of
/// table capacity and bucket placement.
///
/// # Safety
/// `a` and `b` must be valid map [`BfBufHeader`] pointers matching `k_ops` and `v_ops`.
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
///
/// Accumulates per-entry hashes with wrapping addition (commutative and associative, so the
/// result does not depend on insertion order, capacity, or bucket layout), then mixes `len` and
/// the accumulator through [`SipHash13`] keyed with the per-process seed.
///
/// # Safety
/// `m` must be a valid map [`BfBufHeader`] matching `k_ops` and `v_ops`.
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

/// Formats `m` as a deterministic Blowfish `Str` of the form `{k1: v1, k2: v2, ...}`.
///
/// Releases each temporary key and value string immediately after formatting its pair, then
/// sorts the rendered entries lexicographically so output is stable across runs despite
/// randomized per-process SipHash seeds. Returns a newly allocated owned `Str` handle (or the
/// immortal empty sentinel only if empty — note `"{}"` is non-empty).
///
/// # Safety
/// `m` must be a valid map [`BfBufHeader`] matching `k_ops` and `v_ops`.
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
