//! `std::testing` runtime hooks (`RUNTIME.md §6.1`).
//!
//! Provides the C-ABI helpers emitted by `bf-codegen` (via `RuntimeFuncs`) to back Blowfish's
//! built-in test assertions and isolation primitives:
//! - **Assertion failure formatting**: [`bf_rt_testing_assert_eq_fail_msg`] and
//!   [`bf_rt_testing_assert_ne_fail_msg`] render arbitrary values through their [`TypeOps`]
//!   `to_str_elem` vtable entry while immediately releasing temporary `Str` values.
//! - **Leak verification**: [`bf_rt_testing_check_no_leaks`] compares an [`RcStats`] snapshot
//!   or delta to ensure heap allocations, bytes, and weak-reference sidecars are balanced.
//! - **Subprocess exit testing**: [`bf_rt_testing_expect_exit`] runs a compiled test thunk in
//!   a fresh `bf __run-thunk` child process so fatal exits and traps are isolated across
//!   platforms (including Windows, where POSIX `fork()` is unavailable).
//!
//! Functions returning `u8` follow the tagged result convention used by `IrInst::Testing*`:
//! `1` represents `#Ok(())` (leaving `*out_fail_msg` untouched) and `0` represents `#Fail(Str)`
//! (writing a newly allocated, caller-owned diagnostic `Str` into `*out_fail_msg`).

use crate::mem::{BfBufHeader, RcStats};
use crate::str_rt::{alloc_str_from_rust, bf_rt_str_drop, str_as_rust};
use crate::type_ops::TypeOps;
use std::process::Command;

/// Formats a failure message for `testing.assert_eq(actual, expected)` using universal `to_str`.
///
/// Called on the failure branch of equality assertions in generated code (`bf-codegen`). Both
/// operands are formatted via `ops.to_str_elem`, and the intermediate `Str` buffers are dropped
/// before returning so diagnostic formatting does not inflate leak-check telemetry.
///
/// # Arguments
/// - `actual`: pointer to the actual value payload matching `ops`.
/// - `expected`: pointer to the expected value payload matching `ops`.
/// - `ops`: [`TypeOps`] vtable describing the operand type's `to_str_fn`.
///
/// # Returns
/// A caller-owned Blowfish `Str` (allocated via [`alloc_str_from_rust`]) describing the mismatch.
///
/// # Safety
/// - `ops` must be a valid, non-null pointer to an initialized [`TypeOps`] descriptor.
/// - `actual` and `expected` must be valid payloads readable by `ops.to_str_fn`.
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
    // Drop temporary `Str` values immediately so assertion formatting leaves zero live RC objects.
    unsafe {
        bf_rt_str_drop(a_str);
        bf_rt_str_drop(e_str);
    }
    alloc_str_from_rust(&msg)
}

/// Formats a failure message for `testing.assert_ne(actual, expected)` using universal `to_str`.
///
/// Called on the failure branch of inequality assertions in generated code (`bf-codegen`). Both
/// operands are formatted via `ops.to_str_elem`, and the intermediate `Str` buffers are dropped
/// before returning so diagnostic formatting does not inflate leak-check telemetry.
///
/// # Arguments
/// - `actual`: pointer to the actual value payload matching `ops`.
/// - `expected`: pointer to the expected value payload matching `ops`.
/// - `ops`: [`TypeOps`] vtable describing the operand type's `to_str_fn`.
///
/// # Returns
/// A caller-owned Blowfish `Str` (allocated via [`alloc_str_from_rust`]) describing the unexpected
/// equality.
///
/// # Safety
/// - `ops` must be a valid, non-null pointer to an initialized [`TypeOps`] descriptor.
/// - `actual` and `expected` must be valid payloads readable by `ops.to_str_fn`.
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
    // Drop temporary `Str` values immediately so assertion formatting leaves zero live RC objects.
    unsafe {
        bf_rt_str_drop(a_str);
        bf_rt_str_drop(e_str);
    }
    alloc_str_from_rust(&msg)
}

/// Verifies that an [`RcStats`] snapshot or delta indicates zero memory or sidecar leaks.
///
/// Checks `allocs == frees && sidecars_alloc == sidecars_freed && live_bytes == 0`.
/// `fbip_reuses` is intentionally excluded because in-place reuse events do not represent
/// leaked allocations.
///
/// # Arguments
/// - `stats`: pointer to the [`RcStats`] record (typically a diff produced by `rc_stats_diff`).
/// - `out_fail_msg`: out-parameter populated with an owned diagnostic `Str` only on failure.
///
/// # Returns
/// `1` (`#Ok(())`) when all counters balance, or `0` (`#Fail(Str)`) when a leak is detected.
///
/// # Safety
/// - `stats` must be a valid, non-null pointer to an initialized [`RcStats`].
/// - `out_fail_msg` must be a valid, non-null, writable pointer when a leak is reported.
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
/// matches `expected_code`.
///
/// Spawns the `bf` executable with internal arguments `__run-thunk <src_file> <thunk_id>` so
/// tests that terminate or trap do not abort the parent test runner. Requires the
/// `BF_CURRENT_SOURCE_FILE` environment variable to identify the source module owning the thunk.
/// The child executable path is resolved from `BF_EXE_PATH` first, falling back to
/// [`std::env::current_exe`].
///
/// # Arguments
/// - `expected_code`: expected process exit status code.
/// - `thunk_id`: compiler-assigned identifier of the thunk inside `BF_CURRENT_SOURCE_FILE`.
/// - `out_fail_msg`: out-parameter populated with an owned diagnostic `Str` only on failure.
///
/// # Returns
/// `1` (`#Ok(())`) if the subprocess exited with `expected_code`, or `0` (`#Fail(Str)`) if
/// required environment metadata is missing, spawning fails, or the exit status does not match.
///
/// # Edge Cases
/// - If the child process is terminated by a signal (no numeric exit code), `actual` defaults to
///   `-1`.
/// - Captured child `stderr` is trimmed and included in the mismatch diagnostic message.
///
/// # Safety
/// - `out_fail_msg` must be a valid, non-null, writable pointer when returning `0`.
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
    // Prefer `BF_EXE_PATH` over `current_exe()` so host harnesses (e.g., integration tests)
    // still re-invoke the `bf` driver rather than themselves.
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
            // Processes killed by a signal yield `code() == None`; map to `-1` for comparison and diagnostics.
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
