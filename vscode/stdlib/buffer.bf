//! Growable byte buffer (`Buffer`) written in pure Blowfish on top of `Vec[u8]`.
//!
//! Replaces the legacy built-in `Bytes` type with a pure Blowfish `opaque type Buffer` backed by
//! `std::vec::Vec[u8]`. Provides byte-level mutation, slicing, searching, binary endian readers
//! and writers, UTF-8 conversion helpers, and `Array[u8]` / `Vec[u8]` interoperability.

use std::vec::{Vec, VecIter}

/// Growable, Perceus-CoW byte buffer built directly on top of `Vec[u8]`.
pub opaque type Buffer = {
    data: Vec[u8],
}

// ---------------------------------------------------------------------------
// Associated Constructors
// ---------------------------------------------------------------------------

/// Creates a new empty `Buffer` without allocating on the heap.
pub fn Buffer.new() -> Buffer {
    Buffer {
        data: Vec.new[u8](),
    }
}

/// Creates an empty `Buffer` with backing capacity for at least `cap` bytes.
pub fn Buffer.with_capacity(cap: usize) -> Buffer {
    Buffer {
        data: Vec.with_capacity[u8](cap),
    }
}

/// Creates a `Buffer` by copying all bytes from an `Array[u8]`.
pub fn from_array(arr: Array[u8]) -> Buffer {
    Buffer {
        data: Vec.from(arr),
    }
}

/// Creates a `Buffer` from an `Array[u8]`.
pub fn Buffer.from(arr: Array[u8]) -> Buffer {
    from_array(arr)
}

/// Wraps an existing `Vec[u8]` into a `Buffer` without copying.
pub fn Buffer.from_vec(v: Vec[u8]) -> Buffer {
    Buffer { data: v }
}

/// Creates a `Buffer` containing the UTF-8 byte sequence of `s`.
pub fn Buffer.from_str(s: Str) -> Buffer {
    from_array(s.as_bytes())
}

// ---------------------------------------------------------------------------
// Capacity & Sizing
// ---------------------------------------------------------------------------

/// Returns the number of bytes in the buffer.
pub fn len(self: Buffer) -> usize {
    self.data.len()
}

/// Returns `true` if the buffer contains zero bytes.
pub fn is_empty(self: Buffer) -> Bool {
    self.data.is_empty()
}

/// Returns the allocated byte capacity of the underlying `Vec[u8]`.
pub fn capacity(self: Buffer) -> usize {
    self.data.capacity()
}

/// Shorthand alias for `capacity(self)`.
pub fn cap(self: Buffer) -> usize {
    self.data.capacity()
}

/// Reserves capacity for at least `additional` more bytes.
pub fn reserve(mut self: Buffer, additional: usize) {
    self.data.reserve(additional)
}

/// Reserves the exact minimum capacity needed for `additional` more bytes.
pub fn reserve_exact(mut self: Buffer, additional: usize) {
    self.data.reserve_exact(additional)
}

/// Shrinks capacity to match `self.len()`.
pub fn shrink_to_fit(mut self: Buffer) {
    self.data.shrink_to_fit()
}

/// Clears all bytes while preserving allocated capacity.
pub fn clear(mut self: Buffer) {
    self.data.clear()
}

/// Truncates the buffer to `new_len` bytes (no-op if `new_len >= len`).
pub fn truncate(mut self: Buffer, new_len: usize) {
    self.data.truncate(new_len)
}

/// Resizes the buffer to `new_len` bytes, filling new trailing slots with `fill`.
pub fn resize(mut self: Buffer, new_len: usize, fill: u8) {
    self.data.resize(new_len, fill)
}

// ---------------------------------------------------------------------------
// Access, Slicing & Searching
// ---------------------------------------------------------------------------

/// Returns the byte at `idx`, or `null` if out of bounds.
pub fn get(self: Buffer, idx: usize) -> u8? {
    self.data.get(idx)
}

