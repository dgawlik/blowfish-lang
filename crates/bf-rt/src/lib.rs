//! Blowfish Runtime Support Library (`libbf_rt`).
//!
//! This crate is the core runtime linked into JIT-executed sessions (`bf-codegen`),
//! standalone native executables (`bf-standalone`), and static libraries. It provides
//! the `mimalloc`-backed allocator, biased Perceus reference-counting primitives,
//! weak/side-table references, SipHash-1-3 hashing, copy-on-write collections, runtime
//! type descriptors, concurrency/OS support, and the C-ABI entry points emitted by
//! `bf-codegen::rt_abi`.
//!
//! # Module Organization
//! - **Memory & RC**: [`mem`] (`BfHeader`, `BfBufHeader`, `mimalloc` allocation, and
//!   RC/leak telemetry), [`weak`] (side-table weak references and thread-safe atomic RC
//!   headers).
//! - **Core Values & Hashing**: [`hash`] (per-process seeded SipHash-1-3), [`str_rt`]
//!   (`Str`), [`bytes_rt`] (sliceable CoW `Bytes`), [`vec_rt`] (`Vec[T]`), [`map_rt`]
//!   (`Map[K, V]`), and [`rawval_rt`] (`RawVal[T]` with FBIP reuse).
//! - **Type Metadata**: [`type_ops`] (generic C-ABI `TypeOps` vtables) and [`arena`]
//!   (memoized descriptor construction and [`bf_rt_c_field`] marshaling).
//! - **Concurrency & OS**: [`transfer`] (object-graph transfer verification),
//!   [`concurrency`] (worker threads, mailboxes, ask/reply), `os` (files, sockets,
//!   processes, CLI args), and `tls` (blocking `rustls` transport).
//! - **Testing & FFI**: [`testing_rt`] (`std::testing` subprocess/assertion hooks) and
//!   [`ffi_api`] (self-contained C-ABI vtable contract for generated bridge crates).
//!
//! Public items from all runtime submodules except [`arena`] and [`ffi_api`] are
//! re-exported at the crate root for convenience. [`arena`] re-exports only
//! [`bf_rt_c_field`], while [`ffi_api`] remains namespaced.
//!
//! # Items Defined Directly in This Module
//! - [`FFI_API`]: Static [`ffi_api::BfRtVtable`] passed to generated FFI bridge crates so
//!   allocations and panics remain owned by the host runtime.
//! - **Lifecycle & Traps**: [`bf_rt_init`], [`bf_rt_panic`], [`panic_str`],
//!   [`bf_rt_trap_overflow`], [`bf_rt_trap_div_zero`], [`bf_rt_trap_invalid_exit`], and
//!   [`bf_rt_io_exit`]. Runtime traps exit immediately with code `101`; application exits
//!   are restricted to `0..=99`.
//! - **Printing Hooks**: `bf_rt_print_*` routines backing `io.println` and `io.eprintln`.
//! - **128-bit Arithmetic & Checked Conversions**: [`bf_rt_int128_binop`],
//!   [`bf_rt_try_f64_to_int`], [`bf_rt_f64_to_int128`], [`bf_rt_int128_to_f64`],
//!   [`bf_rt_int128_to_f32`], and [`bf_rt_try_int_to_int`]. Values of width 128 cross
//!   the C ABI as `(lo, hi)` `u64` pairs with out-pointers for MSVC C-ABI compatibility.

pub mod bytes_rt;
pub mod concurrency;
pub mod hash;
pub mod map_rt;
pub mod mem;
pub mod rawval_rt;
pub mod str_rt;
pub mod testing_rt;
pub mod transfer;
pub mod type_ops;
pub mod vec_rt;
pub mod weak;

pub mod arena;
mod os;
mod tls;
pub use arena::bf_rt_c_field;
pub mod ffi_api;

/// Host-runtime callback table passed to generated FFI bridge crates.
///
/// Routing string, byte, and boxed allocations as well as fatal panics through this
/// single static vtable guarantees every heap buffer belongs to the caller's `mimalloc`
/// instance (preventing cross-allocator frees) and that panics never unwind across the
/// C ABI boundary.
pub static FFI_API: ffi_api::BfRtVtable = ffi_api::BfRtVtable {
    alloc_str: ffi_str,
    alloc_bytes: ffi_bytes,
    alloc_box: bf_rt_alloc_box,
    panic: bf_rt_panic,
};

