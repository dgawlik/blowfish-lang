//! Intra-process pure SipHash-1-3 hashing keyed with a per-process random 128-bit seed.
//!
//! This module implements the Blowfish runtime's hashing foundation as specified in
//! `LANGUAGE.md §3.1`, backing hash-based collections (`map_rt`), primitive and composite
//! `TypeOps` vtables (`type_ops`), string/byte hashing (`str_rt`, `bytes_rt`), and compiled
//! code via `extern "C"` entry points.
//!
//! # Guarantees & Design
//! - **Per-process randomization**: A 128-bit key derived from OS entropy is initialized
//!   once inside [`crate::bf_rt_init`] to provide intra-process HashDoS resistance. Hash
//!   outputs are intentionally **not** stable across processes and must not be persisted.
//! - **Equality-preserving float hashing**: [`canonical_f32_bits`] and
//!   [`canonical_f64_bits`] collapse `-0.0` to `+0.0` and all `NaN` payloads to a single
//!   canonical quiet `NaN`, ensuring `a == b => hash(a) == hash(b)` (and deterministic
//!   hashing for `NaN` keys).
//! - **Stable wire encoding for composites**: Multi-byte integer inputs are fed in
//!   little-endian byte order so streaming and one-shot hashing match consistently.
//!
//! # Key Components
//! - [`init_hash_seed`]: Seeds the process-wide SipHash-1-3 key from OS entropy.
//! - [`SipHash13`]: Streaming SipHash-1-3 hasher (Aumasson & Bernstein) supporting both
//!   the process key and explicit keys for deterministic testing.
//! - [`siphash_bytes`]: One-shot byte-slice helper structured to optimize away streaming
//!   tail checks during compilation.
//! - [`canonical_f32_bits`] / [`canonical_f64_bits`]: IEEE-754 canonicalization helpers.
//! - `bf_rt_hash_*`: C-ABI entry points for primitives, unit values, and hash combination.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// Low 64 bits of the process-wide SipHash-1-3 key.
///
/// Written once inside [`crate::bf_rt_init`]'s `std::sync::Once` guard; `Relaxed`
/// accesses are race-free because `Once` establishes the happens-before edge for every
/// caller that goes through [`process_key`].
static HASH_KEY0: AtomicU64 = AtomicU64::new(0);

/// High 64 bits of the process-wide SipHash-1-3 key.
///
/// Shares the same `std::sync::Once` synchronization contract as [`HASH_KEY0`].
static HASH_KEY1: AtomicU64 = AtomicU64::new(0);

/// Initializes the per-process random 128-bit SipHash-1-3 key from OS entropy.
///
/// Uses two independent [`RandomState`] instances and mixes distinct fixed constants
/// (`0x9e37_79b9_7f4a_7c15` and `0xbf58_476d_1ce4_e5b9`) to derive the two 64-bit key
/// halves stored in [`HASH_KEY0`] and [`HASH_KEY1`].
///
/// Runtime callers should normally invoke [`crate::bf_rt_init`] instead of calling this
/// directly so the key is generated exactly once per process. Re-invoking this function
/// after hashes have been computed would break lookup consistency in existing maps.
pub fn init_hash_seed() {
    let rs1 = RandomState::new();
    let rs2 = RandomState::new();
    // Mix distinct non-zero constants (golden-ratio / SplitMix64 constants) through
    // separate RandomState instances so k0 and k1 are derived independently.
    let mut h1 = rs1.build_hasher();
    h1.write_u64(0x9e37_79b9_7f4a_7c15);
    let k0 = h1.finish();
    let mut h2 = rs2.build_hasher();
    h2.write_u64(0xbf58_476d_1ce4_e5b9);
    let k1 = h2.finish();
    HASH_KEY0.store(k0, Ordering::Relaxed);
    HASH_KEY1.store(k1, Ordering::Relaxed);
}

/// Ensures the runtime hash key is initialized and returns `(k0, k1)`.
///
/// Calling [`crate::bf_rt_init`] guarantees the key has been populated before reading
/// the atomics, so `Ordering::Relaxed` is sufficient for both loads.
#[inline]
fn process_key() -> (u64, u64) {
    crate::bf_rt_init();
    (
        HASH_KEY0.load(Ordering::Relaxed),
        HASH_KEY1.load(Ordering::Relaxed),
    )
}

