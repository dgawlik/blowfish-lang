# Documentation and runtime metadata

Blowfish can preserve a declaration’s documentation and let a running program read it. This is useful for generated help, inspectors and tools that show field names.

## Attach a comment to the right thing

```blowfish describe.bf
//! Weather observations.
use std::{io, meta}

/// A reading from one station.
type Reading = {
    /// Temperature in tenths of a degree.
    value: Int
}

/// A named view of a reading.
alias Sample = Reading

/// Return the supplied reading unchanged.
fn keep(r: Reading) -> Reading { r }

effect fn main() {
    io.println(meta.module_info().doc ?? "no module docs")
    io.println(meta.doc(keep) ?? "no function docs")
    io.println(meta.info[Sample]().doc ?? "no alias docs")
    io.println(meta.field_info[Reading]("value")?.doc ?? "no field docs")
}
```

```text output
Weather observations.
Return the supplied reading unchanged.
A named view of a reading.
Temperature in tenths of a degree.
```

- `//!` at the top describes the module.
- `///` immediately before a declaration describes that item. It also works on fields and interface methods.
- `//` and `/* ... */` are source comments. An editor may display them as help. Use the documentation forms for persistent compiler metadata.

## Query a declaration or value

`meta.info[T]()` asks about a named type. `meta.info(value)` examines a value. A `Meta` record includes `name`, `module`, `type_name`, `kind` and a nullable `doc`. For `dyn` values, runtime metadata can identify the concrete implementation. Use `meta.name` or `meta.type_name` when you need only one string.

A transparent alias can carry its own documentation even though it has the same value type as its target. Ask by the alias name to read that specific description. `field_info` returns a nullable record because a field may be absent or hidden. The example uses `?.` and `??` so either a missing field or missing documentation yields a useful message.

## Ship with or without documentation

```powershell
bf run describe.bf
bf run describe.bf --strip-docs
```

The second run should print the four fallback messages. Keep essential validation and behavior independent of documentation strings. If you ship in-program help based on these strings, include them in the release build and test that build.

## Reflect on a structural record

For a first example of sending and receiving data, start with [using codecs](codecs.md).

`meta.field_count[T]()` gives you a `usize` constant. `meta.field_names[T]()` builds a `Vec[Str]` in the same canonical order the compiler uses for structural records. Both work inside generic functions once the compiler knows the concrete record type. They do not depend on documentation strings.

## Convert a record to JSON and back

Use `json.encode` when you know your values fit JSON. When reading a document, supply the target type to `json.decode` and handle either `#Ok(value)` or `#JsonError(message)`.

```blowfish typed-json.bf
use std::{io, json, meta}

alias Station = { name: Str, degrees: f64, note: Str? }

effect fn main() {
    let station: Station = { name: "Oslo", degrees: 7.5, note: null }
    io.println(meta.field_count[Station]())
    let text = json.encode(station)
    io.println(text)
    match json.decode[Station](text) {
        #Ok(s) => io.println(s.name)
        #JsonError(e) => io.println(e)
    }
}
```

```text output
3
{"degrees":7.5,"name":"Oslo","note":null}
Oslo
```

Changing the order of the input keys is fine. The decoder ignores unknown keys and treats a missing nullable field as `null`. It rejects missing required fields, wrong types and out-of-range numbers. For instance, a string in the `degrees` field produces `degrees: expected number`. Input with repeated keys keeps the last value, just like `json.parse`.

| Task | Function |
| --- | --- |
| Produce compact or indented text | `json.encode(value)`, `json.encode_pretty(value, 2)` |
| Return an error if encoding fails | `json.try_encode(value)` |
| Read text or UTF-8 bytes | `json.decode[T](text)`, `json.decode_bytes[T](bytes)` |
| Build a JSON tree directly | `json.to_json(value)` or the checked `json.to_value(value)` |
| Validate an existing tree | `json.from_json[T](tree)` or `json.from_value[T](tree)` |

