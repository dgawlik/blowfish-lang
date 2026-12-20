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

## Typed compile-time reflection

Suppose you want to print the names and types of the fields in any record. One field might hold a number, another a string. How can one function handle both?

Give `meta.map_fields` a **visitor**, an ordinary function that handles one field. Blowfish generates one call per field when it compiles your program. Each call receives the name, its position starting at zero, and the actual value at its original type. Save this as `inspect.bf` and run `bf run inspect.bf`.

```blowfish inspect.bf
use std::{io, meta}

fn describe[T](name: Str, index: usize, value: T) -> Str {
    let _ = value
    let kind = meta.kind[T]()
    "{index}. {name} is {kind}"
}

effect fn main() {
    let station = { name: "Oslo", active: true, id: 7 }
    let lines = meta.map_fields[Str](station, describe)
    for line in lines { io.println(line) }
    io.println(meta.field[Str](station, "name"))
}
```

```text output
0. active is bool
1. id is i64
2. name is str
Oslo
```

The `[Str]` in `map_fields[Str]` says that every call returns a string, so `lines` is a `Vec[Str]`. The input type `T` changes on each call. Imagine writing `describe[Bool]("active", 0, station.active)`, followed by similar calls for the ID and name. The compiler does that work even with `--strip-docs`.

`meta.field[Str]` reads a single field by a literal name. Try replacing `"name"` with `"id"`. You get a compile error because the ID is an integer. In ordinary application code you can simply write `station.name`.

### Choose a function by type

Use `meta.dispatch[T, R](input, { bool: on_bool, otherwise: fallback })` to select a function at compile time. The compiler looks at `T`, passes `input` to the selected function and checks its return type against `R`. With `meta.dispatch[T]`, the return type comes from the enclosing function. A missing case is an error when you use that type.

