//! C-ABI test provider exposing `#[repr(C)]` types and unmangled `extern "C"` functions.
//!
//! This fixture exercises common FFI boundary patterns for the `sprint9` tests:
//! - Passing and returning a small `#[repr(C)]` struct by value ([`midpoint`]).
//! - Mutating a `#[repr(C)]` struct in place via mutable reference ([`translate`]).
//! - Reading and mutating a larger fixed-size array struct ([`Matrix`]) through shared and
//!   mutable references ([`sample`], [`update`]).
//! - Returning an unsigned byte constant ([`flag`]).
//! - Returning nullable vs. non-null opaque handles ([`db_open`]) and inspecting handle
//!   presence without dereferencing ([`present`], [`verify`]).
//!
//! All exported functions use `#[unsafe(no_mangle)]` and the `"C"` calling convention so
//! external callers can resolve them by symbol name without Rust name mangling.

/// Two-dimensional point with C-compatible layout for FFI pass-by-value and mutation tests.
///
/// Implements [`Copy`] and [`Clone`] so it can be passed and returned by value across the
/// C ABI in [`midpoint`]. The coordinate fields are private to Rust, so callers interact
/// with `Point` either through the exported functions or via its raw C layout
/// (`{ f64, f64 }`).
#[derive(Copy, Clone)]
#[repr(C)]
pub struct Point {
    /// Horizontal coordinate.
    x: f64,
    /// Vertical coordinate.
    y: f64,
}

/// Fixed-size 16-element matrix with C-compatible layout (128 bytes).
///
/// Unlike [`Point`], `Matrix` does not derive [`Copy`] or [`Clone`] and is exposed strictly
/// by reference via [`sample`] and [`update`], exercising indirect aggregate access across
/// the FFI boundary.
#[repr(C)]
pub struct Matrix {
    /// Flat row/column storage of 16 `f64` elements (indexed `0..16`).
    m: [f64; 16],
}

/// Computes the component-wise arithmetic midpoint between two [`Point`] values.
///
/// # Arguments
///
/// * `a` - First endpoint passed by value.
/// * `b` - Second endpoint passed by value.
///
/// # Returns
///
/// A [`Point`] whose `x` and `y` coordinates are the averages of `a` and `b`.
#[unsafe(no_mangle)]
pub extern "C" fn midpoint(a: Point, b: Point) -> Point {
    Point {
        x: (a.x + b.x) / 2.,
        y: (a.y + b.y) / 2.,
    }
}

/// Translates a [`Point`] in place by the given offsets.
///
/// # Arguments
///
/// * `p` - Mutable reference to the point to update.
/// * `dx` - Offset added to the `x` coordinate.
/// * `dy` - Offset added to the `y` coordinate.
///
/// # ABI Notes
///
/// Foreign callers passing a raw pointer must ensure it is non-null, properly aligned,
/// initialized, and uniquely aliased for the duration of the call.
#[unsafe(no_mangle)]
pub extern "C" fn translate(p: &mut Point, dx: f64, dy: f64) {
    p.x += dx;
    p.y += dy
}

/// Reads and returns the final element (`m[15]`) of a [`Matrix`].
///
/// # Arguments
///
/// * `m` - Shared reference to the matrix to inspect.
///
/// # Returns
///
/// The `f64` value stored at index `15` of `m`.
///
/// # ABI Notes
///
/// Foreign callers passing a raw pointer must ensure it is non-null, properly aligned,
/// and points to an initialized [`Matrix`].
#[unsafe(no_mangle)]
pub extern "C" fn sample(m: &Matrix) -> f64 {
    m.m[15]
}

/// Increments the final element (`m[15]`) of a [`Matrix`] in place by `1.0`.
///
/// # Arguments
///
/// * `m` - Mutable reference to the matrix to modify.
///
/// # ABI Notes
///
/// Foreign callers passing a raw pointer must ensure it is non-null, properly aligned,
/// initialized, and uniquely aliased for the duration of the call.
#[unsafe(no_mangle)]
pub extern "C" fn update(m: &mut Matrix) {
    m.m[15] += 1.
}

/// Returns the constant sentinel byte `255` (`0xFF`).
///
/// Useful for verifying unsigned 8-bit return value handling (no unintended sign extension)
/// across the C ABI.
///
/// # Returns
///
/// Always returns `255`.
#[unsafe(no_mangle)]
pub extern "C" fn flag() -> u8 {
    255
}

/// Simulates opening an opaque handle for the given `port`.
///
/// # Arguments
///
/// * `port` - Port selector; `0` represents an invalid/closed handle request.
///
/// # Returns
///
/// A null pointer when `port == 0`, or a non-null read-only pointer to static constant
/// storage otherwise. Callers must treat the returned pointer as opaque and must not
/// mutate or free it.
#[unsafe(no_mangle)]
pub extern "C" fn db_open(port: u16) -> *const u8 {
    // `&42` undergoes static promotion to `'static` read-only memory, so the returned
    // pointer remains valid after `db_open` returns without heap allocation.
    if port == 0 { std::ptr::null() } else { &42 }
}

/// Reports whether an opaque handle pointer is non-null.
///
/// This function only inspects the pointer address and never dereferences `db`.
///
/// # Arguments
///
/// * `db` - Opaque handle pointer to test (may be null).
///
/// # Returns
///
/// `1` if `db` is non-null, or `0` if `db` is null.
#[unsafe(no_mangle)]
pub extern "C" fn present(db: *const u8) -> u8 {
    (!db.is_null()).into()
}

/// Validates handle presence by delegating to [`present`].
///
/// Like [`present`], this function never dereferences `db`.
///
/// # Arguments
///
/// * `db` - Opaque handle pointer to verify (may be null).
///
/// # Returns
///
/// `1` if `db` is non-null, or `0` if `db` is null.
#[unsafe(no_mangle)]
pub extern "C" fn verify(db: *const u8) -> u8 {
    present(db)
}