/// Type-erased adapter exposing [`bf_alloc_str`] in [`FFI_API`].
///
/// Erasure to `*mut u8` keeps `ffi_api.rs` self-contained (free of `BfBufHeader`) so it
/// can be embedded verbatim into standalone bridge crates.
///
/// # Safety
/// `p` must be valid for reads of `n` bytes when `n > 0` and non-null.
unsafe extern "C" fn ffi_str(p: *const u8, n: usize) -> *mut u8 {
    unsafe { bf_alloc_str(p, n).cast() }
}

/// Type-erased adapter exposing [`bf_alloc_bytes`] in [`FFI_API`].
///
/// Erasure to `*mut u8` keeps `ffi_api.rs` self-contained (free of `BfBufHeader`) so it
/// can be embedded verbatim into standalone bridge crates.
///
/// # Safety
/// `p` must be valid for reads of `n` bytes when `n > 0` and non-null.
unsafe extern "C" fn ffi_bytes(p: *const u8, n: usize) -> *mut u8 {
    unsafe { bf_alloc_bytes(p, n).cast() }
}

pub use bytes_rt::*;
pub use concurrency::*;
pub use hash::*;
pub use map_rt::*;
pub use mem::*;
pub use os::*;
pub use rawval_rt::*;
pub use str_rt::*;
pub use testing_rt::*;
pub use transfer::*;
pub use type_ops::*;
pub use vec_rt::*;
pub use weak::*;

use std::io::{self, Write};
use std::sync::Once;

/// Synchronization guard ensuring [`bf_rt_init`] initializes global runtime state once.
static INIT: Once = Once::new();

/// Idempotent process startup runtime bootstrap (RUNTIME.md §7.1).
///
/// Initializes the per-process random SipHash-1-3 key used by [`hash`], [`map_rt`], and
/// `TypeOps` hashing callbacks. (`mimalloc` initializes itself lazily on first
/// allocation.) Safe to call multiple times or concurrently from multiple threads.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_init() {
    INIT.call_once(|| {
        hash::init_hash_seed();
    });
}

/// Fail-fast process-wide panic exiting with standard code `101` (RUNTIME.md §7.2–§7.3).
///
/// Prints `panic: <msg>` to stderr, flushes both stderr and stdout (because
/// [`std::process::exit`] bypasses buffer flushing), and terminates immediately without
/// unwinding. Substitutes `"<panic>"` when `ptr` is null or `len == 0`, and
/// `"<invalid utf-8 panic message>"` if the bytes are not valid UTF-8.
///
/// # Safety
/// `ptr` must be valid for reads of `len` bytes when non-null and `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_panic(ptr: *const u8, len: usize) -> ! {
    let msg = if ptr.is_null() || len == 0 {
        "<panic>"
    } else {
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        std::str::from_utf8(slice).unwrap_or("<invalid utf-8 panic message>")
    };
    let _ = writeln!(io::stderr(), "panic: {msg}");
    let _ = io::stderr().flush();
    let _ = io::stdout().flush();
    std::process::exit(101);
}

/// Internal fail-fast panic helper for Rust runtime code.
///
/// Writes `panic: {msg}` to stderr, flushes both standard streams so buffered output is
/// not lost on immediate termination, and exits the process with code `101`.
pub(crate) fn panic_str(msg: &str) -> ! {
    let _ = writeln!(io::stderr(), "panic: {msg}");
    let _ = io::stderr().flush();
    let _ = io::stdout().flush();
    std::process::exit(101);
}

/// Traps on checked integer arithmetic overflow or signed `MIN / -1` (`MIN % -1`),
/// exiting the process with code `101`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_trap_overflow() -> ! {
    panic_str("integer arithmetic overflow")
}

/// Traps on integer division or remainder by zero, exiting the process with code `101`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_trap_div_zero() -> ! {
    panic_str("integer division or remainder by zero")
}

/// Traps when application code passes an exit code outside `0..=99` to `io.exit`,
/// exiting the process with code `101`.
///
/// # Arguments
/// * `code` - The rejected exit code requested by the application.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_trap_invalid_exit(code: i64) -> ! {
    panic_str(&format!(
        "InvalidExitCode: exit code {code} is outside allowed application range 0..=99"
    ))
}

