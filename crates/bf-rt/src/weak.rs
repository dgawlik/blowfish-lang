//! Weak-reference sidecar table and unified biased Perceus reference counting.
//!
//! This module implements weak handles (`Weak[T]`) and the shared strong-reference
//! operations ([`retain`], [`release`], [`bf_rt_side_dup`], [`bf_rt_side_drop`]) that
//! cooperate with the 8-byte [`BfHeader`] layout defined in [`crate::mem`]:
//! - `header > 0` (`1, 2, ...`): thread-local inline non-atomic strong RC.
//! - `header == 0`: immortal static `.rodata` sentinel (retain/release are no-ops;
//!   weak handles tag the object pointer directly with LSB `1`).
//! - `header < 0` and even (`-2, -4, ...`): shared-immutable inline atomic strong RC,
//!   stepped by `2` per retain/release (`strong = -h / 2`).
//! - `header < 0` and odd: tagged pointer to a heap-allocated [`SideTableEntry`]
//!   (`entry_ptr | TAG`).
//!
//! # Weak Handle Encoding
//! A C-ABI weak handle is a `usize` with three mutually exclusive representations:
//! - `0`: null weak handle.
//! - `w & 1 != 0`: immortal object pointer with its low bit set (`obj_ptr | 1`);
//!   always alive and upgrades return `w & !1` without touching any counter.
//! - non-zero even `w`: 8-byte-aligned pointer to a live [`SideTableEntry`].
//!
//! # Lifetime & Anti-Resurrection Invariant
//! A live object owns one implicit weak reference. A successful upgrade acquires a
//! strong count before reading `obj_ptr`, so the transition of `strong_rc` to zero
//! permanently excludes resurrection even while the payload destructor runs. The
//! object's implicit weak reference is held through destruction so the sidecar
//! stays valid if the object drops a weak handle pointing to itself.
//!
//! # Signed Counter Convention
//! Inside [`SideTableEntry`], both `strong_rc` and `weak_rc` mirror the inline header
//! sign convention: positive counts are thread-confined and updated non-atomically,
//! negative counts are shared across threads and updated atomically toward `0` (via
//! [`crate::transfer`] publication), and `0` denotes a dead/finalized count.
use crate::mem::*;
use std::ptr;
use std::sync::atomic::{AtomicI64, AtomicPtr, Ordering::*};

/// Heap-allocated control block tracking strong and weak owners for an observed object.
///
/// Installed lazily on the first call to [`bf_rt_weak_new`] for a non-immortal object,
/// and remains allocated until both all external weak handles and the live object's
/// implicit weak reference have been dropped.
///
/// # Layout
/// Fixed at 24 bytes with 8-byte alignment so the low bit of its address is always `0`
/// and free to carry the sidecar tag bit in [`BfHeader::header`].
#[repr(C)]
pub struct SideTableEntry {
    /// Pointer to the tracked object header, cleared to null with `Release` ordering
    /// right before destruction begins.
    pub(crate) obj_ptr: AtomicPtr<BfHeader>,
    /// Signed strong reference count (`> 0` thread-local, `< 0` shared atomic, `0` dead).
    pub(crate) strong_rc: AtomicI64,
    /// Signed weak reference count including the live object's implicit weak reference
    /// (`> 0` thread-local, `< 0` shared atomic, `0` ready to free this entry).
    pub(crate) weak_rc: AtomicI64,
}

const _: () = assert!(size_of::<SideTableEntry>() == 24);

/// Header tag applied to a [`SideTableEntry`] pointer inside [`BfHeader::header`].
///
/// Setting the sign bit marks the header as non-inline/shared (`h < 0`), while setting
/// bit `0` distinguishes the 8-byte-aligned sidecar pointer from even shared inline counts.
/// Assumes valid user-space heap pointers do not use the sign bit or bit `0`.
const TAG: i64 = i64::MIN | 1;

/// Extracts the raw [`SideTableEntry`] pointer from a tagged negative header value.
///
/// Callers must ensure `h` is a tagged sidecar header (`h < 0 && h & 1 != 0`).
#[inline]
pub(crate) fn side(h: i64) -> *mut SideTableEntry {
    (h & !TAG) as *mut SideTableEntry
}

/// Loads an object's 8-byte biased RC header with `Acquire` ordering.
///
/// # Safety
/// `obj` must point to a readable, 8-byte-aligned [`BfHeader`] (including immortal
/// `.rodata` sentinels).
#[inline]
pub(crate) unsafe fn header(obj: *const BfHeader) -> i64 {
    // Shared inline counts can race with installation. An acquire load is
    // also a plain aligned load on x86-64, including on read-only literals.
    unsafe { (*obj.cast::<AtomicI64>()).load(Acquire) }
}

