//! Real handle payloads exercise exclusive transfer before the stdlib file API.
use bf_rt::*;
use std::fs::File;
use std::process::Command;

#[repr(C)]
struct FileCell {
    header: i64,
    file: File,
}

unsafe extern "C" fn drop_file(slot: *mut u8, _: *const TypeOps) {
    unsafe {
        let p = *slot.cast::<*mut FileCell>();
        (*p).header -= 1;
        if (*p).header == 0 {
            std::ptr::drop_in_place(p);
            bf_free(p.cast(), size_of::<FileCell>());
        }
    }
}

fn file_ops() -> TypeOps {
    let mut ops = make_rawval_ops(OPS_U64);
    ops.trace = Trace::Exclusive;
    ops.drop_fn = Some(drop_file);
    ops
}

fn file_cell() -> *mut FileCell {
    let file = File::open(std::env::current_exe().unwrap()).unwrap();
    unsafe {
        let p = bf_alloc(size_of::<FileCell>(), align_of::<FileCell>()).cast::<FileCell>();
        p.write(FileCell { header: 1, file });
        p
    }
}

#[test]
fn external_handle_alias_is_fatal() {
    if let Ok(case) = std::env::var("BF_TRANSFER_TRAP") {
        unsafe {
            let ops = file_ops();
            let cell = file_cell();
            let items = bf_rt_vec_push(bf_rt_vec_new(), (&raw const cell).cast(), &ops);
            if case == "root" {
                bf_rt_rc_dup(items.cast());
            } else {
                bf_rt_rc_dup(cell.cast());
            }
            bf_rt_mark_shared((&raw const items).cast(), &make_vec_ops(&ops));
        }
        panic!("external alias was accepted");
    }
    for case in ["root", "child"] {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "external_handle_alias_is_fatal", "--nocapture"])
            .env("BF_TRANSFER_TRAP", case)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(101));
        assert!(String::from_utf8_lossy(&out.stderr).contains("AliasedHandleError"));
    }
}

#[test]
fn internal_aliases_transfer_without_sharing_the_file() {
    unsafe {
        let ops = file_ops();
        let file = file_cell();
        let mut v = bf_rt_vec_new();
        bf_rt_rc_dup(file.cast());
        for _ in 0..2 {
            v = bf_rt_vec_push(v, (&raw const file).cast(), &ops);
        }
        bf_rt_mark_shared((&raw const v).cast(), &make_vec_ops(&ops));
        assert_eq!((*v).header, 1);
        assert_eq!((*file).header, 2);
        let addr = v as usize;
        let f = file as usize;
        std::thread::spawn(move || {
            assert!((*(f as *mut FileCell)).file.metadata().unwrap().len() > 0);
            bf_rt_vec_drop(addr as *mut BfBufHeader, &file_ops());
        })
        .join()
        .unwrap();
    }
}

#[test]
fn unique_root_with_aliased_child_and_repeated_broadcast() {
    unsafe {
        let s = alloc_str_from_rust("child");
        bf_rt_str_dup(s);
        let v = bf_rt_vec_push(bf_rt_vec_new(), (&raw const s).cast(), &OPS_STR);
        let ops = make_vec_ops(&OPS_STR);
        bf_rt_mark_shared((&raw const v).cast(), &ops);
        assert_eq!((*v).header, 1);
        assert_eq!((*s).header, -4);
        bf_rt_rc_dup(v.cast());
        for _ in 0..10000 {
            bf_rt_mark_shared((&raw const v).cast(), &ops);
        }
        assert_eq!((*v).header, -4);
        assert_eq!((*s).header, -4);
        bf_rt_vec_drop(v, &OPS_STR);
        bf_rt_vec_drop(v, &OPS_STR);
        bf_rt_str_drop(s);
    }
}

#[test]
fn weak_transfer_promotes_children_and_races_final_drop() {
    unsafe {
        let s = alloc_str_from_rust("reachable only by upgrade");
        let cell = bf_rt_rawval_alloc((&raw const s).cast(), &OPS_STR);
        let w = bf_rt_weak_new(cell.cast());
        let target = make_rawval_ops(&OPS_STR);
        let mut ops = make_weak_ops(8);
        ops.inner_a = &target;
        bf_rt_mark_shared((&raw const w).cast(), &ops);
        assert_eq!((*s).header, -2);
        let barrier = std::sync::Barrier::new(9);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                bf_rt_weak_dup(w);
                let gate = &barrier;
                scope.spawn(move || {
                    let owner = bf_rt_weak_upgrade(w);
                    gate.wait();
                    bf_rt_rawval_drop(owner.cast(), &OPS_STR);
                    for _ in 0..10000 {
                        let p = bf_rt_weak_upgrade(w);
                        if !p.is_null() {
                            bf_rt_rawval_drop(p.cast(), &OPS_STR);
                        }
                    }
                    bf_rt_weak_drop(w);
                });
            }
            barrier.wait();
            bf_rt_rawval_drop(cell, &OPS_STR);
        });
        assert!(bf_rt_weak_upgrade(w).is_null());
        bf_rt_weak_drop(w);
    }
}
