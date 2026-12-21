//! Built-in types and operations. These declarations describe compiler intrinsics.

/// Convert a value to its display representation.
pub fn Any.to_str(self) -> Str
/// Stop execution with a diagnostic.
pub fn panic(message: Str) -> Never

/// Immutable UTF-8 string.
pub opaque type Str = {}
/// Number of Unicode scalar values. Scans the UTF-8 string.
pub fn Str.len(self) -> usize
/// Number of Unicode scalar values, equivalent to len().
pub fn Str.char_count(self) -> usize
/// True at a UTF-8 character boundary, including the end of the string.
pub fn Str.is_char_boundary(self, byte_offset: usize) -> Bool
/// Return Unicode lowercase text, including context-sensitive mappings.
pub fn Str.to_lowercase(self) -> Str
/// Return Unicode uppercase text. A single character may expand into several.
pub fn Str.to_uppercase(self) -> Str
/// Parse Int or Float. Failures return #InvalidInt or #InvalidFloat with the input.
pub fn Str.parse[T](self) -> [#Ok(T) | #InvalidInt(Str) | #InvalidFloat(Str)]
/// Number of UTF-8 bytes, available in constant time.
pub fn Str.byte_len(self) -> usize
/// Character at a zero-based scalar index, or null if out of bounds.
pub fn Str.get(self, index: usize) -> Char?
/// Select a range of Unicode scalars, returning #OutOfBounds on invalid bounds.
pub fn Str.slice(self, range) -> [#Ok(Str) | #OutOfBounds]
/// Visit each Unicode scalar in order.
pub fn Str.iter(self) -> Iterator[Char]
/// Visit each Unicode scalar in order, just like iter().
pub fn Str.chars(self) -> Iterator[Char]
/// Iterate over UTF-8 byte offsets paired with Unicode scalars.
pub fn Str.char_indices(self) -> Iterator[(usize, Char)]
/// Iterate over the UTF-8 encoding without copying it.
pub fn Str.bytes(self) -> Iterator[u8]
/// True if the string contains no bytes.
pub fn Str.is_empty(self) -> Bool
/// Validate and decode a byte view as UTF-8.
pub fn Str.from_utf8(bytes: Bytes) -> [#Ok(Str) | #InvalidUtf8(usize)]

/// Signed 64-bit integer.
pub opaque type Int = {}
/// Parse a decimal integer, returning the invalid input on failure.
pub fn Int.parse(text: Str) -> [#Ok(Int) | #InvalidInt(Str)]

/// A sliceable byte buffer with copy-on-write mutation.
pub opaque type Bytes = {}
/// Create an empty byte buffer.
pub fn Bytes.new() -> Bytes
/// Reserve storage for at least capacity bytes.
pub fn Bytes.with_capacity(capacity: usize) -> Bytes
/// Construct a byte view from a string, byte vector or byte array.
pub fn Bytes.from(value) -> Bytes
/// Number of bytes in this view.
pub fn Bytes.len(self) -> usize
/// True for a zero-length view.
pub fn Bytes.is_empty(self) -> Bool
/// Return null for an out-of-bounds index.
pub fn Bytes.get(self, index: usize) -> u8?
/// Create a shared view of the selected range without copying bytes.
pub fn Bytes.slice(self, range) -> [#Ok(Bytes) | #OutOfBounds]
/// Copy only the bytes visible in this view.
pub fn Bytes.compact(self) -> Bytes
/// Copy the visible bytes into an array, returning #LengthMismatch unless the length is exactly N.
pub fn Bytes.try_to_array[const N: usize](self) -> [#Ok([u8; N]) | #LengthMismatch]
/// Append one byte.
pub fn Bytes.push(mut self, byte: u8) -> Unit
/// Append the contents of another view.
pub fn Bytes.append(mut self, bytes: Bytes) -> Unit
/// Remove all bytes.
pub fn Bytes.clear(mut self) -> Unit
/// Shorten the buffer to at most length bytes.
pub fn Bytes.truncate(mut self, length: usize) -> Unit
/// Iterate over bytes in order.
pub fn Bytes.iter(self) -> Iterator[u8]
/// Read a big-endian u16 at a byte offset.
pub fn Bytes.read_u16_be(self, offset: usize) -> [#Ok(u16) | #OutOfBounds]
/// Append a big-endian u16.
pub fn Bytes.write_u16_be(mut self, value: u16) -> Unit
/// Read a little-endian u16 at a byte offset.
pub fn Bytes.read_u16_le(self, offset: usize) -> [#Ok(u16) | #OutOfBounds]
/// Append a little-endian u16.
pub fn Bytes.write_u16_le(mut self, value: u16) -> Unit
/// Read a big-endian u32 at a byte offset.
pub fn Bytes.read_u32_be(self, offset: usize) -> [#Ok(u32) | #OutOfBounds]
/// Append a big-endian u32.
pub fn Bytes.write_u32_be(mut self, value: u32) -> Unit
/// Read a little-endian u32 at a byte offset.
pub fn Bytes.read_u32_le(self, offset: usize) -> [#Ok(u32) | #OutOfBounds]
/// Append a little-endian u32.
pub fn Bytes.write_u32_le(mut self, value: u32) -> Unit
/// Read a big-endian u64 at a byte offset.
pub fn Bytes.read_u64_be(self, offset: usize) -> [#Ok(u64) | #OutOfBounds]
/// Append a big-endian u64.
pub fn Bytes.write_u64_be(mut self, value: u64) -> Unit
/// Read a little-endian u64 at a byte offset.
pub fn Bytes.read_u64_le(self, offset: usize) -> [#Ok(u64) | #OutOfBounds]
/// Append a little-endian u64.
pub fn Bytes.write_u64_le(mut self, value: u64) -> Unit
/// Read a big-endian f32 at a byte offset.
pub fn Bytes.read_f32_be(self, offset: usize) -> [#Ok(f32) | #OutOfBounds]
/// Read a little-endian f32 at a byte offset.
pub fn Bytes.read_f32_le(self, offset: usize) -> [#Ok(f32) | #OutOfBounds]
/// Read a big-endian f64 at a byte offset.
pub fn Bytes.read_f64_be(self, offset: usize) -> [#Ok(f64) | #OutOfBounds]
/// Read a little-endian f64 at a byte offset.
pub fn Bytes.read_f64_le(self, offset: usize) -> [#Ok(f64) | #OutOfBounds]

pub opaque type Bool = {}
/// One Unicode scalar value, written in single quotes.
pub opaque type Char = {}
/// Test the Unicode White_Space property.
pub fn Char.is_whitespace(self) -> Bool
pub opaque type Float = {}
/// Parse a finite double-precision number, rejecting invalid input and overflow.
pub fn Float.parse(text: Str) -> [#Ok(Float) | #InvalidFloat(Str)]
pub opaque type i8 = {}
pub opaque type i16 = {}
pub opaque type i32 = {}
pub opaque type i64 = {}
pub opaque type i128 = {}
pub opaque type isize = {}
pub opaque type u8 = {}
pub opaque type u16 = {}
pub opaque type u32 = {}
pub opaque type u64 = {}
pub opaque type u128 = {}
pub opaque type usize = {}
pub opaque type f32 = {}
pub opaque type f64 = {}
pub opaque type Unit = {}
pub opaque type Never = {}

pub opaque type Thread[Msg, Ret] = {}
/// Send a message to the worker.
pub effect fn Thread.send(self, message: Msg)
/// Ask a worker for a reply.
pub effect fn Thread.ask(self, make_message)
/// Wait for the worker and return its final value.
pub effect fn Thread.join(self) -> Ret
/// Close the worker mailbox.
pub effect fn Thread.close(self) -> Unit
pub opaque type Inbox[Msg] = {}
/// Wait for a message or mailbox closure.
pub effect fn Inbox.recv(self) -> [#Msg(Msg) | #Closed]
pub opaque type Reply[T] = {}
/// Send the response to a pending request.
pub effect fn Reply.send(self, value: T)