/// Streaming SipHash-1-3 hasher (Aumasson & Bernstein).
///
/// Uses `c = 1` compression round per 8-byte block and `d = 3` finalization rounds.
/// `Clone` is derived so callers can snapshot intermediate prefix states when hashing
/// families of values sharing a common header or type tag.
///
/// # Invariants
/// - `tail_len < 8` holds before and after every public method call.
/// - Unused upper bytes of `tail` at or above bit offset `tail_len * 8` are always zero.
/// - `total_len` accumulates input byte count with wrapping arithmetic; only its low
///   8 bits (`total_len & 0xff`) contribute to the SipHash padding block.
#[derive(Clone)]
pub struct SipHash13 {
    v0: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    /// Little-endian staging buffer for up to 7 trailing bytes not yet compressed.
    tail: u64,
    /// Number of valid low bytes currently stored in `tail` (`0..=7`).
    tail_len: usize,
    /// Total number of bytes absorbed so far (modulo `usize::MAX + 1`).
    total_len: usize,
}

impl SipHash13 {
    /// Creates a new hasher keyed with the per-process random seed.
    ///
    /// Lazily triggers [`crate::bf_rt_init`] if the runtime has not yet been initialized.
    pub fn new() -> Self {
        let (k0, k1) = process_key();
        Self::with_key(k0, k1)
    }

    /// Creates a new hasher initialized with an explicit 128-bit key `(k0, k1)`.
    ///
    /// Useful for deterministic tests or callers that manage their own key material.
    pub fn with_key(k0: u64, k1: u64) -> Self {
        // Standard SipHash initialization constants: ASCII bytes of
        // "somepseudorandomlygeneratedbytes" XORed with the 128-bit key halves.
        Self {
            v0: k0 ^ 0x736f_6d65_7073_6575,
            v1: k1 ^ 0x646f_7261_6e64_6f6d,
            v2: k0 ^ 0x6c79_6765_6e65_7261,
            v3: k1 ^ 0x7465_6462_7974_6573,
            tail: 0,
            tail_len: 0,
            total_len: 0,
        }
    }

    /// Executes a single SipHash ARX (Add-Rotate-XOR) mixing round on `(v0, v1, v2, v3)`.
    #[inline]
    fn sipround(&mut self) {
        self.v0 = self.v0.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(13);
        self.v1 ^= self.v0;
        self.v0 = self.v0.rotate_left(32);

        self.v2 = self.v2.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(16);
        self.v3 ^= self.v2;

        self.v0 = self.v0.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(21);
        self.v3 ^= self.v0;

        self.v2 = self.v2.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(17);
        self.v1 ^= self.v2;
        self.v2 = self.v2.rotate_left(32);
    }

    /// Absorbs one 64-bit little-endian message block `m` using `c = 1` round.
    #[inline]
    fn compress(&mut self, m: u64) {
        self.v3 ^= m;
        self.sipround(); // c = 1 compression round
        self.v0 ^= m;
    }

    /// Feeds an arbitrary byte slice into the streaming hasher state.
    ///
    /// Partial blocks are accumulated into `tail` in little-endian order until a full
    /// 8-byte word is available for compression. The output is independent of how the
    /// input stream is chunked across calls.
    #[inline]
    pub fn write(&mut self, mut bytes: &[u8]) {
        self.total_len = self.total_len.wrapping_add(bytes.len());

        // Top off any pending partial block first so the main loop processes aligned
        // 8-byte chunks directly from the caller's slice.
        if self.tail_len > 0 {
            let need = 8 - self.tail_len;
            if bytes.len() < need {
                for &b in bytes {
                    self.tail |= (b as u64) << (self.tail_len * 8);
                    self.tail_len += 1;
                }
                return;
            }
            for &b in &bytes[..need] {
                self.tail |= (b as u64) << (self.tail_len * 8);
                self.tail_len += 1;
            }
            let m = self.tail;
            self.tail = 0;
            self.tail_len = 0;
            self.compress(m);
            bytes = &bytes[need..];
        }

        while bytes.len() >= 8 {
            let m = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            self.compress(m);
            bytes = &bytes[8..];
        }

        for &b in bytes {
            self.tail |= (b as u64) << (self.tail_len * 8);
            self.tail_len += 1;
        }
    }

    /// Feeds a `u64` value encoded as 8 little-endian bytes.
    pub fn write_u64(&mut self, v: u64) {
        self.write(&v.to_le_bytes());
    }

    /// Feeds a single byte into the hasher state.
    pub fn write_u8(&mut self, v: u8) {
        self.write(&[v]);
    }

