//! `mimalloc`-backed allocator, 8-byte signed biased Perceus RC headers, and RC/leak statistics.
//!
//! This module forms the low-level memory foundation shared by the Blowfish runtime and
//! generated code (`crates/bf-codegen`). Every heap-allocated object begins with an 8-byte
//! [`BfHeader`] whose signed value encodes its ownership and lifetime state
//! (`LANGUAGE.md §4 & §8.2`):
//! - `header > 0` (`1, 2, ...`): thread-local inline non-atomic RC (`header == 1` is uniquely owned).
//! - `header == 0`: immortal static `.rodata` sentinel (no-op on `dup`/`drop`; never unique).
//! - `header < 0`: shared-immutable atomic RC (even values, stepped by `2` per retain/release) or
//!   tagged sidecar pointer to a [`crate::weak::SideTableEntry`] (odd values).
//!
//! It also exposes:
//! - [`BfBufHeader`] and the immortal [`EMPTY_BUF_SENTINEL`] shared by `Str`, `Bytes`, and `Vec[T]`.
//! - Allocation primitives ([`bf_alloc`], [`try_alloc`], [`bf_free`]) backed by `mimalloc`.
//! - Process-wide monotonic telemetry counters (`STAT_*`) and snapshot/diff helpers
//!   ([`RcRawSnapshot`], [`RcStats`]) for `testing.rc_stats` and `testing.assert_no_leaks`.
//! - C-ABI entrypoints for generic biased RC operations (`bf_rt_rc_dup`, `bf_rt_rc_is_unique`) and
//!   boxed allocations (`bf_rt_alloc_box`, `bf_rt_free_box`).

use std::sync::atomic::{AtomicUsize, Ordering};

/// Common 8-byte biased Perceus RC header at offset 0 of every heap-allocated object.
///
/// Placing this header uniformly at the start of every object lets generic RC and weak-reference
/// helpers inspect or mutate ownership state without knowing the object's payload layout.
#[repr(C)]
pub struct BfHeader {
    /// Signed biased reference count or tagged sidecar pointer; see the module-level layout docs.
    pub header: i64,
}

/// Flexible buffer header shared by `Str`, `Bytes` backing buffers, and `Vec[T]`
/// (`LANGUAGE.md §8.2`).
///
/// Occupies exactly 24 bytes immediately preceding the inline element data:
/// `[ header: i64 | cap: usize | init_len: usize | data... ]`.
///
/// # Invariants
/// - `header` obeys the same biased RC encoding as [`BfHeader`].
/// - `len <= cap`, where both fields are measured in bytes (`Str`/`Bytes`) or elements (`Vec[T]`).
#[repr(C)]
pub struct BfBufHeader {
    /// Signed biased reference count or tagged sidecar pointer (`0` for [`EMPTY_BUF_SENTINEL`]).
    pub header: i64,
    /// Allocated backing capacity following this header.
    pub cap: usize,
    /// Number of initialized elements/bytes currently stored in the buffer (`len <= cap`).
    pub len: usize,
}

/// 16-byte-aligned wrapper for the static immortal empty buffer sentinel.
///
/// Alignment to 16 bytes guarantees a predictable, non-null address suitable for shared
/// read-only buffer references across `Str`, `Bytes`, and `Vec[T]`.
#[repr(C, align(16))]
pub struct ImmortalEmptyBuf {
    /// Zero-initialized header marking the buffer as immortal (`header = 0`) and empty.
    pub hdr: BfBufHeader,
}

/// Static immortal empty buffer sentinel (`header = 0`, `cap = 0`, `len = 0`).
///
/// Using a valid non-null address keeps the nullable `T?` `0x0` niche distinct from empty
/// `Str`, `Bytes`, and `Vec` values while avoiding heap allocations for empty buffers.
pub static EMPTY_BUF_SENTINEL: ImmortalEmptyBuf = ImmortalEmptyBuf {
    hdr: BfBufHeader {
        header: 0,
        cap: 0,
        len: 0,
    },
};

/// Returns a pointer to [`EMPTY_BUF_SENTINEL`]'s header for empty `Str`, `Bytes`, and `Vec` values.
///
/// The returned pointer is typed as `*mut BfBufHeader` to match the uniform buffer ABI, but it
/// points to immutable static memory (`header == 0`); callers must never write through it or free it.
#[inline]
pub fn empty_buf_ptr() -> *mut BfBufHeader {
    (&EMPTY_BUF_SENTINEL.hdr as *const BfBufHeader) as *mut BfBufHeader
}

