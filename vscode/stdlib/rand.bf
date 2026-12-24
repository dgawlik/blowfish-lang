//! Operating system cryptographic randomness.

/// Generate a random 64-bit unsigned integer.
pub effect fn u64() -> u64 {
    std::__os::rand_u64()
}

/// Generate `count` random bytes from the OS entropy source.
pub effect fn fill(count: usize) -> [#Ok(Array[u8]) | #IoError(Str)] {
    std::__os::rand_fill(count)
}

/// Generate `count` random bytes from the OS entropy source.
pub effect fn bytes(count: usize) -> [#Ok(Array[u8]) | #IoError(Str)] {
    fill(count)
}

/// Generate a uniformly random boolean.
pub effect fn bool() -> Bool {
    (u64() % 2) == 1
}

/// Generate a random integer in `[lo, hi)` (returns `lo` if `hi <= lo`).
pub effect fn range(lo: u64, hi: u64) -> u64 {
    if hi <= lo {
        return lo
    }
    let span = hi - lo
    lo + (u64() % span)
}
