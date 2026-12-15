//! `std::testing` runtime hooks (`RUNTIME.md §6.1`).
//!
//! Provides cross-platform subprocess isolation for `testing.expect_exit(code, f)` (spawning the
//! `bf` binary in internal thunk mode so Windows works cleanly without POSIX `fork()`), plus
//! formatted failure message helpers for `assert_eq`, `assert_ne`, and `assert_no_leaks`.

use crate::mem::{BfBufHeader, RcStats};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::process::Command;

/// Formats a failure message for `testing.assert_eq(actual, expected)` using universal `to_str`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_testing_assert_eq_fail_msg(
    actual: *const u8,
    expected: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let a_str = unsafe { ops.to_str_elem(actual) };
    let e_str = unsafe { ops.to_str_elem(expected) };
    let msg = format!(
        "assertion `assert_eq` failed: actual `{}` != expected `{}`",
        unsafe { str_as_rust(a_str) },
        unsafe { str_as_rust(e_str) }
    );
    unsafe {
        bf_rt_str_drop(a_str);
        bf_rt_str_drop(e_str);
    }
    alloc_str_from_rust(&msg)
}

/// Formats a failure message for `testing.assert_ne(actual, expected)` using universal `to_str`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_testing_assert_ne_fail_msg(
    actual: *const u8,
    expected: *const u8,
    ops: *const TypeOps,
) -> *mut BfBufHeader {
    let ops = unsafe { &*ops };
    let a_str = unsafe { ops.to_str_elem(actual) };
    let e_str = unsafe { ops.to_str_elem(expected) };
    let msg = format!(
        "assertion `assert_ne` failed: both values equal `{}` (expected `{}`)",
        unsafe { str_as_rust(a_str) },
        unsafe { str_as_rust(e_str) }
    );
    unsafe {
        bf_rt_str_drop(a_str);
        bf_rt_str_drop(e_str);
    }
    alloc_str_from_rust(&msg)
}

/// Verifies `allocs == frees && sidecars_alloc == sidecars_freed && live_bytes == 0`.
/// Returns `1` on pass, or `0` on leak (writing an owned diagnostic `Str` into `*out_fail_msg`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_testing_check_no_leaks(
    stats: *const RcStats,
    out_fail_msg: *mut *mut BfBufHeader,
) -> u8 {
    let s = unsafe { *stats };
    if s.allocs == s.frees && s.sidecars_alloc == s.sidecars_freed && s.live_bytes == 0 {
        1
    } else {
        let msg = format!(
            "memory leak detected: allocs={}, frees={}, live_bytes={}, sidecars_alloc={}, sidecars_freed={}",
            s.allocs, s.frees, s.live_bytes, s.sidecars_alloc, s.sidecars_freed
        );
        unsafe { *out_fail_msg = alloc_str_from_rust(&msg) };
        0
    }
}

/// Executes thunk `thunk_id` in an isolated child subprocess and checks whether its exit code
/// matches `expected_code`. Returns `1` on `#Ok(())` or `0` on `#Fail(Str)` (writing `*out_fail_msg`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_testing_expect_exit(
    expected_code: i32,
    thunk_id: u32,
    out_fail_msg: *mut *mut BfBufHeader,
) -> u8 {
    let Ok(src_file) = std::env::var("BF_CURRENT_SOURCE_FILE") else {
        let msg = "testing.expect_exit requires `BF_CURRENT_SOURCE_FILE` (run via `bf test` or `bf run`)";
        unsafe { *out_fail_msg = alloc_str_from_rust(msg) };
        return 0;
    };
    let exe = std::env::var("BF_EXE_PATH")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_exe().ok());
    let Some(exe_path) = exe else {
        let msg = "testing.expect_exit could not locate `bf` executable";
        unsafe { *out_fail_msg = alloc_str_from_rust(msg) };
        return 0;
    };

    let output = Command::new(exe_path)
        .args(["__run-thunk", &src_file, &thunk_id.to_string()])
        .output();

    match output {
        Ok(out) => {
            let actual = out.status.code().unwrap_or(-1);
            if actual == expected_code {
                1
            } else {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let msg = format!(
                    "expect_exit failed: expected exit code {expected_code}, got {actual} (stderr: {})",
                    stderr.trim()
                );
                unsafe { *out_fail_msg = alloc_str_from_rust(&msg) };
                0
            }
        }
        Err(e) => {
            let msg = format!("expect_exit failed to spawn worker subprocess: {e}");
            unsafe { *out_fail_msg = alloc_str_from_rust(&msg) };
            0
        }
    }
}
