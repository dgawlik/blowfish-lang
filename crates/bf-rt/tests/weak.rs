//! Integration tests for weak-reference sidecar lifetimes and concurrent contention.
//!
//! Kept in its own test binary so exact deltas of the process-wide RC and sidecar
//! counters (`allocs`, `frees`, `live_bytes`, `sidecars_alloc`, `sidecars_freed`) are
//! isolated from unrelated tests executing in parallel.
//!
//! Coverage includes:
//! - Null (`0`) and immortal (`obj_ptr | 1`) weak-handle fast paths.
//! - Immediate payload/box destruction while a live external weak keeps only the
//!   24-byte [`SideTableEntry`] allocated, plus anti-resurrection under heap reuse.
//! - Detachment of shared, weakly observed `RawVal[T]` cells on explicit writes.
//! - Concurrent lazy sidecar installation, upgrades, retains, and final-owner races.
use bf_rt::*;
use std::sync::Barrier;
use std::thread;

/// Asserts that allocations, bytes, and sidecar entries are balanced relative to `before`.
///
/// # Panics
/// Panics if any allocation remains live, if `allocs != frees`, or if any
/// [`SideTableEntry`] allocated since `before` was not freed.
fn assert_balanced(before: RcRawSnapshot) {
    let stats = diff_snapshots(before, take_raw_snapshot());
    assert_eq!(stats.allocs, stats.frees, "{stats:?}");
    assert_eq!(stats.live_bytes, 0);
    assert_eq!(stats.sidecars_alloc, stats.sidecars_freed);
}

/// Verifies immediate object destruction, sidecar retention, and anti-resurrection.
///
/// Allocates a 1 MiB string inside a `RawVal[Str]` box, installs a sidecar via two
/// calls to [`bf_rt_weak_new`], upgrades it once, and drops both strong references.
/// Confirms that:
/// - Both weak creations return the same [`SideTableEntry`] handle and mark the cell
///   non-unique (`bf_rt_rc_is_unique == 0`).
/// - Dropping the last strong owner frees both the string buffer and the `RawVal` cell
///   immediately while retaining only the 24-byte sidecar until external weak handles drop.
/// - Repeatedly allocating and freeing unrelated boxes cannot resurrect the dead handle.
fn immediate_destruction() {
    let before = take_raw_snapshot();
    unsafe {
        let payload = alloc_str_from_rust(&"x".repeat(1024 * 1024));
        let cell = bf_rt_rawval_alloc((&payload as *const *mut BfBufHeader).cast(), &OPS_STR);
        // Install the sidecar once, then call `bf_rt_weak_new` again to confirm handle
        // reuse and to acquire a second external weak count for the post-drop loop below.
        let w = bf_rt_weak_new(cell.cast());
        assert_eq!(w, bf_rt_weak_new(cell.cast()));
        assert_eq!(bf_rt_rc_is_unique(cell.cast()), 0);
        let live = bf_rt_weak_upgrade(w);
        assert_eq!(live.cast::<u8>(), cell);
        bf_rt_rawval_drop(cell, &OPS_STR);
        assert_eq!(bf_rt_weak_is_alive(w), 1);
        bf_rt_rawval_drop(live.cast(), &OPS_STR);
        // Both strong allocations (1 MiB buffer + RawVal box) must be freed right away;
        // only the 24-byte SideTableEntry remains alive for the two external weak handles.
        let dead = diff_snapshots(before, take_raw_snapshot());
        assert_eq!(dead.frees, 2);
        assert_eq!(dead.live_bytes, 24);
        assert_eq!(dead.sidecars_alloc, 1);
        assert_eq!(dead.sidecars_freed, 0);
        bf_rt_weak_drop(w);
        // Churn the allocator after destruction to catch any dangling `obj_ptr` reuse.
        for _ in 0..10000 {
            let other = bf_rt_alloc_box(16, 8);
            assert!(bf_rt_weak_upgrade(w).is_null());
            bf_rt_free_box(other, 16);
        }
        bf_rt_weak_drop(w);
    }
    assert_balanced(before);
}