/// Returns `#Ok(byte)` if `idx < len`, or `#OutOfBounds` otherwise.
pub fn try_get(self: Buffer, idx: usize) -> [#Ok(u8) | #OutOfBounds] {
    self.data.try_get(idx)
}

/// Returns the first byte, or `null` if empty.
pub fn first(self: Buffer) -> u8? {
    self.data.first()
}

/// Returns the last byte, or `null` if empty.
pub fn last(self: Buffer) -> u8? {
    self.data.last()
}

/// Returns a sub-buffer copy for `start..end`, or `#OutOfBounds` if `start > end` or `end > len`.
pub fn slice(self: Buffer, start: usize, end: usize) -> [#Ok(Buffer) | #OutOfBounds] {
    if start > end or end > self.data.len() {
        return #OutOfBounds
    }
    #Ok(Buffer {
        data: self.data.slice(start, end),
    })
}

/// Splits the buffer at `at`, keeping `0..at` in `self` and returning `at..len`.
pub fn split_off(mut self: Buffer, at: usize) -> Buffer {
    Buffer {
        data: self.data.split_off(at),
    }
}

/// Returns `true` if `self` begins with all bytes of `prefix`.
pub fn starts_with(self: Buffer, prefix: Buffer) -> Bool {
    self.data.starts_with(prefix.data)
}

/// Returns `true` if `self` ends with all bytes of `suffix`.
pub fn ends_with(self: Buffer, suffix: Buffer) -> Bool {
    self.data.ends_with(suffix.data)
}

/// Returns the first index of `byte` in `self`, or `null` if not found.
pub fn find_byte(self: Buffer, byte: u8) -> usize? {
    let n = self.data.len()
    let mut i: usize = 0
    while i < n {
        if self.data[i] == byte {
            return i
        }
        i = i + 1
    }
    null
}

// ---------------------------------------------------------------------------
// Mutation & Appending
// ---------------------------------------------------------------------------

/// Appends a single byte to the back of the buffer.
pub fn push(mut self: Buffer, byte: u8) {
    self.data.push(byte)
}

/// Removes and returns the last byte, or `null` if empty.
pub fn pop(mut self: Buffer) -> u8? {
    self.data.pop()
}

/// Appends all bytes from `other` onto `self`.
pub fn append(mut self: Buffer, other: Buffer) {
    self.data.extend_from_vec(other.data)
}

/// Appends all bytes from an `Array[u8]` onto `self`.
pub fn extend_from_array(mut self: Buffer, arr: Array[u8]) {
    self.data.extend_from_array(arr)
}

/// Appends all bytes from a `Vec[u8]` onto `self`.
pub fn extend_from_vec(mut self: Buffer, v: Vec[u8]) {
    self.data.extend_from_vec(v)
}

/// Appends the UTF-8 bytes of `s` onto `self`.
pub fn push_str(mut self: Buffer, s: Str) {
    self.data.reserve(s.byte_len())
    for b in s.bytes() {
        self.data.push(b)
    }
}

// ---------------------------------------------------------------------------
// Binary Endian Readers & Writers
// ---------------------------------------------------------------------------

/// Reads a big-endian `u16` starting at `offset`.
pub fn read_u16_be(self: Buffer, offset: usize) -> [#Ok(u16) | #OutOfBounds] {
    if self.data.len() < 2 or offset > self.data.len() - 2 {
        return #OutOfBounds
    }
    let b0: u16 = self.data[offset]
    let b1: u16 = self.data[offset + 1]
    #Ok(bit_or(shl(b0, 8), b1))
}

/// Reads a little-endian `u16` starting at `offset`.
pub fn read_u16_le(self: Buffer, offset: usize) -> [#Ok(u16) | #OutOfBounds] {
    if self.data.len() < 2 or offset > self.data.len() - 2 {
        return #OutOfBounds
    }
    let b0: u16 = self.data[offset]
    let b1: u16 = self.data[offset + 1]
    #Ok(bit_or(b0, shl(b1, 8)))
}

