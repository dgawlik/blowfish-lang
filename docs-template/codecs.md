# JSON and Custom Codecs

Blowfish's `std::json` module is written in pure Blowfish on top of `std::meta` reflection. You can parse/serialize dynamic `Json` trees, encode/decode typed structural and nominal records directly, override encoding on nominal or `opaque` types via `ToJson`/`FromJson`, or build your own binary wire codec using the exact same reflection primitives.

## Typed JSON Encoding and Decoding

| Call | Return type | Use when |
| --- | --- | --- |
| `json.decode[T](text)` / `json.decode_bytes[T](buf)` | `CodecResult[T]` | Parsing JSON text or UTF-8 `Array[u8]` straight into `T` |
| `json.from_value[T](tree)` / `json.to_value(val)` | `CodecResult[...]` | Converting to/from an existing `Json` tree with recoverable errors |
| `json.try_encode(val)` | `CodecResult[Str]` | Compact JSON encoding when floats could be non-finite or integers exceed `i64` |
| `json.encode(val)` / `json.encode_pretty(val, 2)` | `Str` | Convenient encoding when values are guaranteed JSON-representable (panics on error) |

Decoding rules for `std::json`:
- Missing nullable record fields (`T?` or `field?: T`) default to `null`.
- Extra unknown JSON object keys are ignored.
- Integer fields check exact width bounds (`u8` rejects `256` or `-1`).
- Variants use single-key externally tagged objects (`{"Calm":null}`, `{"Frost":-4}`).

```blowfish json_typed.bf
use std::{io, json}

type Station = { name: Str, degrees: f64, note?: Str }
type Status = [#Calm | #Frost(Int)]
type Report = { station: Station, status: Status, samples: Vec[u8] }

effect fn main() {
    let raw = b"{\"station\":{\"name\":\"Oslo\",\"degrees\":7.5,\"extra\":1},\"status\":{\"Frost\":-3},\"samples\":[10,20]}"
    let report = json.decode_bytes[Report](raw)?
    io.println("{report.station.name}: {report.station.degrees} note={report.station.note ?? "none"}")
    io.println(json.try_encode(report)?)

    // Invalid width is caught with a field-scoped error message:
    let bad = json.decode_bytes[{ id: u8 }](b"{\"id\":300}")
    match bad {
        #Ok(_) => io.println("unexpected")
        #JsonError(msg) => io.println("error: {msg}")
    }
    #Ok(())
}
```

```text output
Oslo: 7.5 note=none
{"station":{"name":"Oslo","degrees":7.5,"note":null},"status":{"Frost":-3},"samples":[10,20]}
error: id: number out of range
```

## Custom Overrides (`ToJson` and `FromJson`) and Dynamic `Json`

Nominal types can customize their JSON representation — and `opaque type`s **must** implement `ToJson` / `FromJson` to participate in typed JSON codecs, preserving encapsulation.

```blowfish json_custom.bf
use std::{io, json}
use std::json::{Json, ToJson, FromJson}

opaque type Celsius = Int

impl ToJson for Celsius {
    fn to_json(self) -> Json { json.str_val("{self.inner()}C") }
}

impl FromJson for Celsius {
    fn from_json(val: Json) -> [#Ok(Celsius) | #JsonError(Str)] {
        let s = json.as_str(val)
        if s == null or s.len() < 2 { return #JsonError("expected temperature string") }
        let digits = match s.slice(0..(s.len() - 1)) {
            #Ok(d) => d
            #OutOfBounds => return #JsonError("invalid Celsius slice")
        }
        match Int.parse(digits) {
            #Ok(deg) => #Ok(Celsius(deg))
            #InvalidInt(_) => #JsonError("invalid Celsius value")
        }
    }
}

effect fn main() {
    let payload = { label: "roof", temp: Celsius(22) }
    let encoded = json.try_encode(payload)?
    let decoded = json.decode[{ label: Str, temp: Celsius }](encoded)?
    io.println("encoded={encoded} temp={decoded.temp.inner()}")
    #Ok(())
}
```

```text output
encoded={"label":"roof","temp":"22C"} temp=22
```

## Building a Custom Binary Codec with `std::meta`

Any module can define its own wire format using `meta.dispatch`, `meta.try_map_fields`, and `meta.try_build_fields` — completely independent of JSON. Here is a compact self-contained binary record codec (see also [framed.bf](examples/codecs/framed.bf) for an offset-table binary format):

```blowfish custom_codec.bf
use std::{io, meta}

alias WireResult[T] = [#Ok(T) | #WireError(Str)]

fn pack[T](value: T) -> WireResult[Buffer] {
    meta.dispatch[T](value, {
        bool: pack_bool,
        u32: pack_u32,
        record: pack_record,
        otherwise: pack_unsupported,
    })
}

fn pack_bool(b: Bool) -> WireResult[Buffer] {
    #Ok(Buffer.from(if b { b"\x01" } else { b"\x00" }))
}

fn pack_u32(n: u32) -> WireResult[Buffer] {
    let mut buf = Buffer.with_capacity(4)
    buf.write_u32_be(n)
    #Ok(buf)
}

fn pack_field[F](name: Str, index: usize, value: F) -> WireResult[Buffer] {
    let _ = name
    let _ = index
    pack[F](value)
}

fn pack_record[T](rec: T) -> WireResult[Buffer] {
    let parts = meta.try_map_fields[Buffer](rec, pack_field)
    let mut out = Buffer.with_capacity(16)
    for part in parts { out.append(part) }
    #Ok(out)
}

fn pack_unsupported[T](_: T) -> WireResult[Buffer] {
    #WireError("unsupported wire type")
}

effect fn main() {
    let id: u32 = 513
    let ok = pack({ active: true, id: id })?
    io.println("len={ok.len()} flag={ok[0]} id={ok.read_u32_be(1)?}")
    #Ok(())
}
```

```text output
len=5 flag=1 id=513
```
