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
/// Return the UTF-8 bytes of the string as an Array[u8].
pub fn Str.as_bytes(self) -> Array[u8]
/// Iterate over the UTF-8 encoding without copying it.
pub fn Str.bytes(self) -> Iterator[u8]
/// True if the string contains no bytes.
pub fn Str.is_empty(self) -> Bool
/// Validate and decode a byte array as UTF-8.
pub fn Str.from_utf8(bytes: Array[u8]) -> [#Ok(Str) | #InvalidUtf8(usize)]

/// Signed 64-bit integer.
pub opaque type Int = {}
/// Parse a decimal integer, returning the invalid input on failure.
pub fn Int.parse(text: Str) -> [#Ok(Int) | #InvalidInt(Str)]

/// Runtime-sized, fixed-length Perceus-RC heap array with FBIP element updates.
pub opaque type Array[T] = {}
/// Return the zero-allocation empty array sentinel.
pub fn Array.empty[T]() -> Array[T]
/// Allocate a length-`len` array initialized with `fill`.
pub fn Array.new[T](len: usize, fill: T) -> Array[T]
/// Copy a fixed-size `[T; N]` array into a heap `Array[T]`.
pub fn Array.from[T, const N: usize](fixed: [T; N]) -> Array[T]
/// Number of elements in the array.
pub fn Array.len(self) -> usize
/// True for a zero-length array.
pub fn Array.is_empty(self) -> Bool
/// Return null for an out-of-bounds index.
pub fn Array.get(self, index: usize) -> T?
/// Distinguish an out-of-bounds index from a stored null.
pub fn Array.try_get(self, index: usize) -> [#Ok(T) | #OutOfBounds]
/// Copy the clamped sub-range into a fresh compact `Array[T]`.
pub fn Array.slice(self, range) -> Array[T]
/// Iterate over elements in order.
pub fn Array.iter(self) -> Iterator[T]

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
