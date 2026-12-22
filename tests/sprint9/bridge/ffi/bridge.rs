//! Rust FFI bridge module for the `demo/interop` Sprint 9 test fixture.
//!
//! Referenced by `ffi.rust_bridge` in `tests/sprint9/bridge/bundle.json`, this
//! file is compiled by the `bf` CLI into an isolated per-package shim crate
//! alongside generated ABI adapters. Its primary entry points are declared in
//! `src/main.bf` via `extern "rust" from "bridge"` and exercised end-to-end by
//! `crates/bf-cli/tests/sprint9_harness.rs::rust_bridge` under both JIT
//! execution (`bf run`), leak-checked testing (`bf test --check-leaks`), and
//! AOT native release compilation.
//!
//! Together, these functions cover FFI marshaling for borrowed and owned UTF-8
//! strings and byte slices, `Result` and `Option` values, panic propagation,
//! in-place mutation of owned buffers, and borrowed `Result` parameters.

/// Returns a greeting string prefixed with `"Hello "` for the given input.
///
/// Exercises marshaling a borrowed `Str` (`&str`) argument into Rust and
/// returning an owned `Str` (`String`) across the bridge boundary.
///
/// # Arguments
/// * `s` - Borrowed UTF-8 name or target to greet.
///
/// # Returns
/// A newly allocated [`String`] of the form `"Hello {s}"`.
pub fn greet(s: &str) -> String {
    format!("Hello {s}")
}

/// Returns a new byte vector containing the elements of `b` in reverse order.
///
/// Exercises marshaling a borrowed `Bytes` (`&[u8]`) slice into Rust and
/// returning an owned `Bytes` (`Vec<u8>`) across the bridge boundary.
///
/// # Arguments
/// * `b` - Borrowed slice of raw bytes to reverse.
///
/// # Returns
/// A [`Vec<u8>`] holding a reversed copy of `b`.
pub fn reverse(b: &[u8]) -> Vec<u8> {
    b.iter().rev().copied().collect()
}

/// Uppercases a non-empty string or reports an error for empty input.
///
/// Bound in `src/main.bf` as `-> [#Ok(Str) | #Err(Str)]` to verify variant
/// conversion for both `Ok` and `Err` outcomes across the Rust bridge.
///
/// # Arguments
/// * `s` - Borrowed UTF-8 string to convert.
///
/// # Returns
/// `Ok` containing the uppercase equivalent of `s` when `s` is non-empty.
///
/// # Errors
/// Returns `Err("empty")` when `s` is empty.
pub fn result(s: &str) -> Result<String, String> {
    if s.is_empty() {
        Err("empty".into())
    } else {
        Ok(s.to_uppercase())
    }
}

/// Increments the integer inside `s` by `1`, preserving `None`.
///
/// Exercises nullable `Int?` (`Option<i64>`) marshaling in both parameter and
/// return positions.
///
/// # Arguments
/// * `s` - Optional 64-bit signed integer.
///
/// # Returns
/// `Some(x + 1)` if `s` is `Some(x)`, or `None` if `s` is `None`.
pub fn maybe(s: Option<i64>) -> Option<i64> {
    s.map(|x| x + 1)
}

/// Unconditionally panics to test panic propagation across the Rust bridge.
///
/// Invoked by `src/main.bf` when command-line arguments are supplied so the
/// integration test can confirm the bridge surfaces exit code `101` under both
/// JIT and native execution instead of corrupting state or unwinding unchecked.
///
/// # Panics
/// Always panics with `"bridge panic"`.
pub fn explode() {
    panic!("bridge panic")
}

/// Appends an ASCII exclamation mark to both `s` and `b` in place.
///
/// Provides bridge coverage for passing mutable owned buffers (`&mut String`
/// and `&mut Vec<u8>`) by reference and observing mutations after the call.
///
/// # Arguments
/// * `s` - Mutable UTF-8 string buffer to append `'!'` to.
/// * `b` - Mutable byte buffer to append `b'!'` to.
pub fn stamp(s: &mut String, b: &mut Vec<u8>) {
    s.push('!');
    b.push(b'!')
}

/// Extracts the inner string slice from either variant of `result` as an owned [`String`].
///
/// Provides bridge coverage for accepting a `Result` carrying borrowed `&str`
/// payloads in both `Ok` and `Err` positions.
///
/// # Arguments
/// * `result` - Borrowed success or error string slice.
///
/// # Returns
/// An owned [`String`] cloned from the `Ok` slice if present, or from the
/// `Err` slice otherwise.
pub fn extract(result: Result<&str, &str>) -> String {
    result.unwrap_or_else(|e| e).to_owned()
}
