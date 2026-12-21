# Syntax, Bindings and Operators

Blowfish uses a compact, regular grammar: curly braces delimit blocks, newlines terminate statements, boolean operators are words (`and`, `or`, `not`), and every block is an expression.

## Source Encoding, Comments and Identifiers

Source files are UTF-8 (an optional leading BOM is stripped). Identifiers follow Unicode XID rules and are lexed by leading case:
- `snake_case` (leading lowercase or `_`): locals, parameters, functions, modules, record fields, row/effect variables.
- `PascalCase` (leading uppercase): types, interfaces, type/const parameters, and `SCREAMING_SNAKE_CASE` constants.
- `#PascalCase`: structural variant tags.

Comments come in four forms:
- `// ...` and nestable `/* ... */` are ordinary source comments discarded by the lexer.
- `//! ...` at the top of a file attaches module documentation to `std::meta`.
- `/// ...` immediately before a declaration, record field, or interface method attaches persistent item documentation.

## Bindings, Mutability, Shadowing and Constants

Bindings are **immutable by default**. Opt in to mutation with `let mut`. A second `let` in the same or inner block **shadows** the earlier name and may change its type or mutability; Perceus immediately drops the old value when it becomes unreachable. Top-level `const` items require an explicit type and are evaluated at compile time into immortal `.rodata` (`header == 0`).

```blowfish bindings.bf
//! Demonstrates bindings, shadowing, numeric literals, and compile-time constants.
use std::io

const MAX_RETRIES: Int = 3
const MASK: u32 = 0xFF_00
const FLAGS: u8 = 0b1010_0101
const PERMS: u16 = 0o755

effect fn main() {
    let raw = "42"
    let raw = Int.parse(raw)?   // Shadows `raw: Str` with `raw: Int`
    let mut total = raw
    total = total + MAX_RETRIES

    let (mut left, right) = (10, 20)
    left = left + right

    io.println("total={total} left={left} mask={MASK} flags={FLAGS} perms={PERMS}")
    #Ok(())
}
```

```text output
total=45 left=30 mask=65280 flags=165 perms=493
```

> **No numeric suffixes:** Blowfish does not use suffixes like `0u8` or `1.0f32`. Annotate the binding (`let b: u8 = 0`) or let surrounding constraints infer the width.

## Flat Operator Precedence and Bitwise Functions

Blowfish intentionally keeps a flat 7-level precedence table with no infix bitwise operators, no assignment-as-expression, no `++`/`--`, and no ternary `?:`.

| Priority | Category | Operators | Rule |
| --- | --- | --- | --- |
| 1 (highest) | Unary & Postfix | `-`, `not`, `?`, `.`, `?.` | Prefix / Postfix |
| 2 | Multiplicative | `*`, `/`, `%` | Left-associative |
| 3 | Additive | `+`, `-` | Left-associative (`+` also concatenates `Str`) |
| 4 | Comparison | `==`, `!=`, `<`, `<=`, `>`, `>=` | **Non-associative** (`0 <= x < 10` is rejected) |
| 5 | Logical | `and`, `or` | Short-circuiting; **mixing requires parentheses** |
| 6 | Null-coalescing | `??` | Right-associative |
| 7 (lowest) | Range | `..`, `..=` | Non-associative |

Bitwise operations are built-in pure functions (`bit_and`, `bit_or`, `bit_xor`, `bit_not`, `shl`, `shr`), eliminating classic C/Rust bitwise-vs-comparison precedence bugs.

```blowfish operators.bf
use std::io

fn in_range(x: Int, lo: Int, hi: Int) -> Bool {
    lo <= x and x < hi
}

effect fn main() {
    let online = true
    let ready = false
    let retry = true
    let proceed = (online and ready) or retry

    let a: u16 = 0x0F0F
    let b: u16 = 0x00FF
    let masked = bit_and(a, b)
    let shifted = shl(masked, 4)
    let combined = bit_or(shifted, bit_xor(0x0003, 0x0001))

    // Every block is an expression; its final expression supplies the value.
    let label = {
        let ok = in_range(7, 0, 10) and proceed
        if ok { "active" } else { "idle" }
    }

    io.println("{label} masked={masked} combined={combined}")
}
```

```text output
active masked=15 combined=242
```

## Automatic Statement Termination and Line Continuation

Newlines end statements automatically (semicolons `;` are optional unless placing two statements on one line). A newline is suppressed inside `(...)`, `[...]`, or string interpolation `{...}`, before a leading `.` or `?.` (enabling chained method calls), after `repr(C)`, between `}` and `else`, after a trailing `\` escape, or after a trailing binary/continuation operator (`+`, `-`, `*`, `/`, `%`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `and`, `or`, `??`, `..=`, `,`, `=`, `->`, `=>`, `:`, `|`).

> **Watch leading `(` and `[`:** Outside grouping parentheses, a newline **always terminates** the previous statement before a leading `(`, `[`, `|`, or `+` on the next line. Place continuation operators at the end of the previous line, or wrap multi-line expressions in parentheses.

## Reserved Keywords

Blowfish has **34 reserved keywords**: `fn`, `effect`, `let`, `mut`, `if`, `else`, `while`, `for`, `in`, `loop`, `break`, `continue`, `return`, `match`, `and`, `or`, `not`, `true`, `false`, `null`, `pub`, `use`, `as`, `type`, `opaque`, `alias`, `interface`, `impl`, `const`, `extern`, `ref`, `dyn`, `spawn`, `try_spawn`.

The words `repr`, `C`, `from`, and `cap` are contextual, not reserved. Immediately after `.` or `::`, `spawn` is lexed as an ordinary identifier (for `proc.spawn`).