/// Verifies that an explicit write to a shared, weakly observed `RawVal[i64]` detaches.
///
/// Simulates cross-thread publication using an even negative inline RC header (`-2`),
/// checks atomic shared retain/release stepping (`-2 -> -4 -> -2`), attaches a weak
/// handle, and calls [`bf_rt_rawval_write_prepare`]. Because the cell is shared rather
/// than thread-local strong-unique, write preparation must return null (forcing the
/// caller to allocate a fresh box) and release the last strong reference, killing `w`.
fn shared_write_detaches() {
    let before = take_raw_snapshot();
    unsafe {
        let value = 5i64;
        let cell = bf_rt_rawval_alloc((&value as *const i64).cast(), OPS_I64);
        // Manually enter the shared inline RC state (`strong_rc = 1` encoded as `-2`)
        // to exercise shared retain/release and write detachment without a transfer call.
        *cell.cast::<i64>() = -2;
        bf_rt_rc_dup(cell.cast());
        assert_eq!(*cell.cast::<i64>(), -4);
        bf_rt_rawval_drop(cell, OPS_I64);
        assert_eq!(*cell.cast::<i64>(), -2);
        let w = bf_rt_weak_new(cell.cast());
        assert!(bf_rt_rawval_write_prepare(cell, OPS_I64).is_null());
        assert!(bf_rt_weak_upgrade(w).is_null());
        bf_rt_weak_drop(w);
    }
    assert_balanced(before);
}

/// Stress-tests concurrent release of the final external weak and implicit weak counts.
///
/// Creates 10,000 shared 8-byte header objects, attaches one weak handle to each, and
/// releases them from two synchronized threads: one thread invokes [`bf_rt_side_drop`]
/// (destroying the object and dropping its implicit weak reference) while the main thread
/// calls [`bf_rt_weak_drop`] on the external weak handle. Neither thread may touch the
/// sidecar after surrendering its own count, and all allocations/sidecars must balance.
// Exercise both orders of the last external weak and implicit weak releases.
// Neither thread may touch the sidecar after surrendering its own count.
fn race_last_owners() {
    /// Destructor callback for header-only test boxes whose total allocation size is 8 bytes.
    unsafe extern "C" fn drop_empty_fields(_: *mut BfHeader) -> usize {
        8
    }
    let before = take_raw_snapshot();
    let mut objects = Vec::new();
    for _ in 0..10000 {
        unsafe {
            let obj = bf_rt_alloc_box(8, 8).cast::<BfHeader>();
            (*obj).header = -2;
            let w = bf_rt_weak_new(obj);
            objects.push((obj as usize, w));
        }
    }
    // Synchronize both threads at a barrier so the two final decrements overlap tightly.
    let start = Barrier::new(2);
    thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            for &(obj, _) in &objects {
                unsafe { bf_rt_side_drop(obj as *mut BfHeader, drop_empty_fields) };
            }
        });
        start.wait();
        for &(_, w) in &objects {
            unsafe { bf_rt_weak_drop(w) };
        }
    });
    assert_balanced(before);
}

