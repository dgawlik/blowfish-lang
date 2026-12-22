//! End-to-end Rust host driver verifying C ABI exports from a `bf`-compiled static library.
//!
//! Built and executed by `crates/bf-cli/tests/sprint9_harness.rs::rust_host`, which compiles
//! `tests/sprint9/exports.bf` with `--staticlib` into `geometry.lib` (Windows) or
//! `libgeometry.a` (Unix) and links it here via `rustc --edition 2024`.
//!
//! Coverage includes:
//! - Runtime bootstrap via [`bf_rt_init`].
//! - Matching `repr(C)` layouts for small ([`Point`]) and large ([`Matrix`]) aggregates passed
//!   by value, by shared/mutable pointer, and returned by value.
//! - Canonical `Bool` ABI normalization (`u8`: `0` -> `0`, nonzero -> `1`).
//! - Repeated large-struct round-trips to expose calling-convention or stack/register bugs.

/// C-ABI-compatible 2D floating-point coordinate mirroring
/// `repr(C) type Point = { x: f64, y: f64 }` in `tests/sprint9/exports.bf`.
///
/// Field order and `#[repr(C)]` layout must stay synchronized with `exports.bf` so both
/// by-value and pointer-based calls agree on offsets and calling convention classification.
/// Derives `Copy` and `Clone` so callers can snapshot a value before mutating it in place.
#[derive(Copy, Clone)]
#[repr(C)]
struct Point {
    /// Horizontal coordinate.
    x: f64,
    /// Vertical coordinate.
    y: f64,
}

/// C-ABI-compatible 128-byte matrix payload mirroring
/// `repr(C) type Matrix = { m: [f64; 16] }` in `tests/sprint9/exports.bf`.
///
/// Because 16 `f64` elements exceed typical register-passing thresholds on C ABIs, passing
/// and returning `Matrix` by value exercises indirect-argument and sret return lowering.
#[repr(C)]
struct Matrix {
    /// Row-major (or flat) storage of 16 double-precision values.
    m: [f64; 16],
}

// Link Windows system libraries required by the statically linked `bf` runtime (e.g., OS
// entropy/crypto primitives used for runtime initialization) when driving it from Rust.
#[cfg(windows)]
#[link(name = "advapi32")]
#[link(name = "bcrypt")]
unsafe extern "C" {}

// Foreign runtime and exported Blowfish functions supplied by the `geometry` staticlib built
// from `tests/sprint9/exports.bf`.
#[link(name = "geometry", kind = "static")]
unsafe extern "C" {
    /// Initializes global `bf` runtime state (per-process random SipHash-1-3 seed).
    ///
    /// Idempotent and thread-safe; should be called before invoking exported Blowfish code.
    fn bf_rt_init();

    /// Computes the component-wise arithmetic midpoint of `a` and `b`.
    ///
    /// # Arguments
    /// * `a` - First endpoint passed by value.
    /// * `b` - Second endpoint passed by value.
    ///
    /// # Returns
    /// A [`Point`] with coordinates `((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)`.
    fn midpoint(a: Point, b: Point) -> Point;

    /// Translates the point referenced by `p` in place by `(dx, dy)`.
    ///
    /// Corresponds to `mut p: Point` in `exports.bf`, which lowers to `*mut Point` in the C ABI.
    ///
    /// # Arguments
    /// * `p` - Mutable pointer to the [`Point`] to update in place.
    /// * `dx` - Delta added to `p.x`.
    /// * `dy` - Delta added to `p.y`.
    ///
    /// # Safety
    /// `p` must be non-null, properly aligned, and valid for reads and writes to a [`Point`].
    fn translate(p: *mut Point, dx: f64, dy: f64);

    /// Reads the `x` coordinate of the point referenced by `p`.
    ///
    /// Corresponds to `ref p: Point` in `exports.bf`, which lowers to `*const Point` in the C ABI.
    ///
    /// # Arguments
    /// * `p` - Const pointer to the [`Point`] to inspect.
    ///
    /// # Returns
    /// The `x` field stored at `p`.
    ///
    /// # Safety
    /// `p` must be non-null, properly aligned, and valid for reads of a [`Point`].
    fn read_x(p: *const Point) -> f64;

    /// Round-trips a Blowfish `Bool` across the C ABI boundary to verify normalization.
    ///
    /// # Arguments
    /// * `x` - Raw byte representing a boolean (`0` for `false`, any nonzero byte for `true`).
    ///
    /// # Returns
    /// Canonical `u8` boolean value: `0` when `x == 0`, and `1` for any nonzero `x`.
    fn normalize(x: u8) -> u8;

    /// Returns a copy of `a` by value to exercise large `repr(C)` struct ABI handling.
    ///
    /// # Arguments
    /// * `a` - Input [`Matrix`] passed by value.
    ///
    /// # Returns
    /// A [`Matrix`] containing the exact same 16 `f64` elements as `a`.
    fn matrix(a: Matrix) -> Matrix;

    /// Reads the last element (`m[15]`) of the matrix referenced by `a`.
    ///
    /// Corresponds to `ref m: Matrix` in `exports.bf`, which lowers to `*const Matrix` in the
    /// C ABI.
    ///
    /// # Arguments
    /// * `a` - Const pointer to the [`Matrix`] to inspect.
    ///
    /// # Returns
    /// The value at `a.m[15]`.
    ///
    /// # Safety
    /// `a` must be non-null, properly aligned, and valid for reads of a [`Matrix`].
    fn sample(a: *const Matrix) -> f64;
}

/// Runs the FFI interoperability assertions against the linked `geometry` static library
/// and prints `"host passed"` when all checks succeed.
///
/// # Panics
/// Panics if any assertion on returned values, in-place mutation, boolean normalization, or
/// large-struct round-tripping fails.
fn main() {
    unsafe {
        // Bootstrap runtime state before calling into exported Blowfish functions.
        bf_rt_init();

        let mut p = Point { x: 1.0, y: 2.0 };
        // Preserve the pre-translation value so `midpoint` can average old and new coordinates.
        let old = p;
        translate(&mut p, 4.0, 2.0);
        assert_eq!(read_x(&p), 5.0);
        let q = midpoint(old, p);
        assert_eq!((q.x, q.y), (3.0, 3.0));

        // Confirm Blowfish normalizes nonzero raw bytes to canonical `1` at the `Bool` C ABI.
        assert_eq!(normalize(255), 1);
        assert_eq!(normalize(0), 0);

        // Stress-test indirect/sret ABI passing with 10,000 distinct 128-byte matrices to catch
        // calling-convention mismatches, stack corruption, or stale buffer reuse.
        for i in 0..10000 {
            let a = Matrix {
                m: std::array::from_fn(|n| i as f64 + n as f64),
            };
            let b = matrix(a);
            assert_eq!(sample(&b), i as f64 + 15.0);
        }
    }
    println!("host passed");
}
