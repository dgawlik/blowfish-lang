//! Intra-process pure SipHash-1-3 keyed with a per-process random seed initialized in `bf_rt_init`.
//!
//! Enforces `LANGUAGE.md §3.1`:
//! - Per-process random 128-bit key initialized once at `bf_rt_init`.
//! - IEEE-754 float canonicalization: `-0.0` -> `+0.0`, all `NaN` payloads -> canonical quiet NaN
//!   so `a == b => hash(a) == hash(b)`.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

static HASH_KEY0: AtomicU64 = AtomicU64::new(0);
static HASH_KEY1: AtomicU64 = AtomicU64::new(0);

/// Initializes the per-process random SipHash-1-3 key from OS entropy (via `RandomState`).
pub fn init_hash_seed() {
    let rs1 = RandomState::new();
    let rs2 = RandomState::new();
    let mut h1 = rs1.build_hasher();
    h1.write_u64(0x9e37_79b9_7f4a_7c15);
    let k0 = h1.finish();
    let mut h2 = rs2.build_hasher();
    h2.write_u64(0xbf58_476d_1ce4_e5b9);
    let k1 = h2.finish();
    HASH_KEY0.store(k0, Ordering::Relaxed);
    HASH_KEY1.store(k1, Ordering::Relaxed);
}

#[inline]
fn process_key() -> (u64, u64) {
    crate::bf_rt_init();
    (
        HASH_KEY0.load(Ordering::Relaxed),
        HASH_KEY1.load(Ordering::Relaxed),
    )
}

/// Streaming SipHash-1-3 implementation (Aumasson & Bernstein).
#[derive(Clone)]
pub struct SipHash13 {
    v0: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    tail: u64,
    tail_len: usize,
    total_len: usize,
}

impl SipHash13 {
    pub fn new() -> Self {
        let (k0, k1) = process_key();
        Self::with_key(k0, k1)
    }

    pub fn with_key(k0: u64, k1: u64) -> Self {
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

    #[inline]
    fn compress(&mut self, m: u64) {
        self.v3 ^= m;
        self.sipround(); // c = 1 compression round
        self.v0 ^= m;
    }

    #[inline]
    pub fn write(&mut self, mut bytes: &[u8]) {
        self.total_len = self.total_len.wrapping_add(bytes.len());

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

    pub fn write_u64(&mut self, v: u64) {
        self.write(&v.to_le_bytes());
    }

    pub fn write_u8(&mut self, v: u8) {
        self.write(&[v]);
    }

    #[inline]
    pub fn finish(mut self) -> u64 {
        let b = ((self.total_len as u64 & 0xff) << 56) | self.tail;
        self.compress(b);
        self.v2 ^= 0xff;
        // d = 3 finalization rounds
        self.sipround();
        self.sipround();
        self.sipround();
        self.v0 ^ self.v1 ^ self.v2 ^ self.v3
    }
}

impl Default for SipHash13 {
    fn default() -> Self {
        Self::new()
    }
}

// Single-buffer hashing starts with an empty tail. Let LLVM specialize
// away streaming state management in byte-key probes.
#[inline]
pub fn siphash_bytes(bytes: &[u8]) -> u64 {
    let mut h = SipHash13::new();
    h.write(bytes);
    h.finish()
}

/// Canonicalizes `f32` (`-0.0 -> +0.0`, all `NaN`s -> canonical quiet NaN `0x7fc0_0000`).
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

/// Canonicalizes `f64` (`-0.0 -> +0.0`, all `NaN`s -> canonical quiet NaN `0x7ff8_0000_0000_0000`).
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

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_u64(v: u64) -> u64 {
    siphash_bytes(&v.to_le_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_u128(lo: u64, hi: u64) -> u64 {
    let mut buf = [0u8; 16];
    buf[..8].copy_from_slice(&lo.to_le_bytes());
    buf[8..].copy_from_slice(&hi.to_le_bytes());
    siphash_bytes(&buf)
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_f32(v: f32) -> u64 {
    siphash_bytes(&canonical_f32_bits(v).to_le_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_f64(v: f64) -> u64 {
    siphash_bytes(&canonical_f64_bits(v).to_le_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_unit() -> u64 {
    siphash_bytes(&[])
}

/// Combines two hash values using SipHash-1-3 (used for structural composite hashing).
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_hash_combine(h1: u64, h2: u64) -> u64 {
    let mut buf = [0u8; 16];
    buf[..8].copy_from_slice(&h1.to_le_bytes());
    buf[8..].copy_from_slice(&h2.to_le_bytes());
    siphash_bytes(&buf)
}