The input can have a different type from `T`. For example, when reading a Boolean from a file, the input could be bytes and `T` could be `Bool`. The [single-switch example](codecs.md#build-a-custom-codec-for-one-value) shows both directions.

The dispatch table exists only at compile time. Field values, the selected function's work, and any vector you ask it to build still exist at runtime. Use `fold_fields` when you only need one accumulated result.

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

Your application calls `to_value(flags)`. The `record` case in its table selects `encode_record`. This function starts with an empty packet and uses `try_fold_fields` to pass the growing packet from one field to the next.

1. `append_flag` receives the empty packet and the first field, `archived`. It calls `to_value(false)`. This time the `bool` case selects `encode_bool`, which returns `#Ok(b"N")`. The packet now holds `b"N"`.
2. The next call receives that packet and `visible`. It appends `b"Y"` for `true`.
3. The last packet becomes the result, `#Ok(b"NY")`.

### Follow the bytes back through the decoder

Your application calls `from_value[Flags](b"NY")`. The `[Flags]` tells the compiler what to build.

1. The `record` case selects `decode_record`. It checks that the packet holds exactly two bytes, then calls `try_build_fields` to fill the record.
2. `decode_field` gets the whole packet, the name `"archived"`, position `0` and `false` for “is this field nullable?” It takes the first byte, `b"N"`, and calls `from_value[Bool]` on it. That selects `decode_bool`, which returns `#Ok(false)`.
3. For `"visible"`, position `1` gives `b"Y"`. The same Boolean decoder returns `#Ok(true)`.
4. The compiler-generated code builds `{ archived: false, visible: true }` and returns it inside `#Ok`. If a step fails, the caller gets the error instead of a partial record.

Why does `decode_field` call `from_value` again? The first call asked for a whole `Flags` record. The inner call asks for just **one Boolean**. That is why the next function is `decode_bool`, and the process stops there.

### Run the complete example

Save this as `flags.bf` and run `bf run flags.bf`. It includes the earlier Boolean helpers so you can run it on its own. Follow `encode_record` and `append_flag` on the way out, then `decode_record` and `decode_field` on the way back.

```blowfish flags.bf
use std::{io, meta}

alias Flags = { archived: Bool, visible: Bool }
alias Result[T] = [#Ok(T) | #FlagError(Str)]

fn to_value[T](value: T) -> Result[Bytes] { meta.dispatch[T](value, { bool: encode_bool, record: encode_record }) }
fn from_value[T](data: Bytes) -> Result[T] { meta.dispatch[T](data, { bool: decode_bool, record: decode_record }) }

fn encode_bool(value: Bool) -> Result[Bytes] {
    if value { #Ok(b"Y") } else { #Ok(b"N") }
}

fn decode_bool(data: Bytes) -> Result[Bool] {
    if data == b"Y" { return #Ok(true) }
    if data == b"N" { return #Ok(false) }
    #FlagError("expected Y or N")
}

fn append_flag[T](packet: Bytes, name: Str, index: usize, value: T) -> Result[Bytes] {
    let _ = index
    let part = to_value(value)?
    if part.len() != 1 { return #FlagError("expected one byte for {name}") }
    let mut out = packet
    out.append(part)
    #Ok(out)
}

fn encode_record[T](value: T) -> Result[Bytes] {
    let start = Bytes.with_capacity(meta.arity[T]())
    #Ok(meta.try_fold_fields[Bytes](value, start, append_flag))
}

fn decode_record[T](data: Bytes) -> Result[T] {
    if data.len() != meta.arity[T]() { return #FlagError("wrong length") }
    #Ok(meta.try_build_fields[T](data, decode_field))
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

The last two lines come from different checks. The one-byte packet `b"N"` fails in `decode_record`. The two-byte packet `b"N?"` passes that check, then fails in `decode_bool` when it reaches the second byte.

Try changing the input to `from_value[Flags](b"YN")`. You should see `archived=true, visible=false`. Both packets are valid, so the decoder cannot detect a sender that silently swaps the field order. For a format like this, test a known packet whenever you add or rename fields.

### Reuse the codec in another file

Move the codec into its own module. For this example, keep `Flags` and `main` in the application and put the helpers, `use std::meta` and the following public declarations in `switches.bf`. Add `use switches` to the application and call `switches.to_value(flags)` or `switches.from_value[Flags](data)`.

```blowfish excerpt
pub alias Result[T] = [#Ok(T) | #FlagError(Str)]

pub fn to_value[T](value: T) -> Result[Bytes] { meta.dispatch[T](value, { bool: encode_bool, record: encode_record }) }
pub fn from_value[T](data: Bytes) -> Result[T] { meta.dispatch[T](data, { bool: decode_bool, record: decode_record }) }
```

Keep the visitors pure and in the module that contains the reflection calls. You choose the names. The compiler checks the selected function's signature after it knows the concrete type.

### Codec helper reference

The following operations work for any program. In this table, `T` is the current field, item or payload type. `R` is the common result type. A builder receives your source value first and returns the specific type the compiler needs for each position.

| Operation | Visitor arguments in order | Result |
| --- | --- | --- |
| `meta.field_names[T]()` | None | Field names in traversal order for a structural or transparent nominal record |
| `meta.tag_names[T]()` | None | Names of the declared variant tags without `#` |
| `meta.kind[T]()` | None | A string such as `"bool"` or `"record"` |
| `meta.arity[T]()` | None | Field, tuple item, array element or variant tag count as `usize` |
| `meta.map_fields[R](record, f)` | Name, index, value of type `T` | `Vec[R]` |
| `meta.fold_fields[R](record, seed, f)` | Accumulator, name, index, value of type `T` | Final accumulator of type `R` |
| `meta.build_fields[R](source, f)` | Source, name, index, nullable flag | A record of type `R` |
| `meta.map_tuple[R](tuple, f)` | Index, item of type `T` | `Vec[R]` |
| `meta.build_tuple[R](source, f)` | Source, index | A tuple or zero-length array of type `R` |
| `meta.visit_variant[R](value, f)` | Tag name without `#`, payload | `R` for the active tag |
| `meta.build_variant[R](source, tag, f, unknown)` | Source for either function | A variant built from the payload returned by `f`, or the whole value returned by `unknown` |
| `meta.visit_inner[R](value, f)` | Inner value of a transparent newtype | `R` |
| `meta.build_inner[R](source, f)` | Source | A newtype wrapping the visitor's result |

Names are `Str`, positions are `usize`, and the nullable flag is a `Bool`. A tag's payload is unit for a bare tag, the argument for one argument, or a tuple for several arguments.

The map, fold and build operations also have `try_` forms. Their visitors return `#Ok(value)` or one of the enclosing function's declared errors. Each step behaves like a call followed by `?`. The first error leaves the function. On success you get the unwrapped value. This explains the outer `#Ok` around `meta.try_build_fields` in the example.

For dispatch, use `bool`, `char`, `str`, `bytes`, `unit`, or the numeric type name (`i64` for `Int` and `f64` for `Float`). Other cases include `record`, `tuple`, `variant`, `newtype`, `opaque`, `vec`, `array`, `nullable`, `map`, `weak` and `other`. The `otherwise` case handles unmatched types. A generic visitor receives the selected type except that `vec`, `weak` and `nullable` pass the inner type, and `array` passes the element type and a constant length. An explicit `empty_array` case takes precedence at length zero and receives the whole array type.

**Migrating a custom codec from 0.3.0?** Replace `meta.project` and `meta.construct` with explicit dispatch tables like the two above. Move field traversal and validation into the record handlers. The public `std::json` calls remain the same.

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

If you design a codec, declare each interface with one pure method in your module. Add `lift: ToWire` to the writing table to wrap the method's return value in `#Ok`. Add `via: FromWire` to the reading table to return the method's result directly. These names are your choice. When the nominal type implements the named interface, its method takes precedence over the shape case. Opaque types never expose their fields through reflection.