/// Implements `io.exit(code)`.
///
/// Flushes stdout and stderr and terminates with `code` when `code` is in `0..=99`.
/// Codes outside that range are reserved for runtime diagnostics (such as `101` for
/// panics/traps) and trigger [`bf_rt_trap_invalid_exit`].
///
/// # Arguments
/// * `code` - Desired application exit status (`0..=99`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_io_exit(code: i64) -> ! {
    if (0..=99).contains(&code) {
        let _ = io::stdout().flush();
        let _ = io::stderr().flush();
        std::process::exit(code as i32);
    }
    bf_rt_trap_invalid_exit(code)
}

// -----------------------------------------------------------------------------
// `io.println` (`is_err == 0`) & `io.eprintln` (`is_err != 0`) print hooks
// -----------------------------------------------------------------------------

/// Writes `s` followed by a newline to stdout (`is_err == 0`) or stderr (`is_err != 0`)
/// and flushes immediately so output remains ordered across process exits and traps.
fn write_line(is_err: u8, s: &str) {
    if is_err != 0 {
        let _ = writeln!(io::stderr(), "{s}");
        let _ = io::stderr().flush();
    } else {
        let _ = writeln!(io::stdout(), "{s}");
        let _ = io::stdout().flush();
    }
}

/// Prints a UTF-8 byte slice followed by a newline to stdout or stderr.
///
/// Treats a null pointer or zero length as an empty line and replaces invalid UTF-8
/// with `"<invalid utf-8>"`.
///
/// # Arguments
/// * `is_err` - `0` for stdout (`io.println`), non-zero for stderr (`io.eprintln`).
/// * `ptr` - Pointer to the UTF-8 payload bytes.
/// * `len` - Byte length of the string.
///
/// # Safety
/// `ptr` must point to `len` readable bytes when non-null and `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_print_str(is_err: u8, ptr: *const u8, len: usize) {
    let s = if ptr.is_null() || len == 0 {
        ""
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        std::str::from_utf8(bytes).unwrap_or("<invalid utf-8>")
    };
    write_line(is_err, s);
}

/// Prints a signed 64-bit integer followed by a newline to stdout (`is_err == 0`) or
/// stderr (`is_err != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_i64(is_err: u8, val: i64) {
    write_line(is_err, &val.to_string());
}

/// Prints an unsigned 64-bit integer followed by a newline to stdout (`is_err == 0`) or
/// stderr (`is_err != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_u64(is_err: u8, val: u64) {
    write_line(is_err, &val.to_string());
}

/// Prints a signed 128-bit integer supplied as `(lo, hi)` `u64` halves followed by a
/// newline to stdout (`is_err == 0`) or stderr (`is_err != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_i128(is_err: u8, lo: u64, hi: u64) {
    let val = ((hi as u128) << 64 | (lo as u128)) as i128;
    write_line(is_err, &val.to_string());
}

/// Prints an unsigned 128-bit integer supplied as `(lo, hi)` `u64` halves followed by a
/// newline to stdout (`is_err == 0`) or stderr (`is_err != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_u128(is_err: u8, lo: u64, hi: u64) {
    let val = (hi as u128) << 64 | (lo as u128);
    write_line(is_err, &val.to_string());
}

/// Prints a 32-bit IEEE-754 float followed by a newline to stdout (`is_err == 0`) or
/// stderr (`is_err != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_f32(is_err: u8, val: f32) {
    write_line(is_err, &val.to_string());
}

/// Prints a 64-bit IEEE-754 float followed by a newline to stdout (`is_err == 0`) or
/// stderr (`is_err != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_f64(is_err: u8, val: f64) {
    write_line(is_err, &val.to_string());
}

/// Prints `"true"` (`val != 0`) or `"false"` (`val == 0`) followed by a newline to
/// stdout (`is_err == 0`) or stderr (`is_err != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_bool(is_err: u8, val: u8) {
    write_line(is_err, if val != 0 { "true" } else { "false" });
}

/// Prints a Unicode scalar value followed by a newline to stdout (`is_err == 0`) or
/// stderr (`is_err != 0`), substituting `U+FFFD` for invalid scalar codes.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_char(is_err: u8, code: u32) {
    let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
    write_line(is_err, &ch.to_string());
}

