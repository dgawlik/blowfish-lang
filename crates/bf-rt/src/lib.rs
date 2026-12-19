//! Blowfish Runtime Support Library (`libbf_rt`) — Sprint 2 (`mimalloc`, Biased Perceus RC,
//! RC/Leak stats, SipHash-1-3, `Str`, `Bytes`, `Vec[T]`, `Map[K, V]`, `RawVal[T]`, `std::testing`).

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
pub static FFI_API: ffi_api::BfRtVtable = ffi_api::BfRtVtable {
    alloc_str: ffi_str,
    alloc_bytes: ffi_bytes,
    alloc_box: bf_rt_alloc_box,
    panic: bf_rt_panic,
};
unsafe extern "C" fn ffi_str(p: *const u8, n: usize) -> *mut u8 {
    unsafe { bf_alloc_str(p, n).cast() }
}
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

static INIT: Once = Once::new();

/// Process startup runtime bootstrap (RUNTIME.md §7.1): initializes `mimalloc` and per-process
/// random SipHash-1-3 seed.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_init() {
    INIT.call_once(|| {
        hash::init_hash_seed();
    });
}

/// Fail-fast process-wide panic exiting with standard code `101` (RUNTIME.md §7.2–§7.3).
///
/// # Safety
/// `ptr` must be valid for `len` UTF-8 bytes when `len > 0`.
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

pub(crate) fn panic_str(msg: &str) -> ! {
    let _ = writeln!(io::stderr(), "panic: {msg}");
    let _ = io::stderr().flush();
    let _ = io::stdout().flush();
    std::process::exit(101);
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_trap_overflow() -> ! {
    panic_str("integer arithmetic overflow")
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_trap_div_zero() -> ! {
    panic_str("integer division or remainder by zero")
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_trap_invalid_exit(code: i64) -> ! {
    panic_str(&format!(
        "InvalidExitCode: exit code {code} is outside allowed application range 0..=99"
    ))
}

/// `io.exit(code)`: exits with `0..=99`, otherwise traps with `InvalidExitCode` (exit `101`).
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

fn write_line(is_err: u8, s: &str) {
    if is_err != 0 {
        let _ = writeln!(io::stderr(), "{s}");
        let _ = io::stderr().flush();
    } else {
        let _ = writeln!(io::stdout(), "{s}");
        let _ = io::stdout().flush();
    }
}

/// # Safety
/// `ptr` must point to `len` valid UTF-8 bytes when `len > 0`.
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

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_i64(is_err: u8, val: i64) {
    write_line(is_err, &val.to_string());
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_u64(is_err: u8, val: u64) {
    write_line(is_err, &val.to_string());
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_i128(is_err: u8, lo: u64, hi: u64) {
    let val = ((hi as u128) << 64 | (lo as u128)) as i128;
    write_line(is_err, &val.to_string());
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_u128(is_err: u8, lo: u64, hi: u64) {
    let val = (hi as u128) << 64 | (lo as u128);
    write_line(is_err, &val.to_string());
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_f32(is_err: u8, val: f32) {
    write_line(is_err, &val.to_string());
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_f64(is_err: u8, val: f64) {
    write_line(is_err, &val.to_string());
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_bool(is_err: u8, val: u8) {
    write_line(is_err, if val != 0 { "true" } else { "false" });
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_char(is_err: u8, code: u32) {
    let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
    write_line(is_err, &ch.to_string());
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_print_unit(is_err: u8) {
    write_line(is_err, "()");
}

// -----------------------------------------------------------------------------
// 128-bit arithmetic helpers (passed via `(lo, hi)` + out-pointers for MSVC C-ABI safety)
// -----------------------------------------------------------------------------

fn join_u128(lo: u64, hi: u64) -> u128 {
    ((hi as u128) << 64) | (lo as u128)
}

fn split_u128(v: u128) -> (u64, u64) {
    (v as u64, (v >> 64) as u64)
}

/// Performs 128-bit arithmetic (`op`: 0=add, 1=sub, 2=mul, 3=div, 4=rem; `signed`: 0/1; `checked`: 0/1).
/// Writes result `(lo, hi)` into `*out_lo` / `*out_hi`. Traps with exit `101` on overflow/div-by-zero.
///
/// # Safety
/// `out_lo` and `out_hi` must be valid writable pointers.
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

/// Checked downcast from `f64` (also covers `f32` widened to `f64`) to any signed/unsigned integer
/// target (`target_bits`: 8/16/32/64/128, `target_signed`: 0/1).
/// Returns `1` on `#Ok` (writing two's-complement result into `out_lo`/`out_hi`) or `0` on `#Overflow`.
///
/// # Safety
/// `out_lo` and `out_hi` must be valid writable pointers.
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

/// Truncating/saturating conversion from `f64` to 128-bit integer (`signed`: 0/1).
///
/// # Safety
/// `out_lo` and `out_hi` must be valid writable pointers.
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

/// Converts a 128-bit integer `(lo, hi)` (`signed`: 0/1) to `f64`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_int128_to_f64(lo: u64, hi: u64, signed: u8) -> f64 {
    let u = join_u128(lo, hi);
    if signed != 0 {
        (u as i128) as f64
    } else {
        u as f64
    }
}

/// Converts a 128-bit integer `(lo, hi)` (`signed`: 0/1) to `f32`.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_int128_to_f32(lo: u64, hi: u64, signed: u8) -> f32 {
    let u = join_u128(lo, hi);
    if signed != 0 {
        (u as i128) as f32
    } else {
        u as f32
    }
}

/// Checked downcast between any two integers (passed as 128-bit extended `(lo, hi)` + `src_signed`).
/// Returns `1` on `#Ok` (writing result to `out_lo`/`out_hi`) or `0` on `#Overflow`.
///
/// # Safety
/// `out_lo` and `out_hi` must be valid writable pointers.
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
