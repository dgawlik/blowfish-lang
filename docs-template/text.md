# Strings, interpolation and bytes

Use `Str` when a value must be valid UTF-8. Use `Bytes` when a file, socket or protocol may contain arbitrary data. Decoding is a place where a program can fail.

## Format a message

```blowfish message.bf
use std::io

effect fn main() {
    let city = "Zürich"
    let count = 2
    io.println("{city} has {count + 1} readings")
    io.println("{city.len()} characters, {city.byte_len()} UTF-8 bytes")
    io.println("Literal braces: \{ok}")
}
```

```text output
Zürich has 3 readings
6 characters, 7 UTF-8 bytes
Literal braces: {ok}
```

Braces inside quotes evaluate expressions. Escape a literal opening brace with a backslash. Leave the closing brace plain. Use `\n` for a newline, `\"` for a quote and `\\` for a backslash. Use `.to_str()` to obtain a display string separately.

## Work with individual characters

A `Str` is an immutable sequence of `Char` values stored as UTF-8. Write a character with single quotes, as in `'ü'`. Each `Char` holds one Unicode scalar. The letter `ü` takes two UTF-8 bytes. A displayed symbol can include multiple scalars, as when a letter is followed by a combining accent.

```blowfish characters.bf
use std::io

effect fn main() {
    let word = "aé日🙂"
    let second: Char = word[1]
    io.println(second)
    io.println(word.get(4) ?? '!')
    io.println(word.slice(1..3)?)
    for c in word { io.println(c) }
    #Ok(())
}
```

```text output
é
!
é日
a
é
日
🙂
```

Indexes start at zero. Use `word.get(i)` when the character might be missing. It returns `null` outside the string. Direct indexing panics in that case. The range `1..3` includes positions 1 and 2. Invalid slices return `#OutOfBounds`.

Use `for c in word` to scan once. The equivalent iterators `word.chars()` and `word.iter()` also work with `map`, `filter` and `fold`. Repeated indexing scans from the start for every character. A mutable binding lets you replace the whole string. For editable characters, collect them in a `Vec[Char]`.

**Migrating existing code.** Older versions counted bytes with `len()`. Use `byte_len()` for file sizes, network lengths and offsets into `Bytes.from(word)`. It reads the stored byte count in constant time. The new `len()` scans the string.

## Split, search and replace

Import functions from `std::str` to call them with dot syntax. You can also import the module with `use std::str` and write `str.split(text, ",")`. A pattern can be a `Char` or a `Str`. Matching is literal and case-sensitive.

```blowfish fields.bf
use std::io
use std::str::{split_once, split, trim, find, replace, join}

effect fn main() {
    let line = "city = Zürich, Oslo"
    let (key, value) = line.split_once('=') ?? ("", "")
    let cities = value.split(',').map(fn(city) { city.trim() })
    io.println(key.trim())
    io.println(cities.join(" / "))
    io.println(cities[0].find('r') ?? 99)
    io.println(cities[0].replace("ü", "ue"))
}
```

```text output
city
Zürich / Oslo
2
Zuerich
```

| Method from `std::str` | Result |
|---|---|
| `s.split(p)`, `s.rsplit(p)` | A `Vec[Str]` of fields, including empty ones. The second method scans from the right and returns the rightmost field first. |
| `s.split_once(p)` | A pair of strings before and after the first match, or `null`. |
| `s.split_whitespace()` | A `Vec[Str]` of nonempty words separated by Unicode whitespace. |
| `s.find(p)`, `s.rfind(p)` | The first or last zero-based character index, or `null`. |
| `s.matches(p)` | A `Vec[Str]` of non-overlapping matches in order. |
| `s.replace(p, text)`, `s.replacen(p, text, n)` | A new string with all matches or the first `n` matches replaced. |
| `s.trim()`, `s.trim_start()`, `s.trim_end()` | Remove Unicode whitespace from both ends, the start or the end. |
| `s.strip_prefix(p)`, `s.strip_suffix(p)` | Remove one matching prefix or suffix, or return `null` if absent. |
| `s.substring(start, end)` | Same checked result as `s.slice(start..end)`, excluding the end character. |

An empty pattern matches at every character boundary, including the start and end. For example, `"é🙂".replace("", "|")` returns `"|é|🙂|"`. When matches overlap, the scan direction matters. Splitting `"ababa"` on `"aba"` leaves `"ba"` on the right, while splitting from the right leaves `"ab"` on the left.

## Convert and inspect strings

The following methods are built in. Use `char_count()` as an explicit spelling of `len()`. Use `char_indices()` when you need the **byte offset** of each character, such as when selecting a range from `Bytes.from(s)`. The iterator from `s.bytes()` yields individual UTF-8 bytes.

```blowfish offsets.bf
use std::io

effect fn main() {
    let word = "aé日"
    for (offset, ch) in word.char_indices() {
        io.println("{offset} {ch}")
    }
    io.println(word.is_char_boundary(2))
    io.println("Straße".to_uppercase())
    let count = "12".parse[Int]()?
    let rate = "1.25".parse[Float]()?
    io.println("{count} at {rate}")
    #Ok(())
}
```

```text output
0 a
1 é
3 日
false
STRASSE
12 at 1.25
```

`is_char_boundary(i)` accepts zero and the byte length. It returns false for a byte inside a multibyte character or beyond the end. A `Char` also has `is_whitespace()`. Unicode `to_uppercase()` and `to_lowercase()` can change the number of characters.

`text.parse[Int]()` and `text.parse[Float]()` use the same parsers as `Int.parse(text)` and `Float.parse(text)`. On failure the respective tags are `#InvalidInt(text)` and `#InvalidFloat(text)`. The floating-point parser accepts finite values only.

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

## Convert a buffer to a fixed-size array

A `Bytes` view has a runtime length. An [array](collections.md) such as `[u8; 3]` has a length known at compile time. To pass a three-byte reading to an array function, check the exact length with `try_to_array[3]()`.

```blowfish header.bf
use std::io

effect fn main() {
    let packet = b"!sun?"
    let view = packet.slice(1..4)?
    let mut header: [u8; 3] = view.try_to_array[3]()?
    header[0] = 83
    let modified = header.to[Bytes]()
    io.println(Str.from_utf8(modified)?)
    io.println(Str.from_utf8(view)?)
    #Ok(())
}
```

```text output
Sun
sun
```

The first byte changes to uppercase S in the array. The original slice still reads `sun`. Both conversions copy only the visible bytes. You can also write `Bytes.from(header)` to convert the array back.

A short or long view gives `#LengthMismatch`. Here `?` forwards that error to the caller. To extract a prefix from a longer packet, slice it first. An empty view succeeds with `try_to_array[0]()`.

## Decide where to validate

- Use `Bytes.from(text)` to work with the UTF-8 encoding of a string.
- Use `data.get(i)` when an index might be missing. Direct `data[i]` traps outside the view.
- Use `let mut data = Bytes.new()` with `push` for one byte or `append` for another buffer. Mutating a shared view preserves its original contents for other readers.

**Try it.** Change the size byte to `\x04`. Then restore it and replace the first letter with `\xFF`. The two failures identify different defects in the packet.
