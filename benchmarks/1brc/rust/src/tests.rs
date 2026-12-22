//! Unit tests for the Rust 1BRC streaming aggregator (`super`).
//!
//! Covers integer round-half-up arithmetic, arbitrary read-chunk boundary
//! splitting, Java UTF-16 station ordering, deterministic earliest-row error
//! reporting across reused worker threads, exact merging of unequal worker
//! partitions before rounding, and clean shutdown on mid-stream read errors.

use super::*;

/// Runs [`aggregate`] and [`Table::render`] on an in-memory UTF-8 slice.
///
/// # Arguments
/// - `input`: Complete UTF-8 input payload containing `station;temperature` rows.
/// - `size`: Read chunk size passed to [`aggregate`] (must be `> 0`).
/// - `threads`: Worker thread count (`0` for serial execution).
///
/// # Returns
/// The formatted `{station=min/mean/max, ...}` output string.
///
/// # Panics
/// Panics if aggregation fails or if any station name is invalid UTF-8.
fn output(input: &str, size: usize, threads: usize) -> String {
    aggregate(input.as_bytes(), size, threads)
        .unwrap()
        .render()
        .unwrap()
}

/// Verifies [`Stats::mean`] implements exact integer round-half-up semantics
/// (ties toward positive infinity) across positive, negative, and large totals.
#[test]
fn integer_rounding() {
    // Ties at +11.5 and -11.5 both round toward +infinity (12 and -11).
    // Non-tie negatives (-5/3 = -1.666..., -1/3 = -0.333...) round to nearest.
    // Billion-row totals check precision and overflow safety in i64 arithmetic.
    for (total, count, expected) in [
        (23, 2, 12),
        (-23, 2, -11),
        (-5, 3, -2),
        (-1, 3, 0),
        (999_000_000_000, 1_000_000_000, 999),
        (-999_000_000_000, 1_000_000_000, -999),
    ] {
        assert_eq!(
            Stats {
                low: -999,
                high: 999,
                total,
                count
            }
            .mean(),
            expected
        );
    }
}

/// Verifies identical output across every possible chunk split size (`1..=len`),
/// mixed line endings, maximum station name length, and Java UTF-16 sorting.
#[test]
fn every_split_and_java_order() {
    // U+1F642 (UTF-16 surrogate pair D83D DE42) sorts before U+E000 under Java's
    // String::compareTo, opposite of UTF-8 byte order (F0 9F 99 82 > EE 80 80).
    // Also exercises CRLF, LF, unterminated EOF, and `-0.0` normalizing to `0.0`.
    let input =
        "Z;-0.0\r\n\u{e000};9.9\nA;-99.9\nAA;0.1\nA;99.9\n\u{e000};10.0\n\u{1f642};1.2\nZ;-0.1";
    let expected = "{A=-99.9/0.0/99.9, AA=0.1/0.1/0.1, Z=-0.1/0.0/0.0, \u{1f642}=1.2/1.2/1.2, \u{e000}=9.9/10.0/10.0}";
    for threads in [0, 3] {
        assert_eq!(output("", 8, threads), "{}");
        for size in 1..=input.len() {
            assert_eq!(output(input, size, threads), expected);
        }
        // Exercise the maximum permitted 100-byte station name with CRLF split byte-by-byte.
        let name = "x".repeat(100);
        assert_eq!(
            output(&format!("{name};-99.9\r\n"), 1, threads),
            format!("{{{name}=-99.9/-99.9/-99.9}}")
        );
    }
}

/// Verifies that [`Error::InvalidRow`] always reports the earliest malformed row
/// regardless of thread count, worker reuse, chunk boundaries, or later errors.
#[test]
fn first_bad_row_survives_worker_reuse() {
    // `long` exceeds the 100-byte station name cap; `tail` exceeds the 107-byte
    // maximum unterminated record length enforced before waiting for EOF.
    let long = format!("{};1.0", "x".repeat(101));
    let tail = "x".repeat(108);
    for row in [
        "", ";1.0", "X;", "X;1", "X;-", "X;1.00", "X;+1.0", "X;100.0", "X;1.a", "missing", &long,
        &tail,
    ] {
        // Nine valid rows place `row` at 1-based line 10, followed by a second bad
        // line and an oversized tail to ensure FIFO reply draining preserves line 10.
        let input = format!("{}{row}\nbroken\n{tail}", "A;0.0\n".repeat(9));
        for threads in [0, 3] {
            for size in [1, 6, 17, 256] {
                assert!(matches!(
                    aggregate(input.as_bytes(), size, threads),
                    Err(Error::InvalidRow(10))
                ));
            }
        }
    }
}

/// Verifies that worker tables merge unrounded totals and counts across unequal
/// partitions so thread count and chunk size never perturb final rounded means.
#[test]
fn merge_unequal_counts_before_rounding() {
    // Exact means: A = 0.1/3 = 0.0333... (-> 0.0), B = -19.7/2 = -9.85 (-> -9.8
    // under round-half-up). Repeating a 5-row pattern a prime 127 times with
    // mismatched chunk sizes forces uneven splits across workers.
    let input = "A;0.0\nA;0.1\nA;0.0\nB;-9.9\nB;-9.8\n".repeat(127);
    for threads in [0, 1, 2, 3, 8, 12] {
        for size in [11, 64, 257, 8192] {
            assert_eq!(
                output(&input, size, threads),
                "{A=0.0/0.0/0.1, B=-9.9/-9.8/-9.8}"
            );
        }
    }
}

/// Verifies that an I/O error encountered while workers have blocks in flight
/// propagates [`Error::Read`] and shuts down worker threads without deadlocking.
#[test]
fn read_failure_with_workers_in_flight() {
    /// Reader stub that always fails with a synthetic I/O error.
    struct Broken;
    impl Read for Broken {
        /// Immediately returns an [`io::Error`] simulating a mid-stream read failure.
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("simulated failure"))
        }
    }
    // Reading in 6-byte chunks dispatches two complete rows before hitting `Broken`,
    // ensuring workers are active on bounded channels when `feed` aborts.
    let input = b"A;1.0\nB;2.0\n".as_slice().chain(Broken);
    assert!(matches!(aggregate(input, 6, 4), Err(Error::Read(_))));
}
