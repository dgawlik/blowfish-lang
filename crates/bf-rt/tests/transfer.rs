//! Integration tests for cross-thread transfer preparation ([`bf_rt_mark_shared`]).
//!
//! Uses real OS [`File`] handles and weak sidecars to verify the ownership and RC-promotion
//! invariants enforced before a value crosses a thread boundary (prior to the stdlib file API):
//! - External aliasing of a [`Trace::Exclusive`] handle—either directly on the child handle or
//!   on an enclosing container—traps fatally with `AliasedHandleError`.
//! - Aliases strictly internal to the transferred graph leave an exclusive handle and its unique
//!   container with positive thread-local reference counts.
//! - Repeated `bf_rt_mark_shared` broadcasts over already-shared objects are idempotent and do
//!   not disturb a unique root whose child was promoted earlier.
//! - Transferring a weak handle forces concurrent-safe inline promotion of reachable descendants
//!   and remains race-free when worker threads upgrade concurrently with the final strong drop.

use bf_rt::*;
use std::fs::File;
use std::process::Command;

/// Minimal heap-allocated wrapper pairing a Blowfish Perceus RC header with an OS [`File`].
///
/// Uses `#[repr(C)]` so [`header`] sits at offset `0`, matching the layout expected by generic
/// runtime helpers such as [`bf_rt_rc_dup`] and [`bf_rt_mark_shared`].
#[repr(C)]
struct FileCell {
    /// Positive thread-local strong reference count (initialized to `1`).
    header: i64,
    /// Underlying exclusive OS file handle managed by this cell.
    file: File,
}

/// Custom [`TypeOps::drop_fn`] destructor for a [`FileCell`] pointer stored in `slot`.
///
/// Decrements [`FileCell::header`] and, when the final strong reference drops to `0`, runs
/// [`FileCell`]'s Rust destructor in place before returning its backing memory via [`bf_free`].
///
/// # Arguments
/// - `slot`: pointer to the slot holding a `*mut FileCell`.
///
/// # Safety
/// `slot` must point to a valid, initialized `*mut FileCell` representing one owned strong
/// reference, and the cell's `header` must remain positive (thread-local).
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

/// Constructs a pointer-sized [`TypeOps`] descriptor tagged [`Trace::Exclusive`] for [`FileCell`].
///
/// Starts from a `u64`-sized rawval descriptor (matching pointer layout) and overrides its trace
/// tag and destructor so `Vec[FileCell]` containers treat entries as non-shareable handles.
fn file_ops() -> TypeOps {
    let mut ops = make_rawval_ops(OPS_U64);
    ops.trace = Trace::Exclusive;
    ops.drop_fn = Some(drop_file);
    ops
}

/// Allocates a uniquely owned (`header = 1`) [`FileCell`] wrapping a read handle to this binary.
///
/// # Returns
/// Raw pointer to the newly initialized heap [`FileCell`]; callers own one strong reference.
///
/// # Panics
/// Panics if the current executable path cannot be queried or opened.
fn file_cell() -> *mut FileCell {
    let file = File::open(std::env::current_exe().unwrap()).unwrap();
    unsafe {
        let p = bf_alloc(size_of::<FileCell>(), align_of::<FileCell>()).cast::<FileCell>();
        p.write(FileCell { header: 1, file });
        p
    }
}

/// Verifies that transferring a [`Trace::Exclusive`] handle with any external alias aborts with
/// `AliasedHandleError` (exit code `101`).
///
/// Covers two alias configurations via the `BF_TRANSFER_TRAP` environment variable:
/// - `"root"`: an extra strong reference is held on the enclosing `Vec`.
/// - `"child"`: an extra strong reference is held directly on the [`FileCell`].
#[test]
fn external_handle_alias_is_fatal() {
    // Re-exec branch: runs the offending transfer in an isolated child process so the fatal
    // runtime trap (exit code 101) can be asserted without crashing the parent test runner.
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

/// Verifies that a [`FileCell`] aliased solely inside the transferred `Vec` crosses threads
/// without promoting either header to negative shared atomic RC encoding.
///
/// Because both strong references to `file` live inside `v` (`hits == count == 2`) and `v` itself
/// is unique (`header == 1`), [`bf_rt_mark_shared`] allows transfer and leaves both headers
/// positive for the receiving thread to use and drop cleanly.
#[test]
fn internal_aliases_transfer_without_sharing_the_file() {
    unsafe {
        let ops = file_ops();
        let file = file_cell();
        let mut v = bf_rt_vec_new();
        // Retain a second strong reference so the two pushes below share ownership inside `v`.
        bf_rt_rc_dup(file.cast());
        for _ in 0..2 {
            v = bf_rt_vec_push(v, (&raw const file).cast(), &ops);
        }
        bf_rt_mark_shared((&raw const v).cast(), &make_vec_ops(&ops));
        assert_eq!((*v).header, 1);
        assert_eq!((*file).header, 2);
        // Raw pointers are not `Send`; pass addresses as integers after `bf_rt_mark_shared`
        // completes transfer validation.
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

/// Verifies selective RC promotion for a unique container holding an aliased child, and confirms
/// that repeatedly broadcasting [`bf_rt_mark_shared`] over an already-shared graph is idempotent.
///
/// Inline shared counts use negative even encoding (`-2 * count`), so a count of `2` becomes `-4`.
/// The first transfer keeps the unique `Vec` at `header == 1` while promoting `s` to `-4`; after
/// aliasing `v` (`count == 2`), 10,000 repeated calls must keep both headers stable at `-4`.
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
        // Alias the root vector so subsequent transfers promote `v` as well and then hit the
        // already-shared boundary check on every repeated broadcast.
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

/// Verifies that transferring a weak handle promotes descendants reachable via its sidecar and
/// safely coordinates concurrent [`bf_rt_weak_upgrade`] calls against the final strong drop.
///
/// Even though `s` has only a single strong owner (`header == 1`), reaching it through a weak
/// sidecar forces promotion to `-2` (`-2 * 1`) because future upgrades may expose it to other
/// threads concurrently. Eight scoped workers then synchronize with the owner thread at a
/// [`std::sync::Barrier`] before racing repeated upgrade/drop loops against final destruction.
#[test]
fn weak_transfer_promotes_children_and_races_final_drop() {
    unsafe {
        let s = alloc_str_from_rust("reachable only by upgrade");
        let cell = bf_rt_rawval_alloc((&raw const s).cast(), &OPS_STR);
        let w = bf_rt_weak_new(cell.cast());
        let target = make_rawval_ops(&OPS_STR);
        let mut ops = make_weak_ops(8);
        // Point `inner_a` at the boxed `RawVal[Str]` layout so `bf_rt_mark_shared` traverses
        // past the weak sidecar into `s`.
        ops.inner_a = &target;
        bf_rt_mark_shared((&raw const w).cast(), &ops);
        assert_eq!((*s).header, -2);
        // 8 worker threads plus the owning thread releasing `cell`.
        let barrier = std::sync::Barrier::new(9);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                bf_rt_weak_dup(w);
                let gate = &barrier;
                scope.spawn(move || {
                    // Upgrade while `cell` is still guaranteed live, then race its drop against
                    // the owner thread releasing the original strong reference.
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