/// RC and heap instrumentation snapshot matching `RUNTIME.md §6.1 & §7.2`.
///
/// Depending on how it is obtained, fields represent either cumulative process-wide counts
/// ([`bf_rt_rc_stats_snapshot`]) or a delta between two raw snapshots ([`diff_snapshots`]).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RcStats {
    /// Number of successful `mimalloc` allocations performed via [`try_alloc`]/[`bf_alloc`].
    pub allocs: usize,
    /// Number of non-null `mimalloc` frees performed via [`bf_free`].
    pub frees: usize,
    /// Net allocated bytes not yet freed (clamped to `0` on saturating subtraction).
    pub live_bytes: usize,
    /// Number of FBIP in-place reuse events recorded via [`bf_rt_record_fbip_reuse`].
    pub fbip_reuses: usize,
    /// Number of weak-reference sidecar entries allocated (`crate::weak`).
    pub sidecars_alloc: usize,
    /// Number of weak-reference sidecar entries freed (`crate::weak`).
    pub sidecars_freed: usize,
}

// All telemetry counters are updated with Relaxed ordering: they track approximate/quiescent
// instrumentation totals rather than synchronizing object lifetimes or memory reclamation.
static STAT_ALLOCS: AtomicUsize = AtomicUsize::new(0);
static STAT_FREES: AtomicUsize = AtomicUsize::new(0);
static STAT_ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static STAT_FREED_BYTES: AtomicUsize = AtomicUsize::new(0);
static STAT_FBIP_REUSES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static STAT_SIDECARS_ALLOC: AtomicUsize = AtomicUsize::new(0);
pub(crate) static STAT_SIDECARS_FREED: AtomicUsize = AtomicUsize::new(0);

/// Aligns `offset` up to the next multiple of `align`.
///
/// # Arguments
/// - `offset`: byte offset to round up.
/// - `align`: desired alignment; must be a power of two (if `0`, returns `offset` unchanged).
///
/// # Returns
/// The smallest multiple of `align` that is greater than or equal to `offset`.
#[inline]
pub const fn align_up(offset: usize, align: usize) -> usize {
    let mask = align.saturating_sub(1);
    (offset + mask) & !mask
}

/// Allocates `size` bytes with `align` alignment from `mimalloc` and records RC telemetry.
///
/// Wraps [`try_alloc`] and aborts the current Blowfish execution via [`crate::panic_str`] on
/// out-of-memory. Both `size` and `align` are clamped to at least `8` bytes inside [`try_alloc`].
///
/// # Safety
/// Caller must eventually pair the returned pointer with `bf_free(ptr, size)` using the same
/// requested `size` so byte telemetry stays balanced.
pub unsafe fn bf_alloc(size: usize, align: usize) -> *mut u8 {
    unsafe { try_alloc(size, align) }
        .unwrap_or_else(|| crate::panic_str("out of memory in mimalloc allocation"))
}

/// Fallible `mimalloc` allocation helper used by [`bf_alloc`] and OS I/O paths.
///
/// OS reads accept caller-provided sizes and report allocation failures as IO errors rather than
/// panicking. Both effective size and alignment are clamped to at least `8` bytes so every heap
/// object can hold an aligned [`BfHeader`] and byte telemetry matches [`bf_free`].
///
/// # Returns
/// `Some(ptr)` on success (after updating `STAT_ALLOCS` and `STAT_ALLOC_BYTES`), or `None` if
/// `mimalloc` returns null.
///
/// # Safety
/// Any non-null pointer returned must eventually be released with `bf_free(ptr, size)` using the
/// same requested `size`.
pub(crate) unsafe fn try_alloc(size: usize, align: usize) -> Option<*mut u8> {
    // Clamp to at least 8 bytes so even minimal boxes can store an aligned i64 RC header.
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
/// Passing a null `ptr` is a safe no-op and does not increment free counters.
///
/// # Safety
/// If non-null, `ptr` must have been allocated by [`bf_alloc`] or [`try_alloc`] with the same
/// requested `size` (clamped identically via `.max(8)` to keep `STAT_FREED_BYTES` exact) and must
/// not be freed more than once.
pub unsafe fn bf_free(ptr: *mut u8, size: usize) {
    if ptr.is_null() {
        return;
    }
    // Mirror try_alloc's minimum size clamp so freed_bytes cancels alloc_bytes exactly.
    let eff_size = size.max(8);
    unsafe { libmimalloc_sys::mi_free(ptr as *mut std::ffi::c_void) };
    STAT_FREES.fetch_add(1, Ordering::Relaxed);
    STAT_FREED_BYTES.fetch_add(eff_size, Ordering::Relaxed);
}

/// Records an FBIP (functional-but-in-place) reuse event.
///
/// Generated code calls this when `alloc_reuse` consumes a non-null reuse token instead of
/// allocating a fresh box.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_record_fbip_reuse() {
    STAT_FBIP_REUSES.fetch_add(1, Ordering::Relaxed);
}