/// Prints the unit literal `"()"` followed by a newline to stdout (`is_err == 0`) or
/// stderr (`is_err != 0`).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_unit(is_err: u8) {
    write_line(is_err, "()");
}

// -----------------------------------------------------------------------------
// 128-bit arithmetic helpers (passed via `(lo, hi)` + out-pointers for MSVC C-ABI safety)
// -----------------------------------------------------------------------------

/// Combines low and high 64-bit halves into a single 128-bit unsigned value.
fn join_u128(lo: u64, hi: u64) -> u128 {
    ((hi as u128) << 64) | (lo as u128)
}

/// Splits a 128-bit unsigned value into `(lo, hi)` 64-bit halves.
fn split_u128(v: u128) -> (u64, u64) {
    (v as u64, (v >> 64) as u64)
}

/// Performs a 128-bit binary arithmetic operation and writes the `(lo, hi)` result to
/// `*out_lo` and `*out_hi`.
///
/// # Arguments
/// * `op` - Operation selector: `0` = add, `1` = sub, `2` = mul, `3` = div, `4` = rem.
/// * `signed` - `0` for unsigned `u128` semantics, non-zero for signed `i128` semantics.
/// * `checked` - When non-zero, add/sub/mul trap on overflow; when `0`, they wrap.
///   Division and remainder **always** trap on division by zero and signed
///   `i128::MIN / -1` or `i128::MIN % -1` regardless of `checked`.
/// * `lhs_lo`, `lhs_hi` - Low and high 64-bit halves of the left operand.
/// * `rhs_lo`, `rhs_hi` - Low and high 64-bit halves of the right operand.
/// * `out_lo`, `out_hi` - Out-pointers receiving the low and high 64-bit result halves.
///
/// # Panics
/// Terminates with exit code `101` on arithmetic overflow, division/remainder by zero,
/// or an unrecognized `op` code.
///
/// # Safety
/// `out_lo` and `out_hi` must be valid, writable, non-null pointers (they may alias).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_int128_binop(
    op: u8,
    signed: u8,
    checked: u8,
    lhs_lo: u64,
    lhs_hi: u64,
    rhs_lo: u64,
    rhs_hi: u64,
    out_lo: *mut u64,
    out_hi: *mut u64,
) {
    let a_u = join_u128(lhs_lo, lhs_hi);
    let b_u = join_u128(rhs_lo, rhs_hi);
    let res_u: u128 = if signed != 0 {
        let a = a_u as i128;
        let b = b_u as i128;
        let r = match op {
            0 => {
                if checked != 0 {
                    a.checked_add(b).unwrap_or_else(|| bf_rt_trap_overflow())
                } else {
                    a.wrapping_add(b)
                }
            }
            1 => {
                if checked != 0 {
                    a.checked_sub(b).unwrap_or_else(|| bf_rt_trap_overflow())
                } else {
                    a.wrapping_sub(b)
                }
            }
            2 => {
                if checked != 0 {
                    a.checked_mul(b).unwrap_or_else(|| bf_rt_trap_overflow())
                } else {
                    a.wrapping_mul(b)
                }
            }
            3 => {
                if b == 0 {
                    bf_rt_trap_div_zero();
                }
                if a == i128::MIN && b == -1 {
                    bf_rt_trap_overflow();
                }
                a.wrapping_div(b)
            }
            4 => {
                if b == 0 {
                    bf_rt_trap_div_zero();
                }
                if a == i128::MIN && b == -1 {
                    bf_rt_trap_overflow();
                }
                a.wrapping_rem(b)
            }
            _ => panic_str("invalid 128-bit op"),
        };
        r as u128
    } else {
        match op {
            0 => {
                if checked != 0 {
                    a_u.checked_add(b_u)
                        .unwrap_or_else(|| bf_rt_trap_overflow())
                } else {
                    a_u.wrapping_add(b_u)
                }
            }
            1 => {
                if checked != 0 {
                    a_u.checked_sub(b_u)
                        .unwrap_or_else(|| bf_rt_trap_overflow())
                } else {
                    a_u.wrapping_sub(b_u)
                }
            }
            2 => {
                if checked != 0 {
                    a_u.checked_mul(b_u)
                        .unwrap_or_else(|| bf_rt_trap_overflow())
                } else {
                    a_u.wrapping_mul(b_u)
                }
            }
            3 => {
                if b_u == 0 {
                    bf_rt_trap_div_zero();
                }
                a_u / b_u
            }
            4 => {
                if b_u == 0 {
                    bf_rt_trap_div_zero();
                }
                a_u % b_u
            }
            _ => panic_str("invalid 128-bit op"),
        }
    };
    let (r_lo, r_hi) = split_u128(res_u);
    unsafe {
        *out_lo = r_lo;
        *out_hi = r_hi;
    }
}

