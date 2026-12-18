# Values and numbers

A binding gives a value a name. Start with `let`. Add an annotation after the name when the size, sign or meaning matters to your caller.

## Pick a representation

| Type | Use it for | Example |
| --- | --- | --- |
| `Int` or `i64` | Ordinary signed integers | `-12` |
| `Float` or `f64` | Approximate real numbers | `19.75` |
| `i8`, `i16`, `i32`, `i64`, `i128` | Fixed-width signed fields | A signed sensor reading |
| `u8`, `u16`, `u32`, `u64`, `u128` | Unsigned fields | A byte or a port number |
| `usize`, `isize` | Machine-sized integers | Collection lengths and indexes use `usize` |
| `f32`, `f64` | Single and double precision | Measurements |
| `Bool`, `Char` | Truth values and Unicode scalars | `true`, `'λ'` |
| `Str`, `Bytes` | Text and raw data | `"OK"`, `b"OK"` |
| `Unit` | Completion without a useful result | `()` |
| `Never` | An expression that cannot return normally | `panic("bad state")` |

An unconstrained whole number usually becomes `Int`. An annotation can choose a smaller type directly. `null` represents absence in a [nullable type](nullable.md).

## Widen without losing information

A temperature sensor sends a signed adjustment and an unsigned count. No 16-bit signed type covers all possible values of both inputs.

```blowfish widen.bf
use std::io

effect fn main() {
    let count: u16 = 60000
    let adjustment: i16 = -2
    let corrected: i32 = count + adjustment
    let measured: f64 = corrected
    io.println(corrected)
    io.println(measured == 59998.0)
}
```

```text output
59998
true
```

Widening depends on the **source type’s entire range**. The compiler joins `u16` and `i16` at `i32`. It prefers a common integer type when both operands are integers.

- Within a fixed-width signed or unsigned family, you can widen to a larger width. Unsigned to signed requires a strictly larger fixed width.
- Signed widths up to 32 can widen to `isize`, and unsigned widths up to 32 to `usize`. Keep indexes in `usize` to avoid converting back.
- `f32` widens to `f64`. Both floats accept 8- and 16-bit integers exactly. Only `f64` accepts all 32-bit integers. Neither accepts every `i64` exactly.

For example, adding `i32` and `f32` directly fails. Bind each to `f64` first if that precision is appropriate.

## Narrow deliberately

```blowfish narrow.bf
use std::io

effect fn main() {
    let value: Int = 300
    match value.try_to_u8() {
        #Ok(byte) => io.println(byte)
        #Overflow => io.println("outside 0..255")
    }
    io.println(value.trunc_to_u8())
}
```

```text output
outside 0..255
44
```

`try_to_u8` makes failure visible. `trunc_to_u8` keeps the low eight bits, so 300 becomes 44. Truncation makes sense when extracting bits from a packet. It would silently change a customer’s order quantity.

**Try it.** Replace 300 with 255, then 256. Predict both lines before running each version.