/// Internal monotonic counters snapshot used to compute exact deltas for `testing.rc_stats`.
///
/// Unlike [`RcStats`], this stores cumulative `alloc_bytes` and `freed_bytes` separately so
/// [`diff_snapshots`] can subtract per-counter deltas without being skewed by allocations that
/// were already live before `before` was taken.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RcRawSnapshot {
    /// Cumulative number of allocations.
    pub allocs: usize,
    /// Cumulative number of frees.
    pub frees: usize,
    /// Cumulative effective bytes allocated (post `.max(8)` clamping).
    pub alloc_bytes: usize,
    /// Cumulative effective bytes freed (post `.max(8)` clamping).
    pub freed_bytes: usize,
    /// Cumulative FBIP in-place reuse events.
    pub fbip_reuses: usize,
    /// Cumulative weak-reference sidecar allocations.
    pub sidecars_alloc: usize,
    /// Cumulative weak-reference sidecar frees.
    pub sidecars_freed: usize,
}

/// Captures the current values of all process-wide monotonic RC telemetry counters.
///
/// Counters are loaded independently with `Ordering::Relaxed`, so this snapshot is intended for
/// quiescent test/diagnostic boundaries (such as before and after a test body) rather than
/// atomic cross-thread accounting under heavy concurrent allocation.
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

/// Computes the saturating [`RcStats`] delta between two [`RcRawSnapshot`] readings.
///
/// Computes `live_bytes` from the delta of allocated and freed bytes within the interval
/// `[before, after]` so pre-existing allocations and saturating arithmetic cannot mask leaks
/// introduced during the measured scope.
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

/// Public C-ABI RC stats hook returning cumulative process-wide stats (`RUNTIME.md §7.2`).
///
/// If `out` is null, the snapshot is still taken and discarded without dereferencing.
///
/// # Safety
/// `out` must be null or a valid writable pointer to [`RcStats`].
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

/// Takes a raw monotonic counter snapshot for `testing.rc_stats` / `testing.assert_no_leaks`
/// delta computation.
///
/// Safely does nothing if `out` is null.
///
/// # Safety
/// `out` must be null or a valid writable pointer to [`RcRawSnapshot`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_raw_snapshot(out: *mut RcRawSnapshot) {
    if !out.is_null() {
        unsafe { *out = take_raw_snapshot() };
    }
}

/// Computes delta [`RcStats`] between two [`RcRawSnapshot`] values over the C ABI.
///
/// # Safety
/// `before`, `after`, and `out` must all be non-null, properly aligned, valid pointers; unlike
/// the snapshot hooks, this function does not perform null checks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_stats_diff(
    before: *const RcRawSnapshot,
    after: *const RcRawSnapshot,
    out: *mut RcStats,
) {
    let stats = diff_snapshots(unsafe { *before }, unsafe { *after });
    unsafe { *out = stats };
}

/// Generic biased Perceus `dup` (retain) on any Blowfish heap or `.rodata` object pointer.
///
/// Delegates to [`crate::weak::retain`], handling all header representations:
/// - `ptr.is_null()` or `header == 0`: no-op (null niche or immortal sentinel).
/// - `header > 0`: thread-local inline non-atomic `+1` (panics on `i64` overflow).
/// - `header < 0`: shared-immutable atomic retain (even inline count decremented by `2` via CAS)
///   or odd tagged sidecar `strong_rc` increment.
///
/// # Safety
/// `ptr` must be null or point to a live Blowfish heap/rodata object starting with [`BfHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_dup(ptr: *mut BfHeader) {
    if ptr.is_null() {
        return;
    }
    unsafe { crate::weak::retain(ptr) };
}

/// Checks whether a heap object is uniquely owned on the current thread (`ptr != null && header == 1`).
///
/// Reads the header via [`crate::weak::header`] (an `Acquire` atomic load) so the check remains
/// well-defined if a shared inline count or weak-reference sidecar is installed concurrently.
/// Immortal (`0`), shared atomic (`< 0` even), and sidecar-backed (`< 0` odd) objects always
/// report non-unique (`0`).
///
/// # Returns
/// `1` if `ptr` is non-null and its header equals `1`; otherwise `0`.
///
/// # Safety
/// `ptr` must be null or point to a valid [`BfHeader`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_rc_is_unique(ptr: *const BfHeader) -> u8 {
    if ptr.is_null() {
        return 0;
    }
    let h = unsafe { crate::weak::header(ptr) };
    if h == 1 { 1 } else { 0 }
}

/// Low-level `mimalloc` allocation hook for `alloc_reuse` when the reuse token is null.
///
/// Allocates `(size, align)` via [`bf_alloc`] (clamped to at least 8 bytes and 8-byte alignment)
/// and initializes the leading [`BfHeader`] to `1` (thread-local uniquely owned).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_alloc_box(size: usize, align: usize) -> *mut u8 {
    let ptr = unsafe { bf_alloc(size, align) };
    // New boxes start uniquely owned on the allocating thread (header == 1).
    unsafe { *(ptr as *mut i64) = 1 };
    ptr
}

/// Low-level `mimalloc` free hook for boxed objects whose fields have already been dropped.
///
/// # Safety
/// `ptr` must be null or have been allocated by `bf_rt_alloc_box(size, _)` with the same
/// requested `size`, and any owned payload fields inside the box must already have been released.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_free_box(ptr: *mut u8, size: usize) {
    unsafe { bf_free(ptr, size) };
}