/// Checked narrowing conversion from `f64` (also used for widened `f32`) to any signed
/// or unsigned integer type.
///
/// Truncates `val` toward zero before checking bounds so fractional values just outside
/// `[MIN, MAX]` (such as `-0.9` for unsigned types or `127.9` for `i8`) succeed after
/// truncation, while `NaN`, infinities, and out-of-range magnitudes fail cleanly.
///
/// # Arguments
/// * `val` - Source floating-point value.
/// * `target_bits` - Destination integer width (`8`, `16`, `32`, `64`, or `128`).
/// * `target_signed` - `0` for unsigned target, non-zero for signed target.
/// * `out_lo`, `out_hi` - Out-pointers receiving the two's-complement result (or `0` on
///   non-finite / out-of-range failure).
///
/// # Returns
/// `1` on `#Ok` (with the converted integer written to `out_lo`/`out_hi`), or `0` on
/// `#Overflow` (including unsupported `target_bits`, in which case the out-pointers are
/// left untouched).
///
/// # Safety
/// `out_lo` and `out_hi` must be valid, writable, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_try_f64_to_int(
    val: f64,
    target_bits: u8,
    target_signed: u8,
    out_lo: *mut u64,
    out_hi: *mut u64,
) -> u8 {
    if !val.is_finite() {
        unsafe {
            *out_lo = 0;
            *out_hi = 0;
        }
        return 0;
    }
    let trunc = val.trunc();
    // Exact upper bounds in f64 (strict `< upper_excl`, inclusive `>= lower_incl`) to avoid
    // IEEE-754 rounding issues at 2^63 / 2^64 / 2^127 / 2^128.
    let ok = if target_signed != 0 {
        let lower = match target_bits {
            8 => -128.0_f64,
            16 => -32768.0_f64,
            32 => -2147483648.0_f64,
            64 => -9223372036854775808.0_f64,    // exact -2^63
            128 => -(2.0_f64.powi(127)),          // exact -2^127
            _ => return 0,
        };
        let upper_excl = match target_bits {
            8 => 128.0_f64,
            16 => 32768.0_f64,
            32 => 2147483648.0_f64,
            64 => 9223372036854775808.0_f64, // exact +2^63
            128 => 2.0_f64.powi(127),        // exact +2^127
            _ => return 0,
        };
        trunc >= lower && trunc < upper_excl
    } else {
        let upper_excl = match target_bits {
            8 => 256.0_f64,
            16 => 65536.0_f64,
            32 => 4294967296.0_f64,
            64 => 18446744073709551616.0_f64, // exact 2^64
            128 => 2.0_f64.powi(128),         // exact 2^128
            _ => return 0,
        };
        trunc >= 0.0 && trunc < upper_excl
    };

    if !ok {
        unsafe {
            *out_lo = 0;
            *out_hi = 0;
        }
        return 0;
    }

    let raw: u128 = if target_signed != 0 {
        (trunc as i128) as u128
    } else {
        trunc as u128
    };
    let (lo, hi) = split_u128(raw);
    unsafe {
        *out_lo = lo;
        *out_hi = hi;
    }
    1
}

/// Truncating/saturating conversion from `f64` to a 128-bit integer (`signed`: `0` for
/// `u128`, non-zero for `i128`), matching Rust's `as` semantics (`NaN` maps to `0`, and
/// out-of-range values saturate to the target bounds).
///
/// # Arguments
/// * `val` - Source `f64` value.
/// * `signed` - `0` for `u128`, non-zero for `i128`.
/// * `out_lo`, `out_hi` - Out-pointers receiving the low and high 64-bit result halves.
///
/// # Safety
/// `out_lo` and `out_hi` must be valid, writable, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_f64_to_int128(
    val: f64,
    signed: u8,
    out_lo: *mut u64,
    out_hi: *mut u64,
) {
    let raw: u128 = if signed != 0 {
        (val as i128) as u128
    } else {
        val as u128
    };
    let (lo, hi) = split_u128(raw);
    unsafe {
        *out_lo = lo;
        *out_hi = hi;
    }
}

