//! End-to-end Sprint 1 core test: arithmetic, recursion, HM inference, widening,
//! bitwise intrinsics, loops, break values, continue, short-circuiting, and casts.
// @exit 0
// @stdout 10
// @stdout 0
// @stdout 144
// @stdout 28
// @stdout 25
// @stdout 77
// @stdout 42
// @stdout 42
// @stdout true
// @stdout 59900
// @stdout -128
// @stdout 2
// @stdout 255
// @stdout 99
// @stdout 42
// @stdout -999
// @stdout 1234567890123456789012345
// @stdout 15
// @stdout 255
// @stdout 85
// @stdout 32
// @stdout 8
// @stdout ❤
// @stdout L1
// @stdout L2
// @stdout L3
// @stdout 6

use std::io

fn clamp(x, lo, hi) {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

fn fib(n) {
    if n <= 1 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

fn find_first_multiple(start: Int, divisor: Int) -> Int {
    let mut cur = start
    loop {
        if cur % divisor == 0 {
            break cur
        }
        cur = cur + 1
    }
}

fn sum_odd_under(limit: Int) -> Int {
    let mut i = 0
    let mut sum = 0
    while i < limit {
        i = i + 1
        if i % 2 == 0 {
            continue
        }
        sum = sum + i
    }
    sum
}

/// Verifies `Never` divergence coerces cleanly into any expected branch type.
fn diverge_in_branch(flag: Bool) -> Int {
    if flag {
        return 77
    } else {
        42
    }
}

/// Verifies `Never` in a non-breaking loop inside a dead branch.
fn infinite_in_dead_branch(x: Int) -> Int {
    if x >= 0 {
        x * 2
    } else {
        loop {
        }
    }
}

/// Verifies strictly left-to-right argument evaluation order via observable io.println.
effect fn log_val(tag: Str, v: Int) -> Int {
    io.println(tag)
    v
}

effect fn add3(a: Int, b: Int, c: Int) -> Int {
    a + b + c
}

/// Verifies short-circuit `and`/`or` does NOT evaluate RHS (which would divide by zero!).
fn short_circuit_safe(d: Int) -> Bool {
    let a = d != 0 and (10 / d) > 2
    let b = d == 0 or (10 / d) > 2
    not a and b
}

effect fn main() {
    io.println(clamp(15, 0, 10))
    io.println(clamp(-5, 0, 10))
    io.println(fib(12))
    io.println(find_first_multiple(25, 7))
    io.println(sum_odd_under(10))
    io.println(diverge_in_branch(true))
    io.println(diverge_in_branch(false))
    io.println(infinite_in_dead_branch(21))
    io.println(short_circuit_safe(0))

    // Site-local widening & integer-first join
    let u: u16 = 60000
    let s: i16 = -100
    let joined: i64 = u + s
    io.println(joined)

    // Min signed literals & casts
    let min_i8: i8 = -128
    let widened_min: i64 = min_i8
    io.println(widened_min)

    let big: Int = 258
    io.println(big.trunc_to_u8())

    let ok_cast = match 255.try_to_u8() {
        #Ok(v) => v
        #Overflow => 0
    }
    io.println(ok_cast)

    let ov_cast = if let #Ok(v) = 256.try_to_u8() {
        v
    } else {
        99
    }
    io.println(ov_cast)

    // Float to int checked casts (including exact boundary check!)
    let f_ok = match 42.9.try_to_i32() {
        #Ok(v) => v
        #Overflow => -1
    }
    io.println(f_ok)

    let f_ov = match 9223372036854775808.0.try_to_i64() {
        #Ok(_) => 1
        #Overflow => -999
    }
    io.println(f_ov)

    // 128-bit arithmetic
    let big1: u128 = 1000000000000000000000000
    let big2: u128 = 234567890123456789012345
    io.println(big1 + big2)

    // Bitwise intrinsics
    io.println(bit_and(0xFF, 0x0F))
    io.println(bit_or(0xF0, 0x0F))
    io.println(bit_xor(0xFF, 0xAA))
    io.println(shl(1, 5))
    io.println(shr(64, 3))

    // Char & Unicode
    let heart: Char = '\u{2764}'
    io.println(heart)

    // Strict left-to-right evaluation order
    let sum = add3(log_val("L1", 1), log_val("L2", 2), log_val("L3", 3))
    io.println(sum)
}
