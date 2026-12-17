//! A live object owns one implicit weak reference. A successful upgrade acquires
//! a strong count before reading the object pointer. The transition to zero
//! therefore excludes resurrection even while the payload destructor runs.
use crate::mem::*;
use std::ptr;
use std::sync::atomic::{AtomicI64, AtomicPtr, Ordering::*};

#[repr(C)]
pub struct SideTableEntry {
    pub(crate) obj_ptr: AtomicPtr<BfHeader>,
    pub(crate) strong_rc: AtomicI64,
    pub(crate) weak_rc: AtomicI64,
}

const _: () = assert!(size_of::<SideTableEntry>() == 24);
const TAG: i64 = i64::MIN | 1;

#[inline]
pub(crate) fn side(h: i64) -> *mut SideTableEntry {
    (h & !TAG) as *mut SideTableEntry
}

#[inline]
pub(crate) unsafe fn header(obj: *const BfHeader) -> i64 {
    // Shared inline counts can race with installation. An acquire load is
    // also a plain aligned load on x86-64, including on read-only literals.
    unsafe { (*obj.cast::<AtomicI64>()).load(Acquire) }
}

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

fn decrement(count: &AtomicI64) -> bool {
    let n = count.load(Relaxed);
    if n > 0 {
        unsafe { *count.as_ptr() = n - 1 };
        n == 1
    } else {
        count.fetch_add(1, AcqRel) == -1
    }
}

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

/// Consume one owner. Only the winning thread runs the type-specific
/// destructor, which also frees the allocation. Keep the implicit weak
/// through destruction in case the object contains its own weak handle.
#[inline]
pub(crate) unsafe fn release(obj: *mut BfHeader, destroy: impl FnOnce()) {
    let h = unsafe { header(obj) };
    if h > 0 {
        unsafe { (*obj).header = h - 1 };
        if h == 1 {
            destroy();
        }
    } else if h < 0 && unsafe { shared_change(obj, h, true) } {
        // If a concurrent installer won, the final header is tagged.
        // The last inline shared release instead wrote zero.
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

/// # Safety
/// Caller owns a strong reference to a sidecar-backed object.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_side_dup(obj: *mut BfHeader) {
    unsafe { retain(obj) }
}

/// # Safety
/// Consumes one strong owner. The callback drops the fields and returns
/// the original allocation size so the runtime can account for the free.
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

/// # Safety
/// Caller borrows a live strong reference for the entire call.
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

unsafe fn free_entry(entry: *mut SideTableEntry) {
    STAT_SIDECARS_FREED.fetch_add(1, Relaxed);
    unsafe { bf_free(entry.cast(), size_of::<SideTableEntry>()) };
}

/// # Safety
/// The handle is null, immortal or held by a live weak owner.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_dup(w: usize) {
    if w != 0 && w & 1 == 0 {
        increment(unsafe { &(*(w as *const SideTableEntry)).weak_rc }, false);
    }
}

/// # Safety
/// Consumes one weak owner or a null/immortal handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_drop(w: usize) {
    if w != 0 && w & 1 == 0 {
        let entry = w as *mut SideTableEntry;
        if decrement(unsafe { &(*entry).weak_rc }) {
            unsafe { free_entry(entry) };
        }
    }
}

/// # Safety
/// Borrows a valid weak handle. Non-null results transfer one strong owner.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_upgrade(w: usize) -> *mut BfHeader {
    if w & 1 != 0 {
        return (w & !1) as *mut BfHeader;
    }
    if w != 0 {
        let entry = unsafe { &*(w as *const SideTableEntry) };
        if increment(&entry.strong_rc, true) {
            return entry.obj_ptr.load(Acquire);
        }
    }
    ptr::null_mut()
}

/// # Safety
/// Borrows a valid weak handle. The answer is advisory only.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_weak_is_alive(w: usize) -> u8 {
    u8::from(
        w & 1 != 0
            || (w != 0 && unsafe { (*(w as *const SideTableEntry)).strong_rc.load(Acquire) != 0 }),
    )
}

pub(crate) unsafe fn observer_unique(obj: *mut BfHeader) -> bool {
    let h = unsafe { header(obj) };
    h == 1 || (h < 0 && h & 1 != 0 && unsafe { (*side(h)).strong_rc.load(Relaxed) == 1 })
}