/// Converts a 128-bit integer supplied as `(lo, hi)` (`signed`: `0` for `u128`, non-zero
/// for `i128`) to `f64` using standard IEEE-754 round-to-nearest-even rounding.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_int128_to_f64(lo: u64, hi: u64, signed: u8) -> f64 {
    let u = join_u128(lo, hi);
    if signed != 0 {
        (u as i128) as f64
    } else {
        u as f64
    }
}

/// Converts a 128-bit integer supplied as `(lo, hi)` (`signed`: `0` for `u128`, non-zero
/// for `i128`) to `f32` using standard IEEE-754 round-to-nearest-even rounding.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_int128_to_f32(lo: u64, hi: u64, signed: u8) -> f32 {
    let u = join_u128(lo, hi);
    if signed != 0 {
        (u as i128) as f32
    } else {
        u as f32
    }
}

/// Checked conversion between any two integer types, with the source value sign- or
/// zero-extended to 128 bits as `(src_lo, src_hi)`.
///
/// # Arguments
/// * `src_lo`, `src_hi` - Low and high 64-bit halves of the extended source integer.
/// * `src_signed` - `0` if the source is unsigned, non-zero if signed.
/// * `dst_bits` - Destination integer width (`8`, `16`, `32`, `64`, or `128`).
/// * `dst_signed` - `0` if the destination is unsigned, non-zero if signed.
/// * `out_lo`, `out_hi` - Out-pointers receiving the two's-complement result on `#Ok`,
///   or `0` on `#Overflow`.
///
/// # Returns
/// `1` on `#Ok` (value fits in the destination range), or `0` on `#Overflow` (including
/// unsupported `dst_bits`, in which case the out-pointers are left untouched).
///
/// # Safety
/// `out_lo` and `out_hi` must be valid, writable, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_try_int_to_int(
    src_lo: u64,
    src_hi: u64,
    src_signed: u8,
    dst_bits: u8,
    dst_signed: u8,
    out_lo: *mut u64,
    out_hi: *mut u64,
) -> u8 {
    let raw = join_u128(src_lo, src_hi);
    let ok = match (src_signed != 0, dst_signed != 0) {
        (true, true) => {
            let v = raw as i128;
            let (min, max) = match dst_bits {
                8 => (i8::MIN as i128, i8::MAX as i128),
                16 => (i16::MIN as i128, i16::MAX as i128),
                32 => (i32::MIN as i128, i32::MAX as i128),
                64 => (i64::MIN as i128, i64::MAX as i128),
                128 => (i128::MIN, i128::MAX),
                _ => return 0,
            };
            v >= min && v <= max
        }
        (true, false) => {
            let v = raw as i128;
            if v < 0 {
                false
            } else {
                let u = v as u128;
                let max = match dst_bits {
                    8 => u8::MAX as u128,
                    16 => u16::MAX as u128,
                    32 => u32::MAX as u128,
                    64 => u64::MAX as u128,
                    128 => u128::MAX,
                    _ => return 0,
                };
                u <= max
            }
        }
        (false, true) => {
            let max = match dst_bits {
                8 => i8::MAX as u128,
                16 => i16::MAX as u128,
                32 => i32::MAX as u128,
                64 => i64::MAX as u128,
                128 => i128::MAX as u128,
                _ => return 0,
            };
            raw <= max
        }
        (false, false) => {
            let max = match dst_bits {
                8 => u8::MAX as u128,
                16 => u16::MAX as u128,
                32 => u32::MAX as u128,
                64 => u64::MAX as u128,
                128 => u128::MAX,
                _ => return 0,
            };
            raw <= max
        }
    };

    if ok {
        let (lo, hi) = split_u128(raw);
        unsafe {
            *out_lo = lo;
            *out_hi = hi;
        }
        1
    } else {
        unsafe {
            *out_lo = 0;
            *out_hi = 0;
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Serialize RC-stats tests since `STAT_*` counters are process-global.
    static STATS_LOCK: Mutex<()> = Mutex::new(());

    /// Verifies that `-0.0`/`+0.0` and distinct `NaN` payloads hash identically while
    /// distinct integers hash differently under the seeded SipHash-1-3 key.
    #[test]
    fn float_hash_canonicalization_and_siphash() {
        bf_rt_init();
        assert_eq!(bf_rt_hash_f64(0.0), bf_rt_hash_f64(-0.0));
        assert_eq!(bf_rt_hash_f32(0.0), bf_rt_hash_f32(-0.0));
        let nan1 = f64::from_bits(0x7ff8_0000_0000_0001);
        let nan2 = f64::from_bits(0x7ff8_0000_0000_1234);
        assert_eq!(bf_rt_hash_f64(nan1), bf_rt_hash_f64(nan2));
        assert_ne!(bf_rt_hash_u64(1), bf_rt_hash_u64(2));
    }

    /// Verifies zero-copy `Bytes` sub-slicing, CoW cloning on shared mutation, in-place
    /// mutation once uniquely owned again, and zero leaked allocations.
    #[test]
    fn bytes_cow_subslice_and_in_place_truncate() {
        let _guard = STATS_LOCK.lock().unwrap();
        bf_rt_init();
        let before = take_raw_snapshot();
        unsafe {
            let mut b = BfBytes {
                buf: empty_buf_ptr(),
                offset: 0,
                len: 0,
            };
            bf_rt_bytes_with_capacity(16, &mut b);
            bf_rt_bytes_write_u32_be(&mut b, 0xDEAD_BEEF);
            bf_rt_bytes_push(&mut b, 0x42);
            assert_eq!(b.len, 5);
            let mut v = 0u32;
            assert_eq!(bf_rt_bytes_read_u32_be(&b, 0, &mut v), 1);
            assert_eq!(v, 0xDEAD_BEEF);

            // Sub-slice shares backing buffer (zero copy).
            let mut sub = BfBytes {
                buf: empty_buf_ptr(),
                offset: 0,
                len: 0,
            };
            assert_eq!(bf_rt_bytes_slice(&b, 1, 1, 1, 4, 0, &mut sub), 1);
            assert_eq!(sub.len, 3);
            assert_eq!(sub.buf, b.buf);
            assert_eq!((*b.buf).header, 2);

            // Mutating `sub` CoW-clones without affecting `b`.
            bf_rt_bytes_set(&mut sub, 0, 0x99);
            assert_ne!(sub.buf, b.buf);
            assert_eq!(bf_rt_bytes_index(&b, 1), 0xAD);
            assert_eq!(bf_rt_bytes_index(&sub, 0), 0x99);

            // `b` is now unique again (`header == 1`); truncate & push stay in-place!
            assert_eq!((*b.buf).header, 1);
            let orig_ptr = b.buf;
            bf_rt_bytes_truncate(&mut b, 2);
            bf_rt_bytes_push(&mut b, 0x77);
            assert_eq!(b.buf, orig_ptr);
            assert_eq!(b.len, 3);
            assert_eq!(bf_rt_bytes_index(&b, 2), 0x77);

            bf_rt_str_drop(b.buf);
            bf_rt_str_drop(sub.buf);
        }
        let delta = diff_snapshots(before, take_raw_snapshot());
        assert_eq!(delta.allocs, delta.frees);
        assert_eq!(delta.live_bytes, 0);
    }

    /// Verifies `Vec[Str]` CoW duplication isolates mutations across aliases and frees
    /// every nested string allocation with zero leaks.
    #[test]
    fn vec_cow_nested_strings_and_zero_leaks() {
        let _guard = STATS_LOCK.lock().unwrap();
        bf_rt_init();
        let before = take_raw_snapshot();
        unsafe {
            let ops = &OPS_STR as *const TypeOps;
            let mut v = bf_rt_vec_with_capacity(4, ops);
            for i in 0..10 {
                let s = alloc_str_from_rust(&format!("item-{i}"));
                v = bf_rt_vec_push(v, (&s as *const *mut BfBufHeader) as *const u8, ops);
            }
            assert_eq!(bf_rt_vec_len(v), 10);

            // Alias `v` -> mutating `v2` triggers CoW clone while `v` stays intact.
            bf_rt_rc_dup(v as *mut BfHeader);
            let mut v2 = v;
            let extra = alloc_str_from_rust("cow-item");
            v2 = bf_rt_vec_push(v2, (&extra as *const *mut BfBufHeader) as *const u8, ops);
            assert_eq!(bf_rt_vec_len(v), 10);
            assert_eq!(bf_rt_vec_len(v2), 11);

            bf_rt_vec_drop(v, ops);
            bf_rt_vec_drop(v2, ops);
        }
        let delta = diff_snapshots(before, take_raw_snapshot());
        assert_eq!(delta.allocs, delta.frees);
        assert_eq!(delta.live_bytes, 0);
    }

    /// Verifies `Map[Str, i64]` insertion, aliased CoW removal, and balanced RC teardown
    /// with zero leaked allocations.
    #[test]
    fn map_insert_remove_cow_and_zero_leaks() {
        let _guard = STATS_LOCK.lock().unwrap();
        bf_rt_init();
        let before = take_raw_snapshot();
        unsafe {
            let k_ops = &OPS_STR as *const TypeOps;
            let v_ops = OPS_I64 as *const TypeOps;
            let mut m = bf_rt_map_new();
            for i in 0..32i64 {
                let k = alloc_str_from_rust(&format!("key_{i}"));
                m = bf_rt_map_insert(
                    m,
                    (&k as *const *mut BfBufHeader) as *const u8,
                    (&i as *const i64) as *const u8,
                    k_ops,
                    v_ops,
                );
            }
            assert_eq!(bf_rt_map_len(m), 32);

            // Alias and remove half the keys on `m2`.
            bf_rt_rc_dup(m as *mut BfHeader);
            let mut m2 = m;
            for i in 0..16i64 {
                let k = alloc_str_from_rust(&format!("key_{i}"));
                let mut out_v = 0i64;
                let removed = bf_rt_map_remove(
                    &mut m2,
                    (&k as *const *mut BfBufHeader) as *const u8,
                    (&mut out_v as *mut i64) as *mut u8,
                    k_ops,
                    v_ops,
                );
                assert_eq!(removed, 1);
                assert_eq!(out_v, i);
                bf_rt_str_drop(k);
            }
            assert_eq!(bf_rt_map_len(m), 32);
            assert_eq!(bf_rt_map_len(m2), 16);

            bf_rt_map_drop(m, k_ops, v_ops);
            bf_rt_map_drop(m2, k_ops, v_ops);
        }
        let delta = diff_snapshots(before, take_raw_snapshot());
        assert_eq!(delta.allocs, delta.frees);
        assert_eq!(delta.live_bytes, 0);
    }

    /// Verifies that Perceus FBIP `drop_reuse` + `alloc_reuse` on a unique `RawVal[i64]`
    /// reuses the same heap address with zero extra allocations and records one reuse event.
    #[test]
    fn rawval_fbip_reuse_zero_extra_allocs() {
        let _guard = STATS_LOCK.lock().unwrap();
        bf_rt_init();
        let ops = OPS_I64 as *const TypeOps;
        let before = take_raw_snapshot();
        unsafe {
            let v1 = 10i64;
            let cell = bf_rt_rawval_alloc((&v1 as *const i64) as *const u8, ops);
            let mid = take_raw_snapshot();
            let tok = bf_rt_rawval_drop_reuse(cell, ops);
            assert!(!tok.is_null());
            let v2 = 99i64;
            let cell2 = bf_rt_rawval_alloc_reuse(tok, (&v2 as *const i64) as *const u8, ops);
            assert_eq!(cell2, cell);
            let after_reuse = diff_snapshots(mid, take_raw_snapshot());
            assert_eq!(after_reuse.allocs, 0);
            assert_eq!(after_reuse.fbip_reuses, 1);

            let mut out = 0i64;
            bf_rt_rawval_into_inner(cell2, (&mut out as *mut i64) as *mut u8, ops);
            assert_eq!(out, 99);
        }
        let delta = diff_snapshots(before, take_raw_snapshot());
        assert_eq!(delta.allocs, delta.frees);
        assert_eq!(delta.live_bytes, 0);
    }
}