/// Increments a signed sidecar counter (`strong_rc` or `weak_rc`) away from zero.
///
/// Returns `false` if the counter has already reached `0` (preventing resurrection).
/// When `upgrade` is `true`, the atomic CAS uses `Acquire` ordering on success so the
/// caller synchronizes with prior publication and object state before reading `obj_ptr`.
///
/// # Panics
/// Panics with `"RC overflow"` if incrementing would overflow `i64` (or underflow
/// `i64::MIN` in the negative domain), preventing wrap-around from corrupting tag semantics.
// Positive counts are thread-confined. Negative counts only move toward
// zero on release. Never let overflow change the meaning of a tag.
fn increment(count: &AtomicI64, upgrade: bool) -> bool {
    let mut n = count.load(Relaxed);
    loop {
        if n == 0 {
            return false;
        }
        if n > 0 {
            unsafe {
                *count.as_ptr() = n
                    .checked_add(1)
                    .unwrap_or_else(|| crate::panic_str("RC overflow"))
            };
            return true;
        }
        let next = n
            .checked_sub(1)
            .unwrap_or_else(|| crate::panic_str("RC overflow"));
        match count.compare_exchange_weak(n, next, if upgrade { Acquire } else { Relaxed }, Relaxed)
        {
            Ok(_) => return true,
            Err(actual) => n = actual,
        }
    }
}

/// Decrements a signed sidecar counter (`strong_rc` or `weak_rc`) toward zero.
///
/// Returns `true` if and only if this call performed the transition to `0`
/// (`1 -> 0` locally or `-1 -> 0` atomically). Atomic decrements use `AcqRel`
/// so all prior accesses on other threads happen-before the winning thread
/// destroys the object or frees the [`SideTableEntry`].
fn decrement(count: &AtomicI64) -> bool {
    let n = count.load(Relaxed);
    if n > 0 {
        unsafe { *count.as_ptr() = n - 1 };
        n == 1
    } else {
        count.fetch_add(1, AcqRel) == -1
    }
}

/// Acquires one strong reference to `obj`, supporting inline, immortal, and sidecar headers.
///
/// # Panics
/// Panics with `"RC overflow"` if incrementing the strong count would overflow.
///
/// # Safety
/// Caller must hold a live strong reference to `obj` (or pass an immortal sentinel).
#[inline]
pub(crate) unsafe fn retain(obj: *mut BfHeader) {
    let h = unsafe { header(obj) };
    if h > 0 {
        unsafe {
            (*obj).header = h
                .checked_add(1)
                .unwrap_or_else(|| crate::panic_str("RC overflow"))
        };
    } else if h < 0 {
        unsafe { shared_change(obj, h, false) };
    }
}

/// Cold path for retaining or releasing an object whose header is negative.
///
/// Handles both tagged sidecar pointers (delegating to `SideTableEntry::strong_rc`)
/// and even shared inline atomic counts (stepping by `+2` on release or `-2` on retain).
/// Returns `true` if `releasing` is `true` and this call dropped the final strong reference.
///
/// # Panics
/// Panics with `"RC overflow"` if stepping an even shared count would overflow `i64`.
///
/// # Safety
/// `obj` must point to a live object whose header was observed as negative value `h`,
/// and the caller must own a strong reference when `releasing` is `true`.
// A plain fetch_add here could corrupt a pointer installed between the
// load and the increment. Retry against the new representation instead.
#[cold]
unsafe fn shared_change(obj: *mut BfHeader, mut h: i64, releasing: bool) -> bool {
    loop {
        if h & 1 != 0 {
            let count = unsafe { &(*side(h)).strong_rc };
            if releasing {
                return decrement(count);
            }
            increment(count, false);
            return false;
        }
        let next = h
            .checked_add(if releasing { 2 } else { -2 })
            .unwrap_or_else(|| crate::panic_str("RC overflow"));
        // Use `AcqRel` on release so the last owner observes prior writes before destruction;
        // use `Acquire` on failure to observe a concurrently installed sidecar's initialization.
        match unsafe { &*obj.cast::<AtomicI64>() }.compare_exchange_weak(
            h,
            next,
            if releasing { AcqRel } else { Relaxed },
            Acquire,
        ) {
            Ok(_) => return next == 0,
            Err(actual) => h = actual,
        }
    }
}