The checked functions return `json.CodecResult[T]`, an alias for `[#Ok(T) | #JsonError(Str)]`. You can use `?` to propagate an error. The convenience functions `encode`, `encode_pretty` and `to_json` panic if conversion fails. Use checked conversion for untrusted values.

### How values are represented

- Strings and booleans keep their JSON types. Integer fields accept integer tokens that fit both `Int` and the target type. Floating-point fields accept finite numbers. `Float.parse` rounds the decimal input once to a finite double.
- Records become objects. Vectors, fixed arrays and tuples become arrays. Fixed arrays and tuples require the exact number of entries. `Bytes` uses integers from 0 through 255.
- Unit and absent nullable values both encode as JSON `null`. Avoid nullable unit when you need to distinguish those cases.
- A variant uses one key for the tag. `#Idle` becomes `{"Idle":null}`, `#Text("hi")` becomes `{"Text":"hi"}`, and `#Pair(1,2)` becomes `{"Pair":[1,2]}`.
- Transparent nominal records and variants use their underlying shape. Newtypes use the inner value. Implement `ToJson` and `FromJson` from `std::json` to choose a custom representation. Opaque types require an explicit implementation for each direction you use.
- Functions, handles, maps and other unsupported types produce a compile-time error. Use a record or a vector of key-value pairs to describe the data you want to send.

The compiler specializes the conversion for each type you use. Ordinary records carry no extra reflection data. Converting a record still has a cost because it builds a JSON tree and writing text creates an output buffer.

## Write your own codec

