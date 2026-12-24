# Numbers, Strings and Byte Buffers

Blowfish's primitive types match Rust's scalar widths 1:1 while separating validated UTF-8 text (`Str`) from raw byte arrays (`Array[u8]`) and growable binary buffers (`Buffer`).

## Numeric Widths, Lossless Widening and Explicit Casts

Unannotated integer literals default to `Int` (`i64`) and float literals default to `Float` (`f64`). Full fixed-width types are `i8`, `i16`, `i32`, `i64`, `i128`, `isize`, `u8`, `u16`, `u32`, `u64`, `u128`, `usize`, `f32`, and `f64`. Lengths, capacities, and indexes use `usize`.

Blowfish implicitly widens **only when no precision or sign can be lost**:
- Signed: `i8 -> i16 -> i32 -> i64 -> i128`, and `i8`/`i16`/`i32 -> isize`.
- Unsigned: `u8 -> u16 -> u32 -> u64 -> u128`, and `u8`/`u16`/`u32 -> usize`.
- Unsigned to strictly wider signed: `u8 -> i16`, `u16 -> i32`, `u32 -> i64`, `u64 -> i128`.
- Float and exact integer-to-float: `f32 -> f64`; `i8`/`u8`/`i16`/`u16 -> f32`/`f64`; `i32`/`u32 -> f64`.

Narrowing or lossy conversions (such as `Int -> f64` or `Int -> u8`) are always explicit:
- **Checked integer casts (`try_to_<int>`):** return `[#Ok(Target) | #Overflow]` on any numeric source.
- **Truncating / lossy casts (`trunc_to_<num>`):** accept any integer or float target when precision loss or wraparound is deliberate.

```blowfish numbers.bf
use std::io

fn clamp_byte(n: Int) -> Str {
    match n.try_to_u8() {
        #Ok(b) => "byte {b}"
        #Overflow => "overflow ({n})"
    }
}

effect fn main() {
    let a: u16 = 40
    let b: i16 = -5
    let sum = a + b                  // Lossless join: i32
    let f: f32 = 1.5
    let wide: f64 = f + 2.25         // Lossless widening: f32 -> f64

    let parsed_int = Int.parse("120")?
    let parsed_flt = Float.parse("3.5")?
    let approx = parsed_int.trunc_to_f64() + parsed_flt

    io.println("sum={sum} wide={wide} approx={approx}")
    io.println(clamp_byte(200))
    io.println(clamp_byte(300))
    #Ok(())
}
```

```text output
sum=35 wide=3.75 approx=123.5
byte 200
overflow (300)
```

> **Overflow policy:** Integer arithmetic is checked (trapping with exit `101` on overflow) in `bf run` and debug `bf build`, and wrapping in `bf build --release`. Pass `--checked-overflow` or `--no-checked-overflow` to override either default.

## Strings, Unicode Scalars and `std::str`

`Str` is an immutable, Perceus-managed UTF-8 string. Double-quoted strings interpolate `{expr}` directly (escape a literal opening brace as `\{`) and support multiline text with `\r\n` normalized to `\n`.

- `s.len()` and `s.char_count()` count **Unicode scalar values** (`Char`).
- `s.byte_len()` returns the UTF-8 byte length in O(1).
- `s[i]` / `s.get(i)` index by zero-based scalar offset; `s.slice(lo..hi)` slices by scalar offsets.
- `for c in s`, `s.chars()`, `s.char_indices()`, and `s.bytes()` iterate linearly without quadratic indexing.
- `s.to_lowercase()`, `s.to_uppercase()`, `s.is_char_boundary(byte_off)`, `s.parse[Int]()`, `s.parse[Float]()`, and `c.is_whitespace()` are built in.
- `std::str` adds Unicode-aware search, splitting, trimming, replacement, and padding using the `Pattern` interface (implemented for both `Str` and `Char`).

```blowfish text.bf
use std::{io, str}

effect fn main() {
    let city = "Zürich"
    let first = city.get(1) ?? '?'
    let mid = city.slice(1..4)?

    io.println("{city}: scalars={city.len()} bytes={city.byte_len()} second={first} slice={mid}")
    io.println("upper={city.to_uppercase()} literal=\{ok}")

    let parts = str.split("a, b, c", ",")
    let mut cleaned = Vec.with_capacity[Str](parts.len())
    for p in parts {
        cleaned.push(str.trim(p))
    }
    io.println(str.join(cleaned, " | "))
    io.println("found_c={str.find(city, 'c') ?? 999} parsed={"42".parse[Int]()?}")
    #Ok(())
}
```

```text output
Zürich: scalars=6 bytes=7 second=ü slice=üri
upper=ZÜRICH literal={ok}
a | b | c
found_c=4 parsed=42
```

## `Array[u8]` Literals and Growable `Buffer`

Use `Array[u8]` for immutable/fixed-length binary payloads (files, sockets, HTTP bodies) and `Buffer` (`std::buffer::Buffer`, auto-imported in the prelude and built on `Vec[u8]`) for incremental binary encoding and decoding:
- `b"..."` creates an immortal `.rodata` `Array[u8]` with no interpolation and supports `\x00`–`\xFF`.
- `s.as_bytes()` yields a string's UTF-8 `Array[u8]`, and `Str.from_utf8(arr)` validates an `Array[u8]` back into a `Str`.
- `Buffer.new()` creates a zero-allocation empty buffer; `Buffer.with_capacity(n)` preallocates capacity; `Buffer.from(arr)` / `Buffer.from_str(s)` initialize from existing bytes or text.
- `buf.slice(start, end)` returns `[#Ok(Buffer) | #OutOfBounds]`; `arr.slice(range)` slices an `Array[u8]` over any range form (`lo..hi`, `lo..=hi`, `lo..`, `..hi`, `..=hi`, `..`) into a compact `Array[u8]`.
- Big- and little-endian integer readers (`read_u16_be/le`, `read_u32_be/le`, `read_u64_be/le`) return `[#Ok(T) | #OutOfBounds]`; writers (`write_u16_be/le`, `write_u32_be/le`, `write_u64_be/le`) append in place via FBIP when unique or copy-on-write when shared.
- `std::ascii` provides pure ASCII byte helpers (`lower`, `is_digit`, `is_hex_digit`, `is_letter`, `equal_ignore_case`, `find_byte`, `parse_uint`) operating on `Array[u8]`.

```blowfish bytes_demo.bf
use std::{ascii, io}

effect fn main() {
    let mut frame = Buffer.with_capacity(16)
    frame.write_u16_be(3)
    frame.extend_from_array(b"sun")
    frame.write_u32_le(0x01020304)

    let size: usize = frame.read_u16_be(0)?
    let payload = frame.slice(2, 2 + size)?
    let tag = frame.read_u32_le(5)?
    let text = payload.to_str_utf8()?

    let mut arr = payload.to_array()
    arr[0] = 83 // 'S' (FBIP in-place array write)
    let upper = Str.from_utf8(arr)?
    let num = ascii.parse_uint(b"ff", 16, 1000) ?? 0

    io.println("text={text} upper={upper} tag={tag} hex={num}")
    #Ok(())
}
```

```text output
text=sun upper=Sun tag=16909060 hex=255
```