/// Consumes one strong owner and invokes `destroy` exactly once on the winning thread.
///
/// Only the thread that drops the strong count to zero runs `destroy`, which is expected
/// to drop payload fields and free `obj`'s allocation. When a sidecar is present,
/// `obj_ptr` is cleared before `destroy` runs, and the object's implicit weak reference
/// is released afterward so the sidecar outlives self-referential weak handles inside `obj`.
///
/// # Safety
/// Caller must surrender one valid strong reference to `obj` (or pass an immortal sentinel).
/// When `destroy` runs, no other strong owner exists and no weak upgrade can succeed.
#[inline]
pub(crate) unsafe fn release(obj: *mut BfHeader, destroy: impl FnOnce()) {
    let h = unsafe { header(obj) };
    if h > 0 {
        unsafe { (*obj).header = h - 1 };
        if h == 1 {
            destroy();
        }
    } else if h < 0 && unsafe { shared_change(obj, h, true) } {
        // Re-read the header because a concurrent `bf_rt_weak_new` may have installed a
        // sidecar between the initial load and this final release.
        let final_h = unsafe { header(obj) };
        if final_h == 0 {
            destroy();
            return;
        }
        let entry = side(final_h);
        unsafe { (*entry).obj_ptr.store(ptr::null_mut(), Release) };
        destroy();
        unsafe { bf_rt_weak_drop(entry as usize) };
    }
}

/// C-ABI entrypoint that retains one strong reference on a sidecar-capable object.
///
/// # Safety
/// Caller must own a valid strong reference to `obj` (or pass an immortal sentinel).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_side_dup(obj: *mut BfHeader) {
    unsafe { retain(obj) }
}

/// C-ABI entrypoint that releases one strong reference on a sidecar-capable object.
///
/// When this consumes the final strong owner, `drop_fields(obj)` is invoked to drop
/// the object's fields and must return the original allocation size in bytes so the
/// runtime can free `obj` via [`bf_free`].
///
/// # Safety
/// Caller must surrender one valid strong reference to `obj` (or pass an immortal
/// sentinel). `drop_fields` must be safe to call once on the exclusive dead object and
/// return the exact byte size originally allocated with [`bf_alloc`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_side_drop(
    obj: *mut BfHeader,
    drop_fields: unsafe extern "C" fn(*mut BfHeader) -> usize,
) {
    unsafe {
        release(obj, || {
            let size = drop_fields(obj);
            bf_free(obj.cast(), size);
        })
    }
}

/// Creates or clones a weak handle referencing `obj`.
///
/// - Null `obj` returns `0`.
/// - Immortal `obj` (`header == 0`) returns the tagged pointer `obj as usize | 1`.
/// - If a [`SideTableEntry`] is already installed, increments its `weak_rc` and returns it.
/// - Otherwise lazily allocates a [`SideTableEntry`] initialized with the object's current
///   strong count and `weak_rc = 2` (or `-2` if already shared): one implicit weak owned by
///   the live object plus one weak handle returned to the caller. Shared objects install the
///   entry via CAS and free the losing candidate on contention.
///
/// # Arguments
/// * `obj` - Borrowed pointer to a live object header, or null.
///
/// # Returns
/// An owned weak handle (`0` for null, odd for immortal, non-zero even for sidecar-backed).
///
/// # Safety
/// If non-null, the caller must borrow a live strong reference to `obj` for the entire call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_new(obj: *mut BfHeader) -> usize {
    if obj.is_null() {
        return 0;
    }
    let mut h = unsafe { header(obj) };
    loop {
        if h == 0 {
            return obj as usize | 1;
        }
        if h < 0 && h & 1 != 0 {
            let handle = side(h) as usize;
            unsafe { bf_rt_weak_dup(handle) };
            return handle;
        }
        let entry = unsafe { bf_alloc(size_of::<SideTableEntry>(), 8).cast::<SideTableEntry>() };
        STAT_SIDECARS_ALLOC.fetch_add(1, Relaxed);
        unsafe {
            // Even negative inline headers store `strong_rc` scaled by `-2`; positive headers
            // are stored verbatim and remain thread-local until published by `crate::transfer`.
            entry.write(SideTableEntry {
                obj_ptr: AtomicPtr::new(obj),
                strong_rc: AtomicI64::new(if h > 0 { h } else { h / 2 }),
                weak_rc: AtomicI64::new(if h > 0 { 2 } else { -2 }),
            })
        };
        let tagged = entry as i64 | TAG;
        if h > 0 {
            unsafe { (*obj).header = tagged };
            return entry as usize;
        }
        match unsafe { &*obj.cast::<AtomicI64>() }.compare_exchange(h, tagged, AcqRel, Acquire) {
            Ok(_) => return entry as usize,
            Err(actual) => {
                unsafe { free_entry(entry) };
                h = actual;
            }
        }
    }
}