/// Reads a big-endian `u32` starting at `offset`.
pub fn read_u32_be(self: Buffer, offset: usize) -> [#Ok(u32) | #OutOfBounds] {
    if self.data.len() < 4 or offset > self.data.len() - 4 {
        return #OutOfBounds
    }
    let b0: u32 = self.data[offset]
    let b1: u32 = self.data[offset + 1]
    let b2: u32 = self.data[offset + 2]
    let b3: u32 = self.data[offset + 3]
    let hi = bit_or(shl(b0, 24), shl(b1, 16))
    let lo = bit_or(shl(b2, 8), b3)
    #Ok(bit_or(hi, lo))
}

/// Reads a little-endian `u32` starting at `offset`.
pub fn read_u32_le(self: Buffer, offset: usize) -> [#Ok(u32) | #OutOfBounds] {
    if self.data.len() < 4 or offset > self.data.len() - 4 {
        return #OutOfBounds
    }
    let b0: u32 = self.data[offset]
    let b1: u32 = self.data[offset + 1]
    let b2: u32 = self.data[offset + 2]
    let b3: u32 = self.data[offset + 3]
    let lo = bit_or(b0, shl(b1, 8))
    let hi = bit_or(shl(b2, 16), shl(b3, 24))
    #Ok(bit_or(lo, hi))
}

/// Reads a big-endian `u64` starting at `offset`.
pub fn read_u64_be(self: Buffer, offset: usize) -> [#Ok(u64) | #OutOfBounds] {
    if self.data.len() < 8 or offset > self.data.len() - 8 {
        return #OutOfBounds
    }
    let mut acc: u64 = 0
    let mut i: usize = 0
    while i < 8 {
        let byte: u64 = self.data[offset + i]
        acc = bit_or(shl(acc, 8), byte)
        i = i + 1
    }
    #Ok(acc)
}

/// Reads a little-endian `u64` starting at `offset`.
pub fn read_u64_le(self: Buffer, offset: usize) -> [#Ok(u64) | #OutOfBounds] {
    if self.data.len() < 8 or offset > self.data.len() - 8 {
        return #OutOfBounds
    }
    let mut acc: u64 = 0
    let mut i: usize = 8
    while i > 0 {
        i = i - 1
        let byte: u64 = self.data[offset + i]
        acc = bit_or(shl(acc, 8), byte)
    }
    #Ok(acc)
}

/// Appends a big-endian `u16` (2 bytes).
pub fn write_u16_be(mut self: Buffer, val: u16) {
    self.data.reserve(2)
    self.data.push(shr(val, 8).trunc_to_u8())
    self.data.push(val.trunc_to_u8())
}

/// Appends a little-endian `u16` (2 bytes).
pub fn write_u16_le(mut self: Buffer, val: u16) {
    self.data.reserve(2)
    self.data.push(val.trunc_to_u8())
    self.data.push(shr(val, 8).trunc_to_u8())
}

/// Appends a big-endian `u32` (4 bytes).
pub fn write_u32_be(mut self: Buffer, val: u32) {
    self.data.reserve(4)
    self.data.push(shr(val, 24).trunc_to_u8())
    self.data.push(shr(val, 16).trunc_to_u8())
    self.data.push(shr(val, 8).trunc_to_u8())
    self.data.push(val.trunc_to_u8())
}

/// Appends a little-endian `u32` (4 bytes).
pub fn write_u32_le(mut self: Buffer, val: u32) {
    self.data.reserve(4)
    self.data.push(val.trunc_to_u8())
    self.data.push(shr(val, 8).trunc_to_u8())
    self.data.push(shr(val, 16).trunc_to_u8())
    self.data.push(shr(val, 24).trunc_to_u8())
}

