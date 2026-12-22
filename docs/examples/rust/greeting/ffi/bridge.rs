//! Example Rust FFI bridge for the `greeting` Blowfish sample package.
//!
//! Exports host functions declared via `extern "rust" from "bridge"` in
//! `docs/examples/rust/greeting/src/main.bf`. During JIT execution or native
//! builds, the Blowfish CLI compiles this module into a generated shim crate
//! that adapts Rust signatures (such as `&str` and `Result<String, String>`)
//! to Blowfish values and tagged unions (`Str` and `[#Ok(Str) | #Err(Str)]`).

/// Formats a greeting message for the supplied `name`.
///
/// Bound from Blowfish as `effect fn greet(name: Str) -> [#Ok(Str) | #Err(Str)]`,
/// so `Ok` and `Err` values surface directly as the corresponding `#Ok` and
/// `#Err` variants at the call site.
///
/// # Arguments
/// * `name` - Recipient name to include in the greeting.
///
/// # Returns
/// `Ok("Hello, <name>")` when `name` is non-empty.
///
/// # Errors
/// Returns `Err("name required")` if `name` is empty.
pub fn greet(name: &str) -> Result<String, String> {
    // Reject empty input as a recoverable error so the caller receives `#Err`
    // across the FFI boundary instead of producing a malformed greeting.
    if name.is_empty() {
        return Err("name required".to_owned());
    }
    Ok(format!("Hello, {name}"))
}