/// Stress-tests concurrent sidecar installation, weak upgrades, retains, and teardown.
///
/// Runs 32 rounds with `WORKERS` threads sharing a single string allocation:
/// 1. All workers synchronize and race to call [`bf_rt_weak_new`], asserting every
///    thread receives the single winning [`SideTableEntry`] handle while losing
///    candidates are freed cleanly.
/// 2. Each worker upgrades its handle while the object is still alive, then races
///    against the main thread dropping the last original strong reference by repeatedly
///    duplicating the weak handle, attempting upgrades, cloning successful hits via
///    [`bf_rt_side_dup`], and releasing both strong and weak owners.
/// 3. Confirms the handle is permanently dead afterward and all RC/sidecar counters balance.
fn concurrent_install_and_upgrade() {
    /// Number of worker threads contending on sidecar installation and weak upgrades.
    const WORKERS: usize = 6;
    let before = take_raw_snapshot();
    for _ in 0..32 {
        let obj = alloc_str_from_rust("shared");
        // Pre-publish one shared owner per worker, plus the test's owner.
        unsafe { (*obj).header = -2 * (WORKERS as i64 + 1) };
        let address = obj as usize;
        let start = Barrier::new(WORKERS);
        let handles = thread::scope(|scope| {
            let tasks: Vec<_> = (0..WORKERS)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        unsafe {
                            let p = address as *mut BfBufHeader;
                            bf_rt_str_dup(p);
                            let w = bf_rt_weak_new(p.cast());
                            bf_rt_str_drop(p);
                            bf_rt_str_drop(p);
                            w
                        }
                    })
                })
                .collect();
            tasks
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        let handle = handles[0];
        assert!(handles.iter().all(|w| *w == handle));
        let race = Barrier::new(WORKERS + 1);
        thread::scope(|scope| {
            for w in handles {
                let gate = &race;
                scope.spawn(move || unsafe {
                    // Upgrade before the gate so every worker holds a live strong owner
                    // when the main thread releases the final initial strong reference.
                    let owner = bf_rt_weak_upgrade(w);
                    assert_eq!(owner as usize, address);
                    gate.wait();
                    bf_rt_str_drop(owner.cast());
                    for _ in 0..1000 {
                        bf_rt_weak_dup(w);
                        let hit = bf_rt_weak_upgrade(w);
                        if !hit.is_null() {
                            assert_eq!(hit as usize, address);
                            // Exercise `bf_rt_side_dup` concurrently with teardown before
                            // releasing both the upgraded and duplicated strong references.
                            bf_rt_side_dup(hit);
                            bf_rt_str_drop(hit.cast());
                            bf_rt_str_drop(hit.cast());
                        }
                        bf_rt_weak_drop(w);
                    }
                    bf_rt_weak_drop(w);
                });
            }
            // Retain one extra weak handle for the post-join deadness assertion below.
            unsafe { bf_rt_weak_dup(handle) };
            race.wait();
            unsafe { bf_rt_str_drop(obj) };
        });
        unsafe {
            assert!(bf_rt_weak_upgrade(handle).is_null());
            bf_rt_weak_drop(handle);
        }
    }
    assert_balanced(before);
}

/// Runs all weak-reference edge-case, lifetime, and concurrency checks sequentially.
///
/// Bundled into a single `#[test]` so exact process-wide RC and sidecar snapshots are
/// never perturbed by concurrent test threads. Validates the 24-byte [`SideTableEntry`]
/// layout, null (`0`) and immortal (`empty_buf_ptr() | 1`) weak-handle encodings, and
/// then runs [`immediate_destruction`], [`shared_write_detaches`],
/// [`concurrent_install_and_upgrade`], and [`race_last_owners`].
#[test]
fn sidecar_lifetime_and_contention() {
    bf_rt_init();
    assert_eq!(size_of::<SideTableEntry>(), 24);
    unsafe {
        // Null weak handles must be safe no-ops and always report dead.
        bf_rt_weak_dup(0);
        bf_rt_weak_drop(0);
        assert!(bf_rt_weak_upgrade(0).is_null());
        assert_eq!(bf_rt_weak_is_alive(0), 0);
        // Immortal sentinels encode the object pointer directly with LSB 1 and skip sidecars.
        let empty = empty_buf_ptr();
        let immortal = bf_rt_weak_new(empty.cast());
        assert_eq!(immortal, empty as usize | 1);
        assert_eq!(bf_rt_weak_upgrade(immortal), empty.cast());
        bf_rt_weak_drop(immortal);
    }
    immediate_destruction();
    shared_write_detaches();
    concurrent_install_and_upgrade();
    race_last_owners();
}
