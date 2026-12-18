//! `mimalloc`-backed allocator, 8-byte signed biased Perceus RC headers, and RC/leak statistics.
//!
//! Header layout (`LANGUAGE.md §4 & §8.2`):
//! - `header > 0` (`1, 2, ...`): thread-local inline non-atomic RC (`header == 1` is unique).
//! - `header == 0`: immortal static `.rodata` sentinel (no-op on `dup`/`drop`; never unique).
//! - `header < 0`: shared-immutable atomic RC (even) and sidecar table (odd).

use std::sync::atomic::{AtomicUsize, Ordering};

/// Common 8-byte biased Perceus RC header at offset 0 of every heap-allocated object.
#[repr(C)]
pub struct BfHeader {
    pub header: i64,
}

/// Flexible buffer header shared by `Str`, `Bytes` backing buffers, and `Vec[T]` (`LANGUAGE.md §8.2`).
/// Exactly 24 bytes: `[ header: i64 | cap: usize | init_len: usize | data... ]`.
#[repr(C)]
pub struct BfBufHeader {
    pub header: i64,
    pub cap: usize,
    pub len: usize,
}

/// Static immortal empty buffer sentinel (`header = 0`, `cap = 0`, `len = 0`).
/// Non-null so nullable `T?` `0x0` niche remains distinct from empty `Str`/`Bytes`/`Vec`.
#[repr(C, align(16))]
pub struct ImmortalEmptyBuf {
    pub hdr: BfBufHeader,
}

pub static EMPTY_BUF_SENTINEL: ImmortalEmptyBuf = ImmortalEmptyBuf {
    hdr: BfBufHeader {
        header: 0,
        cap: 0,
        len: 0,
    },
};

#[inline]
pub fn empty_buf_ptr() -> *mut BfBufHeader {
    (&EMPTY_BUF_SENTINEL.hdr as *const BfBufHeader) as *mut BfBufHeader
}

/// RC & heap instrumentation snapshot matching `RUNTIME.md §6.1 & §7.2`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RcStats {
    pub allocs: usize,
    pub frees: usize,
    pub live_bytes: usize,
    pub fbip_reuses: usize,
    pub sidecars_alloc: usize,
    pub sidecars_freed: usize,
}

static STAT_ALLOCS: AtomicUsize = AtomicUsize::new(0);
static STAT_FREES: AtomicUsize = AtomicUsize::new(0);
static STAT_ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static STAT_FREED_BYTES: AtomicUsize = AtomicUsize::new(0);
static STAT_FBIP_REUSES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static STAT_SIDECARS_ALLOC: AtomicUsize = AtomicUsize::new(0);
pub(crate) static STAT_SIDECARS_FREED: AtomicUsize = AtomicUsize::new(0);

/// Aligns `offset` up to `align` (must be a power of two).
#[inline]
pub const fn align_up(offset: usize, align: usize) -> usize {
    let mask = align.saturating_sub(1);
    (offset + mask) & !mask
}

/// Allocates `size` bytes with `align` alignment from `mimalloc` and records RC telemetry.
///
/// # Safety
/// Caller must eventually pair this with `bf_free(ptr, size)`.
pub unsafe fn bf_alloc(size: usize, align: usize) -> *mut u8 {
    unsafe { try_alloc(size, align) }
        .unwrap_or_else(|| crate::panic_str("out of memory in mimalloc allocation"))
}

// OS reads accept caller-provided sizes and report allocation failures as IO errors.
pub(crate) unsafe fn try_alloc(size: usize, align: usize) -> Option<*mut u8> {
    let eff_size = size.max(8);
    let eff_align = align.max(8);
    let ptr = unsafe { libmimalloc_sys::mi_malloc_aligned(eff_size, eff_align) as *mut u8 };
    if ptr.is_null() {
        return None;
    }
    STAT_ALLOCS.fetch_add(1, Ordering::Relaxed);
    STAT_ALLOC_BYTES.fetch_add(eff_size, Ordering::Relaxed);
    Some(ptr)
}

/// Frees a `mimalloc` allocation of `size` bytes and records RC telemetry.
///
/// # Safety
/// `ptr` must have been allocated by `bf_alloc(size, _)`.
pub unsafe fn bf_free(ptr: *mut u8, size: usize) {
    if ptr.is_null() {
        return;
    }
    let eff_size = size.max(8);
    unsafe { libmimalloc_sys::mi_free(ptr as *mut std::ffi::c_void) };
    STAT_FREES.fetch_add(1, Ordering::Relaxed);
    STAT_FREED_BYTES.fetch_add(eff_size, Ordering::Relaxed);
}

/// Records an FBIP in-place reuse event (non-null reuse token consumed by `alloc_reuse`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_record_fbip_reuse() {
    STAT_FBIP_REUSES.fetch_add(1, Ordering::Relaxed);
}

