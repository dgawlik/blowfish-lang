//! Keep the exact process-wide RC counter checks isolated from other test binaries.
use bf_rt::*;
use std::sync::Barrier;
use std::thread;

fn assert_balanced(before: RcRawSnapshot) {
    let stats = diff_snapshots(before, take_raw_snapshot());
    assert_eq!(stats.allocs, stats.frees, "{stats:?}");
    assert_eq!(stats.live_bytes, 0);
    assert_eq!(stats.sidecars_alloc, stats.sidecars_freed);
}

fn immediate_destruction() {
    let before = take_raw_snapshot();
    unsafe {
        let payload = alloc_str_from_rust(&"x".repeat(1024 * 1024));
        let cell = bf_rt_rawval_alloc((&payload as *const *mut BfBufHeader).cast(), &OPS_STR);
        let w = bf_rt_weak_new(cell.cast());
        assert_eq!(w, bf_rt_weak_new(cell.cast()));
        assert_eq!(bf_rt_rc_is_unique(cell.cast()), 0);
        let live = bf_rt_weak_upgrade(w);
        assert_eq!(live.cast::<u8>(), cell);
        bf_rt_rawval_drop(cell, &OPS_STR);
        assert_eq!(bf_rt_weak_is_alive(w), 1);
        bf_rt_rawval_drop(live.cast(), &OPS_STR);
        let dead = diff_snapshots(before, take_raw_snapshot());
        assert_eq!(dead.frees, 2);
        assert_eq!(dead.live_bytes, 24);
        assert_eq!(dead.sidecars_alloc, 1);
        assert_eq!(dead.sidecars_freed, 0);
        bf_rt_weak_drop(w);
        for _ in 0..10000 {
            let other = bf_rt_alloc_box(16, 8);
            assert!(bf_rt_weak_upgrade(w).is_null());
            bf_rt_free_box(other, 16);
        }
        bf_rt_weak_drop(w);
    }
    assert_balanced(before);
}

fn shared_write_detaches() {
    let before = take_raw_snapshot();
    unsafe {
        let value = 5i64;
        let cell = bf_rt_rawval_alloc((&value as *const i64).cast(), OPS_I64);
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

// Exercise both orders of the last external weak and implicit weak releases.
// Neither thread may touch the sidecar after surrendering its own count.
fn race_last_owners() {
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

fn concurrent_install_and_upgrade() {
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
                    let owner = bf_rt_weak_upgrade(w);
                    assert_eq!(owner as usize, address);
                    gate.wait();
                    bf_rt_str_drop(owner.cast());
                    for _ in 0..1000 {
                        bf_rt_weak_dup(w);
                        let hit = bf_rt_weak_upgrade(w);
                        if !hit.is_null() {
                            assert_eq!(hit as usize, address);
                            bf_rt_side_dup(hit);
                            bf_rt_str_drop(hit.cast());
                            bf_rt_str_drop(hit.cast());
                        }
                        bf_rt_weak_drop(w);
                    }
                    bf_rt_weak_drop(w);
                });
            }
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

#[test]
fn sidecar_lifetime_and_contention() {
    bf_rt_init();
    assert_eq!(size_of::<SideTableEntry>(), 24);
    unsafe {
        bf_rt_weak_dup(0);
        bf_rt_weak_drop(0);
        assert!(bf_rt_weak_upgrade(0).is_null());
        assert_eq!(bf_rt_weak_is_alive(0), 0);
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