/// Frees a [`SideTableEntry`] allocation and updates `STAT_SIDECARS_FREED` telemetry.
///
/// # Safety
/// `entry` must be an exclusively owned pointer previously allocated by [`bf_alloc`]
/// with `size_of::<SideTableEntry>()`.
unsafe fn free_entry(entry: *mut SideTableEntry) {
    STAT_SIDECARS_FREED.fetch_add(1, Relaxed);
    unsafe { bf_free(entry.cast(), size_of::<SideTableEntry>()) };
}

/// Increments the weak reference count of a sidecar-backed weak handle.
///
/// Null (`0`) and immortal (`w & 1 != 0`) handles are no-ops.
///
/// # Safety
/// `w` must be null, a tagged immortal pointer, or a handle held by a live weak owner.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_dup(w: usize) {
    if w != 0 && w & 1 == 0 {
        increment(unsafe { &(*(w as *const SideTableEntry)).weak_rc }, false);
    }
}

/// Releases one weak reference, freeing the [`SideTableEntry`] when the last weak drops.
///
/// Null (`0`) and immortal (`w & 1 != 0`) handles are no-ops.
///
/// # Safety
/// Caller must surrender one valid weak owner for `w` (or pass a null/immortal handle).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_drop(w: usize) {
    if w != 0 && w & 1 == 0 {
        let entry = w as *mut SideTableEntry;
        if decrement(unsafe { &(*entry).weak_rc }) {
            unsafe { free_entry(entry) };
        }
    }
}

/// Attempts to upgrade a weak handle into an owned strong reference.
///
/// - Immortal handles (`w & 1 != 0`) always succeed and return `w & !1`.
/// - Null handles (`0`) return null.
/// - Sidecar handles increment `strong_rc` with `Acquire` ordering before loading
///   `obj_ptr`, guaranteeing the object cannot have begun destruction if the upgrade succeeds.
///
/// # Returns
/// A non-null object pointer carrying one newly acquired strong reference, or null if
/// `w` is null or its target object has already started destruction.
///
/// # Safety
/// `w` must be null, a tagged immortal pointer, or a borrowed live weak handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_upgrade(w: usize) -> *mut BfHeader {
    if w & 1 != 0 {
        return (w & !1) as *mut BfHeader;
    }
    if w != 0 {
        let entry = unsafe { &*(w as *const SideTableEntry) };
        // Acquiring `strong_rc` before reading `obj_ptr` prevents racing with destruction:
        // once `strong_rc` reaches 0, `increment` fails permanently and `obj_ptr` is never read.
        if increment(&entry.strong_rc, true) {
            return entry.obj_ptr.load(Acquire);
        }
    }
    ptr::null_mut()
}

/// Returns `1` if the weak handle appears to reference a live object, or `0` otherwise.
///
/// The result is advisory only for non-immortal handles: the target may die immediately
/// after this check returns. Callers that need a live object must use [`bf_rt_weak_upgrade`].
///
/// # Safety
/// `w` must be null, a tagged immortal pointer, or a borrowed live weak handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_is_alive(w: usize) -> u8 {
    u8::from(
        w & 1 != 0
            || (w != 0 && unsafe { (*(w as *const SideTableEntry)).strong_rc.load(Acquire) != 0 }),
    )
}

/// Returns `true` if `obj` has exactly one thread-local strong owner, even if weakly observed.
///
/// Unlike strict uniqueness (`header == 1`), this also accepts a thread-confined sidecar
/// whose `strong_rc == 1` (positive, not yet published across threads). Used by explicit
/// `RawVal[T]` writes (`bf_rt_rawval_write_prepare`) to update a cell in place while
/// keeping local weak observers attached.
///
/// # Safety
/// Caller must own or borrow a live strong reference to `obj`.
pub(crate) unsafe fn observer_unique(obj: *mut BfHeader) -> bool {
    let h = unsafe { header(obj) };
    h == 1 || (h < 0 && h & 1 != 0 && unsafe { (*side(h)).strong_rc.load(Relaxed) == 1 })
}
