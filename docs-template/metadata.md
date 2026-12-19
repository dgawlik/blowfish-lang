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

A codec converts values to and from a representation you choose. For example, a file format can use `Bytes`, a text format can use `Str`, and a document format can define its own tree type. The compiler supplies the field reads and checked construction. Your module supplies the format rules.

This example stores a flat record of flags as one byte per field. The compiler visits `archived` first and `visible` second because structural fields are ordered by name. The encoded bytes are `00 01`. A positional format needs a stable schema because renaming a field can change its position.

```blowfish flags.bf
use std::{io, meta}

alias Result[T] = [#Ok(T) | #FlagError(Str)]
alias Flags = { archived: Bool, visible: Bool }

fn to_value[T](v: T) -> Result[Bytes] { meta.project[Bytes](v) }
fn from_value[T](v: Bytes) -> Result[T] { meta.construct[T](v) }

fn encode_bool(v: Bool) -> Result[Bytes] {
    if v { #Ok(b"\x01") } else { #Ok(b"\x00") }
}

fn encode_record(fields: Vec[(Str, Bytes)]) -> Result[Bytes] {
    let mut out = Bytes.with_capacity(fields.len())
    for (_, data) in fields { out.append(data) }
    #Ok(out)
}

fn check_record(data: Bytes, count: usize) -> Result[()] {
    if data.len() == count { #Ok(()) } else { #FlagError("wrong length") }
}

fn decode_bool(data: Bytes) -> Result[Bool] {
    if data == b"\x01" { return #Ok(true) }
    if data == b"\x00" { return #Ok(false) }
    #FlagError("invalid flag")
}

fn decode_field[T](data: Bytes, key: Str, index: usize, optional: Bool) -> Result[T] {
    let _ = optional
    match data.slice(index..index + 1) {
        #Ok(part) => from_value[T](part)
        #OutOfBounds => #FlagError("missing {key}")
    }
}

fn round_trip() -> Result[Flags] {
    let bytes = to_value({ visible: true, archived: false })?
    from_value[Flags](bytes)
}

effect fn main() {
    match round_trip() {
        #Ok(flags) => io.println(flags.visible)
        #FlagError(e) => io.println(e)
    }
}
```

```text output
true
```

Put each codec in its own module. Make `to_value` and `from_value` public to use them from other modules. Keep the helpers private. You can implement just one direction. For a representation called `Wire`, the entry points are

```blowfish excerpt
use std::meta
pub alias Result[T] = [#Ok(T) | #FormatError(Str)]

pub fn to_value[T](v: T) -> Result[Wire] { meta.project[Wire](v) }
pub fn from_value[T](v: Wire) -> Result[T] { meta.construct[T](v) }
```

Choose your own error tag with one `Str` payload. Use it consistently throughout the codec. Pass the wrapper parameter directly to the reflection operation. The compiler generates ordinary typed calls to pure functions in the same module. It checks each required signature when a concrete type is used. Missing helpers cause a compile-time error. You can start with just the shapes your format supports.

### Codec helper reference

In this table, `R[T]` means your result alias and `W` means the representation. All helpers take immutable arguments.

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

For a nominal representation named `Packet`, declare `ToPacket` and `FromPacket` in the codec module to allow explicit overrides. For a built-in representation such as `Bytes`, use `ToWire` and `FromWire`. Each interface has one pure method. The encoder takes `self` and returns the representation directly. The decoder takes the representation and returns the codec result containing `Self`. The compiler selects implementations statically. An opaque type requires an explicit conversion in each direction you use.
