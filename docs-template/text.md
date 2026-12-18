# Strings, interpolation and bytes

Use `Str` when a value must be valid UTF-8. Use `Bytes` when a file, socket or protocol may contain arbitrary data. Decoding is a place where a program can fail.

## Format a message

```blowfish message.bf
use std::io

effect fn main() {
    let city = "Zürich"
    let count = 2
    io.println("{city} has {count + 1} readings")
    io.println("UTF-8 length: {city.len()}")
    io.println("Literal braces: \{ok}")
}
```

```text output
Zürich has 3 readings
UTF-8 length: 7
Literal braces: {ok}
```

Braces inside quotes evaluate expressions. Escape a literal opening brace with a backslash. Leave the closing brace plain. Use `\n` for a newline, `\"` for a quote and `\\` for a backslash. Use `.to_str()` to obtain a display string separately.

`Zürich` has six letters, yet `len()` returns seven. The letter `ü` takes two UTF-8 bytes. A `Char` holds one Unicode scalar. A single displayed symbol may require several scalars.

## Read a binary header

This packet starts with a two-byte big-endian size. The next three bytes spell `sun`. Validate the size and encoding separately.

```blowfish packet.bf
use std::io

effect fn main() {
    let packet = b"\x00\x03sun"
    let size: usize = packet.read_u16_be(0)?
    let payload = packet.slice(2..(2 + size))?
    let text = Str.from_utf8(payload)?
    io.println(text)
    #Ok(())
}
```

```text output
sun
```

The first `?` returns early if there are fewer than two bytes. The next checks the requested range. The last checks UTF-8. [Effects and errors](errors.md) explains how `?` forwards the failing tag.

A half-open range `2..5` includes indexes 2, 3 and 4. `2..=4` selects the same bytes. `2..` takes the rest. A slice initially shares its backing buffer. Call `compact()` if a tiny retained name would otherwise keep a whole input block alive.

## Decide where to validate

- Use `Bytes.from(text)` to work with the UTF-8 encoding of a string.
- Use `data.get(i)` when an index might be missing. Direct `data[i]` traps outside the view.
- Use `let mut data = Bytes.new()` with `push` for one byte or `append` for another buffer. Mutating a shared view preserves its original contents for other readers.

**Try it.** Change the size byte to `\x04`. Then restore it and replace the first letter with `\xFF`. The two failures identify different defects in the packet.