Suppose a device stores two settings, `archived` and `visible`. It expects one byte per setting, using the [same Y and N rules as the single-switch example](codecs.md#build-a-custom-codec-for-one-value).

| Byte position | Setting | Value in our example | Byte to send |
| --- | --- | --- | --- |
| 0 | `archived` | `false` | `N` |
| 1 | `visible` | `true` | `Y` |

The whole packet is `b"NY"`. It contains no field names. How does Blowfish know which letter belongs to which setting?

**The type tells the compiler which fields exist. Your codec decides how to store them.** Blowfish visits structural record fields in name order. Our format puts the bytes in that same order, so `archived` comes first even if you wrote `visible` first in the record literal.

### Follow one record through the encoder

Your application calls `to_value(flags)`. The compiler sees that `flags` has two Boolean fields. It generates the equivalent of these steps.

1. Read `flags.archived`. Calling `encode_bool(false)` gives `#Ok(b"N")`.
2. Read `flags.visible`. Calling `encode_bool(true)` gives `#Ok(b"Y")`.
3. Give `encode_record` the two pairs `("archived", b"N")` and `("visible", b"Y")`. It joins the bytes and returns `#Ok(b"NY")`.

Notice that `encode_record` receives **already encoded bytes**. It never has to decide what `true` means. That decision lives in just one place, `encode_bool`.

### Follow the bytes back through the decoder

Your application calls `from_value[Flags](b"NY")`. The `[Flags]` tells the compiler what to build.

1. `check_record` receives the packet and the expected field count, `2`. This format requires exactly two bytes.
2. `decode_field` gets the whole packet, the name `"archived"`, position `0` and `false` for “is this field nullable?” It takes the first byte, `b"N"`, and calls `from_value[Bool]` on it. That selects `decode_bool`, which returns `#Ok(false)`.
3. For `"visible"`, position `1` gives `b"Y"`. The same Boolean decoder returns `#Ok(true)`.
4. The compiler-generated code builds `{ archived: false, visible: true }` and returns it inside `#Ok`. If a step fails, the caller gets the error instead of a partial record.

Why does `decode_field` call `from_value` again? The first call asked for a whole `Flags` record. The inner call asks for just **one Boolean**. That is why the next function is `decode_bool`, and the process stops there.

### Run the complete example

Save this as `flags.bf` and run `bf run flags.bf`. It includes the earlier Boolean helpers so you can run it on its own. The three new functions are `encode_record`, `check_record` and `decode_field`.

```blowfish flags.bf
use std::{io, meta}

alias Flags = { archived: Bool, visible: Bool }
alias Result[T] = [#Ok(T) | #FlagError(Str)]

fn to_value[T](value: T) -> Result[Bytes] { meta.project[Bytes](value) }
fn from_value[T](data: Bytes) -> Result[T] { meta.construct[T](data) }

fn encode_bool(value: Bool) -> Result[Bytes] {
    if value { #Ok(b"Y") } else { #Ok(b"N") }
}

fn decode_bool(data: Bytes) -> Result[Bool] {
    if data == b"Y" { return #Ok(true) }
    if data == b"N" { return #Ok(false) }
    #FlagError("expected Y or N")
}

fn encode_record(fields: Vec[(Str, Bytes)]) -> Result[Bytes] {
    let mut out = Bytes.with_capacity(fields.len())
    for (_, data) in fields {
        if data.len() != 1 { return #FlagError("expected one byte per field") }
        out.append(data)
    }
    #Ok(out)
}

fn check_record(data: Bytes, count: usize) -> Result[()] {
    if data.len() == count { #Ok(()) } else { #FlagError("wrong length") }
}

fn decode_field[T](data: Bytes, key: Str, index: usize, optional: Bool) -> Result[T] {
    let _ = optional
    match data.slice(index..index + 1) {
        #Ok(part) => from_value[T](part)
        #OutOfBounds => #FlagError("missing {key}")
    }
}

effect fn main() {
    let flags: Flags = { visible: true, archived: false }
    io.println(to_value(flags))
    match from_value[Flags](b"NY") {
        #Ok(copy) => io.println("archived={copy.archived}, visible={copy.visible}")
        #FlagError(message) => io.println(message)
    }
    io.println(from_value[Flags](b"N"))
    io.println(from_value[Flags](b"N?"))
}
```

```text output
#Ok(b"NY")
archived=false, visible=true
#FlagError(wrong length)
#FlagError(expected Y or N)
```

The last two lines come from different checks. The one-byte packet `b"N"` fails in `check_record`. The two-byte packet `b"N?"` passes that check, then fails in `decode_bool` when it reaches the second byte.

Try changing the input to `from_value[Flags](b"YN")`. You should see `archived=true, visible=false`. Both packets are valid, so the decoder cannot detect a sender that silently swaps the field order. For a format like this, test a known packet whenever you add or rename fields.

### Reuse the codec in another file

Move the codec into its own module. For this example, keep `Flags` and `main` in the application and put the helpers, `use std::meta` and the following public declarations in `switches.bf`. Add `use switches` to the application and call `switches.to_value(flags)` or `switches.from_value[Flags](data)`.

```blowfish excerpt
pub alias Result[T] = [#Ok(T) | #FlagError(Str)]

pub fn to_value[T](value: T) -> Result[Bytes] { meta.project[Bytes](value) }
pub fn from_value[T](data: Bytes) -> Result[T] { meta.construct[T](data) }
```

Keep the helpers private and pure. The compiler looks for them in the module containing the `meta` calls. Pass each wrapper parameter directly to `meta.project` or `meta.construct`. You can implement just the direction and types you need.

For a new format, choose the representation first. A text format might return `Str`, a binary format might return `Bytes`, and a document format could return a tree. Choose one error tag with a single `Str` message and use it throughout. Then use the table below to find the helpers for your types.

### Codec helper reference

Read only the rows for the types you use. For `Flags`, you needed the scalar row for `Bool` and the record row for the pair of settings. Read `R[T]` as `Result[T]` and `W` as `Bytes` in that example. All helpers take immutable arguments.

| Shape | Encoding helper | Decoding helper |
| --- | --- | --- |
| Scalar `S` | `encode_suffix(S) -> R[W]` | `decode_suffix(W) -> R[S]` |
| Record | `encode_record(Vec[(Str, W)]) -> R[W]` | `check_record(W, usize) -> R[()]` followed by `decode_field[T](W, Str, usize, Bool) -> R[T]` |
| Tuple | `encode_tuple(Vec[W]) -> R[W]` | `check_array(W, usize) -> R[()]` followed by `decode_index[T](W, usize) -> R[T]` |
| Nullable | `encode_nullable[T](T?) -> R[W]` | `decode_nullable[T](W) -> R[T?]` |
| Vector | `encode_vec[T](Vec[T]) -> R[W]` | `decode_vec[T](W) -> R[Vec[T]]` |
| Fixed array | `encode_fixed[T, const N: usize]([T; N]) -> R[W]` | `decode_fixed[T, const N: usize](W) -> R[[T; N]]` |
| Variant | `encode_tag[T](Str, T) -> R[W]` | `tag_name(W) -> R[Str]` followed by `decode_payload[T](W) -> R[T]` |

- Replace `suffix` with the exact numeric type name, or `bool`, `char`, `str`, `buffer` for `Bytes`, or `unit`. Use `i64` for `Int` and `f64` for `Float`. Numeric range and precision policies belong to the codec.
- Record encoding receives names paired with **already encoded** values. Record decoding first receives the expected field count. Then each field receives the input, its name, its zero-based position and whether it is nullable. Use the name for keyed formats and the position for positional formats.
- Tuple validation receives the expected length. A zero-length fixed array uses `check_array(input, 0)` and needs no element to initialize it.
- Variant helpers receive the declared tag name without `#`. The payload type is unit for a bare tag, the argument type for one argument, or a tuple for multiple arguments. The compiler checks the decoded name against the declared tags.
- For nested values, call your own `to_value[T]` and `from_value[T]`. A codec can represent a sequence as a binary block, delimited text or child nodes. The compiler does not impose a JSON number range or require an intermediate JSON tree.

### Custom nominal conversions

Sometimes you already like a format and just want to teach it **one new type**. Suppose you use the [framed codec](codecs.md#use-a-binary-codec) and your application has an opaque type called `Switch`. Only the code that owns `Switch` knows it contains a Boolean. You can give the codec permission to convert it by implementing two [interfaces](interfaces.md).

- `ToWire` answers “How do I write this switch?” Its `pack` method returns bytes directly.
- `FromWire` answers “Can I make a valid switch from these bytes?” Its `unpack` method returns a switch or a `#FrameError`. Here `Self` means `Switch`.

Save [framed.bf](examples/codecs/framed.bf) beside `switch.bf` and run `bf run switch.bf`.

```blowfish switch.bf
use std::io
use framed
use framed::{ToWire, FromWire}

opaque type Switch = Bool

impl ToWire for Switch {
    fn pack(self) -> Bytes {
        if self.inner() { b"Y" } else { b"N" }
    }
}

impl FromWire for Switch {
    fn unpack(data: Bytes) -> [#Ok(Self) | #FrameError(Str)] {
        if data == b"Y" { return #Ok(Switch(true)) }
        if data == b"N" { return #Ok(Switch(false)) }
        #FrameError("expected Y or N")
    }
}

effect fn main() {
    io.println(framed.to_value(Switch(true)))
    match framed.from_value[Switch](b"N") {
        #Ok(setting) => io.println(setting.inner())
        #FrameError(message) => io.println(message)
    }
}
```

```text output
#Ok(b"Y")
false
```

The application still calls `framed.to_value` and `framed.from_value`. The compiler sees `Switch` and selects your `pack` or `unpack` method at compile time. Other types keep their existing rules. An opaque type needs an explicit conversion for each direction you use.

If you design a codec that allows these overrides, declare the interfaces in the codec module. Use `ToWire` and `FromWire` for a built-in representation like `Bytes`. For a nominal representation named `Packet`, use `ToPacket` and `FromPacket`. Each interface declares one pure method.
