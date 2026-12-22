//! Minimal Rust host demonstrating C-ABI interoperability with `geometry.bf`.
//!
//! Companion driver to `geometry.bf`, `geometry.h`, and `host.c`. It statically
//! links the compiled `geometry` library (together with the bundled Blowfish
//! runtime `libbf_rt`) and exercises the C ABI from Rust:
//! - Mirroring a Blowfish `repr(C)` struct layout (`Point`) so values can cross
//!   the FFI boundary by pointer with no marshaling.
//! - Supplying Windows system import libraries (`advapi32`, `bcrypt`) needed by
//!   the statically linked runtime on Windows targets.
//! - Bootstrapping the Blowfish runtime with [`bf_rt_init`] before calling
//!   exported Blowfish functions.
//! - Calling Blowfish mutable-borrow (`translate`) and immutable-borrow
//!   (`read_x`) exports via Rust's `unsafe extern "C"` declarations. (The
//!   by-value `midpoint` export from `geometry.bf` is exercised in `host.c`.)
//!
//! Expected standard output when linked against compiled `geometry.bf`: `x = 5`.

/// Two-dimensional Cartesian point with a C-compatible layout.
///
/// Mirrors `repr(C) type Point = { x: f64, y: f64 }` in `geometry.bf`. Field
/// order, alignment, and IEEE-754 double-precision representation match the
/// Blowfish definition directly, allowing pointers to cross the C ABI without
/// conversion or copying.
#[repr(C)]
struct Point {
    /// Horizontal (x-axis) coordinate.
    x: f64,
    /// Vertical (y-axis) coordinate.
    y: f64,
}

// Statically linking the prebuilt `geometry` archive bypasses Cargo's
// transitive link propagation for `bf-rt`, so Windows hosts must explicitly
// link the system libraries required by runtime dependencies (such as OS
// entropy and cryptographic/system services).
#[cfg(windows)]
#[link(name = "advapi32")]
#[link(name = "bcrypt")]
unsafe extern "C" {}

// Static link against the compiled `geometry.bf` archive, which also provides
// the `bf-rt` runtime symbols referenced below.
#[link(name = "geometry", kind = "static")]
unsafe extern "C" {
    /// Initializes the Blowfish runtime library (`libbf_rt`).
    ///
    /// Mirrors `bf_rt_init` exported by `bf-rt`. This process-startup hook is
    /// idempotent and thread-safe: it initializes the per-process random
    /// SipHash-1-3 seed used by runtime hashing, maps, and `TypeOps` callbacks
    /// (`mimalloc` initializes lazily on first allocation). Call it before
    /// invoking Blowfish exports that rely on runtime state.
    fn bf_rt_init();

    /// Translates a point in place by `(dx, dy)`.
    ///
    /// Mirrors `pub extern "C" fn translate(mut p: Point, dx: f64, dy: f64)` in
    /// `geometry.bf`. Blowfish's mutable borrow (`mut`) lowers to `*mut Point`,
    /// so updates to `x` and `y` are observed directly by the caller.
    ///
    /// # Arguments
    /// - `p`: Pointer to the point to translate in place.
    /// - `dx`: Offset added to `p.x`.
    /// - `dy`: Offset added to `p.y`.
    ///
    /// # Safety
    /// `p` must be non-null, properly aligned, uniquely accessible for the
    /// duration of the call, and point to an initialized [`Point`].
    fn translate(p: *mut Point, dx: f64, dy: f64);

    /// Reads the x-coordinate of a point without modifying it.
    ///
    /// Mirrors `pub extern "C" fn read_x(ref p: Point) -> f64` in `geometry.bf`.
    /// Blowfish's immutable borrow (`ref`) lowers to `*const Point`.
    ///
    /// # Arguments
    /// - `p`: Pointer to the point to inspect.
    ///
    /// # Returns
    /// The value of `(*p).x`.
    ///
    /// # Safety
    /// `p` must be non-null, properly aligned, valid for reads, and point to an
    /// initialized [`Point`].
    fn read_x(p: *const Point) -> f64;
}

/// Entry point exercising the `geometry.bf` C ABI exports from Rust.
///
/// Allocates a [`Point`] on the stack, initializes the Blowfish runtime,
/// translates the point in place from `(2.0, 1.0)` to `(5.0, 1.0)`, asserts that
/// [`read_x`] observes the updated coordinate, and prints `x = 5` to stdout.
///
/// # Panics
/// Panics if [`read_x`] does not return `5.0` after translation.
fn main() {
    let mut p = Point { x: 2.0, y: 1.0 };
    unsafe {
        // Bootstrap Blowfish runtime state before calling any Blowfish exports.
        bf_rt_init();
        // Mutable borrow (`mut p: Point` -> `*mut Point`): mutates `p` in place.
        translate(&mut p, 3.0, 0.0);
        // Shared borrow (`ref p: Point` -> `*const Point`): reads `p.x` without mutation.
        assert_eq!(read_x(&p), 5.0);
    }
    println!("x = {}", p.x);
}
