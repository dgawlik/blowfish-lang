//! Pure mathematical constants and numeric helpers.

/// Archimedes' constant (pi).
pub const PI: f64 = 3.141592653589793

/// The full circle constant (2 * pi).
pub const TAU: f64 = 6.283185307179586

/// Euler's number (e).
pub const E: f64 = 2.718281828459045

/// Square root of 2.
pub const SQRT2: f64 = 1.4142135623730951

/// Natural logarithm of 2.
pub const LN2: f64 = 0.6931471805599453

/// Absolute value of a signed 64-bit integer.
pub fn abs(x: Int) -> Int {
    if x < 0 { 0 - x } else { x }
}

/// Absolute value of a 64-bit floating-point number.
pub fn abs_f64(x: f64) -> f64 {
    if x < 0.0 { 0.0 - x } else { x }
}

/// Smaller of two integers.
pub fn min(a: Int, b: Int) -> Int {
    if a < b { a } else { b }
}

/// Larger of two integers.
pub fn max(a: Int, b: Int) -> Int {
    if a > b { a } else { b }
}

/// Restrict `x` to the inclusive range `[lo, hi]`.
pub fn clamp(x: Int, lo: Int, hi: Int) -> Int {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

/// Smaller of two 64-bit floats.
pub fn min_f64(a: f64, b: f64) -> f64 {
    if a < b { a } else { b }
}

/// Larger of two 64-bit floats.
pub fn max_f64(a: f64, b: f64) -> f64 {
    if a > b { a } else { b }
}

/// Restrict `x` to the inclusive range `[lo, hi]`.
pub fn clamp_f64(x: f64, lo: f64, hi: f64) -> f64 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

/// Return `-1` for negative numbers, `0` for zero, and `1` for positive numbers.
pub fn sign(x: Int) -> Int {
    if x < 0 {
        -1
    } else if x > 0 {
        1
    } else {
        0
    }
}

/// Greatest common divisor of two integers (always non-negative).
pub fn gcd(a: Int, b: Int) -> Int {
    let mut x = abs(a)
    let mut y = abs(b)
    while y != 0 {
        let r = x % y
        x = y
        y = r
    }
    x
}

/// Least common multiple of two integers (returns `0` if either input is `0`).
pub fn lcm(a: Int, b: Int) -> Int {
    if a == 0 or b == 0 {
        return 0
    }
    abs(a / gcd(a, b) * b)
}

/// Integer exponentiation `base ^ exp` using exponentiation by squaring.
pub fn pow(base: Int, exp: u32) -> Int {
    let mut result: Int = 1
    let mut b = base
    let mut e = exp
    while e > 0 {
        if (e % 2) == 1 {
            result = result * b
        }
        e = e / 2
        if e > 0 {
            b = b * b
        }
    }
    result
}

/// Return `true` when `x` is divisible by 2.
pub fn is_even(x: Int) -> Bool {
    (x % 2) == 0
}

/// Return `true` when `x` is not divisible by 2.
pub fn is_odd(x: Int) -> Bool {
    (x % 2) != 0
}
