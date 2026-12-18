//! Operating system randomness.
/// Generate a random 64-bit unsigned integer.
pub effect fn u64() -> u64
/// Generate count random bytes.
pub effect fn fill(count: usize) -> [#Ok(Bytes) | #IoError(Str)]
/// Generate count random bytes.
pub effect fn bytes(count: usize) -> [#Ok(Bytes) | #IoError(Str)]