/// Internal monotonic counters snapshot used to compute exact deltas for `testing.rc_stats`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RcRawSnapshot {
    pub allocs: usize,
    pub frees: usize,
    pub alloc_bytes: usize,
    pub freed_bytes: usize,
    pub fbip_reuses: usize,
    pub sidecars_alloc: usize,
    pub sidecars_freed: usize,
}

pub fn take_raw_snapshot() -> RcRawSnapshot {
    RcRawSnapshot {
        allocs: STAT_ALLOCS.load(Ordering::Relaxed),
        frees: STAT_FREES.load(Ordering::Relaxed),
        alloc_bytes: STAT_ALLOC_BYTES.load(Ordering::Relaxed),
        freed_bytes: STAT_FREED_BYTES.load(Ordering::Relaxed),
        fbip_reuses: STAT_FBIP_REUSES.load(Ordering::Relaxed),
        sidecars_alloc: STAT_SIDECARS_ALLOC.load(Ordering::Relaxed),
        sidecars_freed: STAT_SIDECARS_FREED.load(Ordering::Relaxed),
    }
}

pub fn diff_snapshots(before: RcRawSnapshot, after: RcRawSnapshot) -> RcStats {
    let alloc_bytes_delta = after.alloc_bytes.saturating_sub(before.alloc_bytes);
    let freed_bytes_delta = after.freed_bytes.saturating_sub(before.freed_bytes);
    RcStats {
        allocs: after.allocs.saturating_sub(before.allocs),
        frees: after.frees.saturating_sub(before.frees),
        live_bytes: alloc_bytes_delta.saturating_sub(freed_bytes_delta),
        fbip_reuses: after.fbip_reuses.saturating_sub(before.fbip_reuses),
        sidecars_alloc: after.sidecars_alloc.saturating_sub(before.sidecars_alloc),
        sidecars_freed: after.sidecars_freed.saturating_sub(before.sidecars_freed),
    }
}

/// Public C-ABI RC stats hook (`RUNTIME.md §7.2`).
///
/// # Safety
/// `out` must be a valid writable pointer to `RcStats`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_stats_snapshot(out: *mut RcStats) {
    let raw = take_raw_snapshot();
    let stats = RcStats {
        allocs: raw.allocs,
        frees: raw.frees,
        live_bytes: raw.alloc_bytes.saturating_sub(raw.freed_bytes),
        fbip_reuses: raw.fbip_reuses,
        sidecars_alloc: raw.sidecars_alloc,
        sidecars_freed: raw.sidecars_freed,
    };
    if !out.is_null() {
        unsafe { *out = stats };
    }
}

/// Takes a raw snapshot for `testing.rc_stats` / `testing.assert_no_leaks` delta computation.
///
/// # Safety
/// `out` must be a valid writable pointer to `RcRawSnapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_raw_snapshot(out: *mut RcRawSnapshot) {
    if !out.is_null() {
        unsafe { *out = take_raw_snapshot() };
    }
}

/// Computes delta `RcStats` between two `RcRawSnapshot`s.
///
/// # Safety
/// `before`, `after`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_stats_diff(
    before: *const RcRawSnapshot,
    after: *const RcRawSnapshot,
    out: *mut RcStats,
) {
    let stats = diff_snapshots(unsafe { *before }, unsafe { *after });
    unsafe { *out = stats };
}

/// Generic biased Perceus `dup` on any heap object pointer (`header > 0` non-atomic `+1`,
/// `header == 0` immortal no-op, `null` no-op).
///
/// # Safety
/// `ptr` must be null or point to a live Blowfish heap/rodata object starting with `BfHeader`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_dup(ptr: *mut BfHeader) {
    if ptr.is_null() {
        return;
    }
    unsafe { crate::weak::retain(ptr) };
}

/// Checks thread-local inline uniqueness (`ptr != null && ptr->header == 1`).
///
/// # Safety
/// `ptr` must be null or point to a valid `BfHeader`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_is_unique(ptr: *const BfHeader) -> u8 {
    if ptr.is_null() {
        return 0;
    }
    let h = unsafe { crate::weak::header(ptr) };
    if h == 1 { 1 } else { 0 }
}

/// Low-level `mimalloc` allocation hook for `alloc_reuse` when token is null.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_alloc_box(size: usize, align: usize) -> *mut u8 {
    let ptr = unsafe { bf_alloc(size, align) };
    unsafe { *(ptr as *mut i64) = 1 };
    ptr
}

/// Low-level `mimalloc` free hook for boxed objects whose fields have already been dropped.
///
/// # Safety
/// `ptr` must have been allocated by `bf_rt_alloc_box(size, _)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_free_box(ptr: *mut u8, size: usize) {
    unsafe { bf_free(ptr, size) };
}