    /// Pads the final block, runs the `d = 3` finalization rounds, and returns the 64-bit hash.
    ///
    /// Consumes `self` by value so a finalized state cannot be accidentally reused.
    #[inline]
    pub fn finish(mut self) -> u64 {
        // Per SipHash spec, the final 64-bit block holds the trailing bytes in the low
        // positions and (total_len mod 256) in the most-significant byte.
        let b = ((self.total_len as u64 & 0xff) << 56) | self.tail;
        self.compress(b);
        // Domain-separation marker distinguishing finalization from block compression.
        self.v2 ^= 0xff;
        // d = 3 finalization rounds
        self.sipround();
        self.sipround();
        self.sipround();
        self.v0 ^ self.v1 ^ self.v2 ^ self.v3
    }
}

impl Default for SipHash13 {
    /// Equivalent to [`SipHash13::new`], keyed with the per-process random seed.
    fn default() -> Self {
        Self::new()
    }
}

/// Computes the per-process keyed SipHash-1-3 digest of a single contiguous byte slice.
///
/// Single-buffer hashing starts with an empty tail, allowing LLVM to inline and
/// specialize away the streaming tail-buffering logic on hot byte-key lookup paths.
#[inline]
pub fn siphash_bytes(bytes: &[u8]) -> u64 {
    let mut h = SipHash13::new();
    h.write(bytes);
    h.finish()
}

/// Canonicalizes an `f32` into IEEE-754 bits suitable for equality-consistent hashing.
///
/// Maps `-0.0` to `+0.0` (`0x0000_0000`) and all `NaN` values (quiet or signaling,
/// regardless of payload or sign bit) to the canonical quiet `NaN` `0x7fc0_0000`.
/// All other finite and infinite bit patterns are preserved verbatim.
#[inline]
pub fn canonical_f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0.0_f32.to_bits()
    } else if v.is_nan() {
        0x7fc0_0000
    } else {
        v.to_bits()
    }
}

/// Canonicalizes an `f64` into IEEE-754 bits suitable for equality-consistent hashing.
///
/// Maps `-0.0` to `+0.0` (`0x0000_0000_0000_0000`) and all `NaN` values (quiet or
/// signaling, regardless of payload or sign bit) to the canonical quiet `NaN`
/// `0x7ff8_0000_0000_0000`. All other finite and infinite bit patterns are preserved
/// verbatim.
#[inline]
pub fn canonical_f64_bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0_f64.to_bits()
    } else if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        v.to_bits()
    }
}

// -----------------------------------------------------------------------------
// C-ABI primitive hash entry points
// -----------------------------------------------------------------------------

/// Hashes a 64-bit unsigned integer (encoded little-endian) with the process SipHash-1-3 key.
///
/// Also used by `type_ops` for narrower signed and unsigned integer types after widening
/// to `u64` (zero-extended from their bit width so values hash distinctly per representation).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_u64(v: u64) -> u64 {
    siphash_bytes(&v.to_le_bytes())
}

/// Hashes a 128-bit integer supplied as `(lo, hi)` 64-bit halves in little-endian order.
///
/// Taking two `u64` parameters instead of `u128` avoids platform-specific C-ABI
/// alignment and register-passing differences across compilation targets.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_u128(lo: u64, hi: u64) -> u64 {
    let mut buf = [0u8; 16];
    buf[..8].copy_from_slice(&lo.to_le_bytes());
    buf[8..].copy_from_slice(&hi.to_le_bytes());
    siphash_bytes(&buf)
}

/// Hashes an `f32` value after IEEE-754 canonicalization via [`canonical_f32_bits`].
///
/// Ensures `-0.0` and `+0.0` produce identical hashes and all `NaN` payloads share a
/// single hash value.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_f32(v: f32) -> u64 {
    siphash_bytes(&canonical_f32_bits(v).to_le_bytes())
}

/// Hashes an `f64` value after IEEE-754 canonicalization via [`canonical_f64_bits`].
///
/// Ensures `-0.0` and `+0.0` produce identical hashes and all `NaN` payloads share a
/// single hash value.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_f64(v: f64) -> u64 {
    siphash_bytes(&canonical_f64_bits(v).to_le_bytes())
}

/// Returns the keyed SipHash-1-3 digest of the empty byte slice, used as the unit (`()`) hash.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_unit() -> u64 {
    siphash_bytes(&[])
}

/// Combines two 64-bit hash values in order using keyed SipHash-1-3.
///
/// Encodes `(h1, h2)` consecutively in little-endian order and hashes the 16-byte buffer.
/// Used for structural composite hashing (such as option/variant tags and map entries);
/// the operation is intentionally non-commutative so swapped fields yield distinct hashes.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_combine(h1: u64, h2: u64) -> u64 {
    let mut buf = [0u8; 16];
    buf[..8].copy_from_slice(&h1.to_le_bytes());
    buf[8..].copy_from_slice(&h2.to_le_bytes());
    siphash_bytes(&buf)
}