/// Appends a big-endian `u64` (8 bytes).
pub fn write_u64_be(mut self: Buffer, val: u64) {
    self.data.reserve(8)
    self.data.push(shr(val, 56).trunc_to_u8())
    self.data.push(shr(val, 48).trunc_to_u8())
    self.data.push(shr(val, 40).trunc_to_u8())
    self.data.push(shr(val, 32).trunc_to_u8())
    self.data.push(shr(val, 24).trunc_to_u8())
    self.data.push(shr(val, 16).trunc_to_u8())
    self.data.push(shr(val, 8).trunc_to_u8())
    self.data.push(val.trunc_to_u8())
}

/// Appends a little-endian `u64` (8 bytes).
pub fn write_u64_le(mut self: Buffer, val: u64) {
    self.data.reserve(8)
    self.data.push(val.trunc_to_u8())
    self.data.push(shr(val, 8).trunc_to_u8())
    self.data.push(shr(val, 16).trunc_to_u8())
    self.data.push(shr(val, 24).trunc_to_u8())
    self.data.push(shr(val, 32).trunc_to_u8())
    self.data.push(shr(val, 40).trunc_to_u8())
    self.data.push(shr(val, 48).trunc_to_u8())
    self.data.push(shr(val, 56).trunc_to_u8())
}

// ---------------------------------------------------------------------------
// Conversions, Iteration & Combinators
// ---------------------------------------------------------------------------

/// Copies the buffer's bytes into a compact `Array[u8]`.
pub fn to_array(self: Buffer) -> Array[u8] {
    self.data.to_array()
}

/// Extracts the underlying `Vec[u8]`.
pub fn to_vec(self: Buffer) -> Vec[u8] {
    self.data
}

/// Validates and decodes the buffer's bytes as a UTF-8 `Str`.
pub fn to_str_utf8(self: Buffer) -> [#Ok(Str) | #InvalidUtf8(usize)] {
    Str.from_utf8(self.to_array())
}

/// Returns a snapshot byte iterator over `self`.
pub fn iter(self: Buffer) -> VecIter[u8] {
    self.data.iter()
}

/// Maps every byte through `f`, returning a `Vec[U]`.
pub effect fn map[U, e](self: Buffer, f: effect<e> fn(u8) -> U) -> Vec[U] {
    self.data.map(f)
}

/// Filters bytes matching `pred`, returning a new `Buffer`.
pub effect fn filter[e](self: Buffer, pred: effect<e> fn(u8) -> Bool) -> Buffer {
    Buffer {
        data: self.data.filter(pred),
    }
}

/// Folds every byte into an accumulator starting from `init`.
pub effect fn fold[A, e](self: Buffer, init: A, f: effect<e> fn(A, u8) -> A) -> A {
    self.data.fold(init, f)
}

// ---------------------------------------------------------------------------
// Standard Prelude Interface Implementations
// ---------------------------------------------------------------------------

impl Index[usize] for Buffer {
    type Output = u8

    fn index(self, idx: usize) -> u8 {
        self.data[idx]
    }
}

impl IndexMut[usize] for Buffer {
    fn index_set(mut self, idx: usize, val: u8) {
        self.data[idx] = val
    }

    effect fn index_modify[R, e](mut self, idx: usize, f: effect<e> fn(mut u8) -> R) -> R {
        self.data.index_modify(idx, f)
    }
}

impl Eq for Buffer {
    fn eq(self, other: Buffer) -> Bool {
        self.data == other.data
    }
}

impl Ord for Buffer {
    fn cmp(self, other: Buffer) -> [#Less | #Equal | #Greater] {
        self.data.cmp(other.data)
    }
}

impl Display for Buffer {
    fn to_str(self) -> Str {
        "Buffer" + self.data.to_str()
    }
}

impl Hashable for Buffer {
    fn hash(self) -> u64 {
        self.data.hash()
    }
}

impl From[Array[u8]] for Buffer {
    fn from(src: Array[u8]) -> Buffer {
        from_array(src)
    }
}

impl From[Vec[u8]] for Buffer {
    fn from(src: Vec[u8]) -> Buffer {
        Buffer { data: src }
    }
}

impl From[Str] for Buffer {
    fn from(src: Str) -> Buffer {
        Buffer.from_str(src)
    }
}
