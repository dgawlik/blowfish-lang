# Using codecs

A codec converts a Blowfish value into a representation you can store or send, then reads that representation back into a typed value. **Encode** when sending data. **Decode** when receiving it. Both sides need to agree on the format and the meaning of the fields.

If you just want to send JSON, start below. If you have your own file or device format, skip to [building a custom codec for one value](#build-a-custom-codec-for-one-value).

## Read and write JSON

Suppose a weather station sends UTF-8 bytes containing `{"name":"Oslo","degrees":7.5}`. Define the fields your application needs in a [record](records.md). The station sometimes includes a note, so give that field the [nullable](nullable.md) type `Str?`.

Save this file and run `bf run receive.bf`.

```blowfish receive.bf
use std::{io, json}

alias Reading = { name: Str, degrees: f64, note: Str? }

effect fn main() {
    let packet = b"{\"name\":\"Oslo\",\"degrees\":7.5}"
    match json.decode_bytes[Reading](packet) {
        #Ok(r) => {
            io.println("{r.name}: {r.degrees} degrees")
            io.println(r.note ?? "No note")
            io.println(json.encode(r))
        }
        #JsonError(message) => io.println(message)
    }
}
```

```text output
Oslo: 7.5 degrees
No note
{"degrees":7.5,"name":"Oslo","note":null}
```

`[Reading]` tells the decoder what to construct. On success, `r.degrees` is already an `f64`, so you can calculate with it immediately. On encoding, the compiler infers the type from `r`.

Notice that the output has a different key order and includes `"note":null`. Decoding and encoding preserve the typed data, but the original text may change. Keep the original bytes if you need an exact copy.

## Choose the right function

| What you have | What you need | Call |
| --- | --- | --- |
| JSON text in a `Str` | A typed reading | `json.decode[Reading](text)` |
| UTF-8 JSON in `Bytes` | A typed reading | `json.decode_bytes[Reading](packet)` |
| An existing `Json` tree | A typed reading | `json.from_value[Reading](tree)` |
| A reading | A `Json` tree | `json.to_value(reading)` |
| A reading | Compact text with error handling | `json.try_encode(reading)` |
| A reading known to fit JSON | Compact or indented text | `json.encode(reading)` or `json.encode_pretty(reading, 2)` |

The first five calls return either `#Ok(value)` or `#JsonError(message)`. The last two return a string directly and panic if conversion fails. Use `try_encode` when a calculation could produce infinity or an unsigned integer could exceed the signed 64-bit JSON integer range.

If you already have a tree from `json.parse`, pass it to `from_value` directly. This saves writing the tree to text and parsing it again.

## Handle invalid input

A document can be valid JSON and still contain a value your program cannot use. In this example the sender quoted a number. The helper uses [the question mark operator](errors.md) to return a decoding error to its caller. The caller decides what to display.

```blowfish sensor.bf
use std::{io, json}
use std::json::{CodecResult}

alias Sensor = { id: u8, name: Str }

fn normalize(text: Str) -> CodecResult[Str] {
    let sensor = json.decode[Sensor](text)?
    json.try_encode(sensor)
}

effect fn main() {
    let text = "\{\"id\":\"42\",\"name\":\"Oslo\"}"
    match normalize(text) {
        #Ok(clean) => io.println(clean)
        #JsonError(message) => io.println("Cannot read sensor: {message}")
    }
}
```

```text output
Cannot read sensor: id: expected integer
```

Try replacing the quoted `"42"` in the input with the number `42`. Then try `256`. The latter is an integer, but it does not fit in a `u8`.

When a sender changes its schema, remember these rules for `std::json`.

- Adding a key is safe for readers that ignore it. Unknown keys disappear when you encode the decoded record again.
- Removing a required key causes a decoding error. A missing nullable key and an explicit `null` both produce `null`.
- Field types enforce representation limits. Your application still needs to check business rules, such as whether a sensor ID is registered.

## Build a custom codec for one value

Imagine a device that sends one byte when you ask whether a light is on. It sends the letter `Y` for on and `N` for off. Your program uses a `Bool`. You need two rules to translate between them.

| In your program | What you send | What you get back when you decode it |
| --- | --- | --- |
| `true` | `b"Y"` | `true` |
| `false` | `b"N"` | `false` |

The `b` prefix means [bytes](text.md). Here `b"Y"` contains one byte. If the device sends `b"?"`, treating it as `false` would tell you the light is off when you actually have no idea. The decoder should report an error.

For a single switch, you could call `encode_bool` and `decode_bool` directly. The reason to make them part of a codec is **reuse**. Once Blowfish knows how your format stores a Boolean, it can use that rule for every Boolean field in a record. You only need to tell it how to combine the fields and how to separate them again.

Save this as `yes_no.bf` and run `bf run yes_no.bf`. Start by reading the two functions with `bool` in their names. Those are the rules for the device.

```blowfish yes_no.bf
use std::{io, meta}

alias Result[T] = [#Ok(T) | #FlagError(Str)]

fn to_value[T](value: T) -> Result[Bytes] { meta.dispatch[T](value, { bool: encode_bool }) }
fn from_value[T](data: Bytes) -> Result[T] { meta.dispatch[T](data, { bool: decode_bool }) }

fn encode_bool(value: Bool) -> Result[Bytes] {
    if value { #Ok(b"Y") } else { #Ok(b"N") }
}

fn decode_bool(data: Bytes) -> Result[Bool] {
    if data == b"Y" { return #Ok(true) }
    if data == b"N" { return #Ok(false) }
    #FlagError("expected Y or N")
}

effect fn main() {
    io.println(to_value(true))
    io.println(from_value[Bool](b"N"))
    match from_value[Bool](b"?") {
        #Ok(value) => io.println(value)
        #FlagError(message) => io.println("Cannot read flag: {message}")
    }
}
```

```text output
#Ok(b"Y")
#Ok(false)
Cannot read flag: expected Y or N
```

### Who calls encode_bool and decode_bool?

You call `to_value` and `from_value`. The table inside each `meta.dispatch` tells the compiler which function to call for each type. For example, `bool: encode_bool` means “when `T` is a Boolean, call `encode_bool`.” You choose the names. You could rename that function to `write_switch` and change the entry to `bool: write_switch`.

| Call in main | What the compiler knows | Helper it selects |
| --- | --- | --- |
| `to_value(true)` | The input is a `Bool` | `encode_bool(true)` |
| `from_value[Bool](b"N")` | You asked for a `Bool` | `decode_bool(b"N")` |
| `from_value[Bool](b"?")` | You still want a `Bool` | `decode_bool(b"?")`, which returns an error |

Read `T` as “the type my program works with.” In this example, `T` is `Bool`. The other type, `Bytes`, is what the device understands.

- When writing, the input to `to_value` tells the compiler that `T` is `Bool`. It selects the Boolean entry in the first table and passes it the switch setting.
- When reading, the input is always bytes. You tell `from_value` the type to build with `[Bool]`. The compiler selects the Boolean entry in the second table and passes it the bytes.

Try changing the last input from `b"?"` to `b"Y"`. The last line becomes `true`. Now try `to_value(42)`. That fails **at compile time** because neither an `i64` case nor an `otherwise` fallback is present in the first table. A bad byte is different. The program can decode Booleans, but that particular input fails **at runtime**.

Next, [extend this codec to a record](metadata.md#write-your-own-codec) and see exactly how two flags become `b"NY"`.

## Use a binary codec

A codec module can use `Bytes` directly. Download the example [framed.bf](examples/codecs/framed.bf) and save it beside `binary.bf`. The `framed` module is a teaching example supplied with this chapter. The compiler finds it through `use framed`.

```blowfish binary.bf
use std::io
use framed

alias Station = { code: u64, name: Str }

fn round_trip(station: Station) -> [#Ok(Station) | #FrameError(Str)] {
    let packet = framed.to_value(station)?
    framed.from_value[Station](packet)
}

effect fn main() {
    let station: Station = { code: 42, name: "Oslo" }
    match round_trip(station) {
        #Ok(copy) => io.println("{copy.code}: {copy.name}")
        #FrameError(message) => io.println(message)
    }
}
```

```text output
42: Oslo
```

Run `bf run binary.bf`. Here `to_value` produces a binary packet and `from_value` reads one. The error tag is now `#FrameError`. No JSON conversion is involved.

The [flag codec](metadata.md#write-your-own-codec) knew that each field took exactly one byte. Here a name can be any length. How does the reader know where it ends? The `framed` codec writes a small table of positions at the start of the packet. Each position counts bytes from the start of the packet.

| Byte range | What the writer puts there | What the reader learns |
| --- | --- | --- |
| 0–3 | The number `12` | Skip 12 bytes to reach the first field |
| 4–7 | The number `20` | The code ends just before byte 20 |
| 8–11 | The number `24` | The name ends just before byte 24 |
| 12–19 | The number `42` stored as a `u64` | The station code is 42 |
| 20–23 | The four UTF-8 bytes for `Oslo` | The station name is Oslo |

Try changing `Oslo` to `Rome`. The positions stay the same. Change it to `Paris` and only the last position changes, from 24 to 25.

This format supports the full `u64` range. Because the packet omits field names, both programs must agree on field order and types. Renaming a field can change its position. Test a new schema against packets written by the previous version before deploying it.

## Test a codec

Start with a round trip and compare the decoded value with the original. Also check a known input from another program so that matching mistakes in the encoder and decoder cannot hide each other. Include at least one invalid input and verify that the decoder rejects it.

Save this test beside `framed.bf` and run `bf test packet_test.bf --check-leaks`. The first four bytes give the header length, the next four give the end of the only field, and the final two spell `BF`.

```blowfish packet_test.bf
use std::testing
use framed

alias Label = { name: Str }

fn test_known_packet() {
    let packet = b"\x08\x00\x00\x00\x0A\x00\x00\x00BF"
    let label: Label = { name: "BF" }
    testing.assert_eq(framed.to_value(label)?, packet)?
    testing.assert_eq(framed.from_value[Label](packet)?, label)?
    #Ok(())
}

fn test_truncated_packet() {
    let short = b"\x08\x00\x00\x00\x0A\x00\x00\x00B"
    match framed.from_value[Label](short) {
        #FrameError(_) => #Ok(())
        #Ok(_) => testing.fail("accepted a truncated packet")
    }
}
```

For the JSON mapping of arrays, tuples and variants, see [how values are represented](metadata.md#how-values-are-represented). To add support for one opaque type to an existing codec, see [the Switch example](metadata.md#custom-nominal-conversions).
