# Blowfish Language Specification

> **Status:** v1.0 Draft — Simplified & Hardened Specification (Round 12)
> **Implementation Language:** Rust
> **Backend:** Custom Perceus RC IR → Cranelift

---

## 1. Design Philosophy & Goals

Blowfish is a statically typed, compiled systems-to-application language inspired by **Rust** and **Koka**, engineered for **high ergonomics**, **memory safety without a borrow checker or tracing GC**, and **first-class LLM code generation**.

Core pillars:
1. **Biased Perceus Reference Counting (No Borrow Checker, No Tracing GC):** Deterministic memory management via compile-time Perceus RC insertion and Functional-But-In-Place (FBIP) reuse analysis. Single-threaded values (`rc > 0`) are **100% non-atomic**; shared values crossing a thread boundary promote transparently to **shared-immutable atomic RC** (`rc < 0`, Lean 4 / Koka style) for zero-copy cross-thread CoW.
2. **Pure by Default, Signature-Marked Inferred Effects:** Every function without `effect` in its signature is guaranteed pure. Functions marked `effect fn` automatically infer their exact effect row from the body and inherit effects from callees.
3. **LLM-Friendly Minimal Grammar:** Flat, non-ambiguous operators, brace-delimited newline-separated statements, and a small orthogonal set of primitives.
4. **Expressive Static Typing:** Hindley-Milner type inference, **nominal `type` declarations with explicit conversions** (`From` / `.to[T]()`), transparent `alias`es, static row polymorphism for record fields and sigil-prefixed open variants (`#Tag`), const generics for fixed-size arrays, and encapsulation via `opaque type` + static Interfaces (with opt-in `dyn`).
5. **Immutable by Default with Value-Semantic `mut` & Deterministic Perceus Handles:** Safe opt-in mutation backed by Copy-on-Write (CoW) and Perceus uniqueness checks (`rc == 1`)—making reference cycles impossible in safe Blowfish—while OS handles (`File`, `Socket`, `ChildProcess`) and thread handles (`Thread[Msg, Ret]`) are standard Perceus-refcounted resources with deterministic cleanup.
6. **CoW Message-Passing OS-Thread Concurrency (`spawn` + `Thread[Msg, Ret]` + `ask`):** Typed OS-thread mailboxes (`spawn(inbox) { ... }` and fork-join shorthand `spawn { ... }`) infer accepted `#Tag` message variants automatically with **zero `move`/`copy` ceremony**. Sending pure values is **true lazy CoW** (zero-copy thread-local transfer when `rc == 1`, zero-copy shared-immutable broadcast when `rc > 1`, cloning lazily only if mutated), with bounded mailboxes, one-shot `ask` / `Reply[R]` request-reply, and unique-only transfer for OS handles.
7. **Practical Systems Interop & Fast Builds:** Compiles via a custom Perceus IR to **Cranelift**, with full Rust FFI compatibility over `extern "C"` and automated Rust bridge generation.

---

## 2. Lexical Structure & Core Syntax

### 2.1 Source Encoding, Literals, Comments & Identifiers
- **UTF-8 Source Files:** All `.bf` source files are encoded as **UTF-8** (invalid UTF-8 sequences are a compile-time error; an optional leading UTF-8 BOM is stripped). Full UTF-8 characters are permitted in comments, `Str`/`Char` literals, and identifiers (Unicode XID per UAX #31).
- **Character, String & Bytes Literals:**
  - **`'...'` (`Char`):** Single Unicode scalar value (e.g., `'a'`, `'ą'`, `'\n'`, `'\u{2764}'`).
  - **`"..."` (`Str`):** UTF-8 string literals supporting **multiline content directly** (source CRLF `\r\n` line endings are normalized to `\n` for cross-platform portability) and **inline string interpolation (`{expr}`)**—any expression can be interpolated because every type is printable (Section 3.1). Escape a literal `{` with `\{`; bare `}` is a literal character outside interpolation. The lexer operates with an explicit **mode stack** inside string interpolation, so nested `{ ... }` expressions may freely contain record literals and nested `"..."` string literals without ambiguity. `Str.len()` counts **Unicode scalar values**. Use `Str.byte_len()` for the UTF-8 byte length.
  - **`b"..."` (`Bytes`):** Raw byte buffer literal (no interpolation).
  - **Escape sequences:**
    - Standard escapes: `\n`, `\r`, `\t`, `\\`, `\"`, `\'`, `\{`, `\0`
    - Hex escape: `\xHH` (`0x00`–`0x7F` in `Str`/`Char`; `0x00`–`0xFF` in `Bytes`)
    - **Unicode scalar escape:** `\u{H...}` (1 to 6 hex digits; must be a valid Unicode scalar value `U+0000..=U+D7FF` or `U+E000..=U+10FFFF`—surrogate code points are a compile-time error, matching Rust `char`).
- **Comments & Doc Comments:**
  - Regular comments: line comments `// ...` and nestable block comments `/* ... */` (discarded by lexer).
  - **Doc comments (`/// ...`):** Consecutive `///` lines immediately preceding a `fn`, `type`, `opaque type`, `alias`, `interface`, interface method, or record field are parsed into the AST and **retained in static runtime metadata** (see Section 3.8). Module-level doc comments use `//! ...` at the top of a file.
- **Identifiers:** Lexed by leading case: `Ident` starts with a lowercase Unicode XID letter or `_` (`snake_case` for values, functions, modules, record fields, and row/effect variables); `PascalIdent` starts with an uppercase Unicode XID letter (`PascalCase` for types/interfaces and `SCREAMING_SNAKE_CASE` for top-level `const` items); `#PascalCase` for structural variant tags.

```blowfish
/// Computes a player's display greeting with UTF-8 and interpolation.
fn greet_player(name: Str, level: Int) -> Str {
    "Cześć {name} \u{1F421}!
Level: {level}"
}

let heart: Char = '\u{2764}'           // '❤'
let brace: Str = "literal \{brace}"    // "literal {brace}"
let raw: Bytes = b"\xDE\xAD\xBE\xEF"
```

### 2.2 Blocks, Statements, and Line Continuation
Blowfish uses **curly braces `{ ... }`** for blocks and **newlines** to separate statements (no mandatory semicolons). Semicolons `;` are optional and only needed to place multiple statements on one line.

Every block is an expression whose value is its final expression, `Never` if any item in the block diverges (`return`, `break`, `continue`, `panic`, `io.exit`), or `Unit` `()` if the last item is a non-diverging statement like `let` or assignment. An empty `{}` in expression position always parses as an empty block evaluating to `Unit` `()` (zero-field anonymous record literals are disallowed; use `Unit`). All operands, call arguments, record fields, and array elements evaluate strictly **left-to-right**.

**Line continuation rules** (a newline does **not** end a statement when):
1. Inside grouping delimiters: `(...)`, `[...]`, or `{...}` (when parsing array/record literals or call arguments).
2. Immediately after a trailing binary operator (`+`, `-`, `*`, `/`, `%`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `and`, `or`), `,`, `=`, or `->`.
3. Immediately before a leading `.` on the next line (enabling clean fluent method chains).
4. Explicitly escaped with a trailing `\` at the end of a line.

**Statement-termination rule before `(` and `[`:** Outside grouping delimiters, a newline **always terminates** the previous statement before a leading `(` or `[` on the next line (so `let x = foo()\n(a + b)` parses as two statements rather than calling `foo()(a + b)`). For 1-element tuples, a trailing comma is required (`(x,)`); `(x)` is always a parenthesized expression.

```blowfish
let total = (
    base_price
    + shipping_fee
    - discount
)

let result = items
    .filter(fn(x) { x > 0 })
    .map(fn(x) { x * 2 })
```

### 2.3 Flat & Minimal Operator Precedence
To eliminate precedence traps for humans and LLMs, Blowfish keeps a **small, flat 7-level precedence hierarchy** and removes exotic infix operators:

| Precedence (High → Low) | Category | Operators | Associativity |
| :--- | :--- | :--- | :--- |
| 1 | Unary / Postfix | `-`, `not`, `?` (error propagation), `?.` (null-safe field/method access) | Prefix / Postfix |
| 2 | Multiplicative | `*`, `/`, `%` | Left |
| 3 | Additive | `+`, `-` | Left |
| 4 | Comparison | `==`, `!=`, `<`, `<=`, `>`, `>=` | **Non-associative** (`a < b < c` is an error) |
| 5 | Logical | `and`, `or` | Left (**mixing `and` & `or` requires parentheses**) |
| 6 | Null-Coalescing | `??` | Right (`a ?? b ?? c` = `a ?? (b ?? c)`) |
| 7 | Range | `..`, `..=` | Non-associative (also prefix `..hi`, `..=hi`, postfix `lo..`, bare `..`) |

**Operator semantics & deliberate exclusions:**
- **Built-in Structural `==`/`!=` (`Eq`) & Ordering (`Ord`):** `==` and `!=` work structurally out of the box on all non-opaque types (overridable via `impl Eq`; `opaque type` requires explicit `impl Eq` for external equality). `<`, `<=`, `>`, `>=` work on numerics, `Char`, `Str`, and types implementing `Ord`.
- **No arbitrary arithmetic operator overloading:** `+`, `-`, `*`, `/`, `%` apply only to built-in numerics (plus `+` for `Str` concatenation), keeping operator semantics immediately obvious to humans and LLMs.
- **No infix bitwise operators** (`&`, `|`, `^`, `<<`, `>>`) — use explicit functions/methods (`bit_and`, `bit_or`, `bit_xor`, `bit_not`, `shl`, `shr`) to avoid C/Rust bitwise-vs-comparison precedence bugs.
- **No assignment-as-expression** — `x = 10` is a statement yielding `Unit`, never a value.
- **No `++` / `--`** and **no ternary `?:`** — `if cond { a } else { b }` is already an expression.

```blowfish
let area = width * height + margin       // OK: (width * height) + margin
let valid = (a > 0 and b > 0) or force   // OK: explicit parens when mixing and/or
let mask = bit_and(flags, 0xFF)          // OK: explicit bitwise function
```

### 2.4 Bindings, Shadowing, Functions, and Control Flow
- **Shadowing & Pattern Mutability (`let`):** Local `let` bindings may shadow an earlier binding of the same name in either the **same block** or an **inner block**, including changing type or mutability. Destructuring patterns support per-binding mutability (`let (mut count, total) = pair`; `let mut x = ...` is shorthand for a single mutable binding). Because the shadowed binding becomes unreachable immediately, Perceus RC drops (or FBIP-reuses) the previous value right away.
  - **Guardrails:** The compiler warns if an inner block shadows an outer `mut` variable that remains live after the inner block (catching accidental `let count = ...` instead of `count = ...`). Top-level `type`, `alias`, and `interface` items and duplicate bindings within a single pattern (`{ a, a }`) cannot shadow each other. Top-level `fn` items may overload on distinct receiver (first-parameter) nominal/row signatures (resolved most-specific-first in Section 3.6); duplicate identical receiver signatures are a compile-time error. `return`, `break`, and `continue` are diverging expressions of type `Never` (usable directly in `match` arms or `?? return ...`). `fn` declarations are module-level (use closures `fn(...) { ... }` for local helpers).

```blowfish
// Immutable by default; opt-in mut
let pi = 3.14159        // Inferred: Float (f64)
let mut counter = 0     // Inferred: Int (i64)
counter = counter + 1

// Shadowing in immutable pipelines (old Str dropped/reused immediately by Perceus)
let port = "8080"
let port = Int.parse(port)?   // Now Int

// Functions (types inferred via Hindley-Milner; annotations optional)
fn clamp(x, lo, hi) {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

// `if` and `match` are expressions supporting full pattern matching (`if let`)
let parsed = if let #Ok(n) = Int.parse(raw) {
    n
} else {
    8080
}

// `loop` is an expression (can `break` with a value)
let found = loop {
    if counter == 10 { break counter }
    counter = counter + 1
}

// `while` and `while let`
while counter > 0 {
    counter = counter - 1
}

// `for` iterates ranges (`0..n`, `0..=n`), fixed arrays `[T; N]`,
// and any type implementing the `Iterable` interface
for i in 0..10 {               // 0 through 9 (half-open range)
    counter = counter + i
}
for i in 1..=5 {               // 1 through 5 (inclusive range)
    counter = counter + i
}
for item in arr {              // Fixed-size array [T; N]
    counter = counter + item
}
for item in my_vec {           // Any `impl Iterable`
    counter = counter + item
}
```

#### Iteration Interfaces (`Iterable` & `Iterator`)
`for pat in expr { ... }` lowers directly to zero-overhead counter loops for integer ranges (`a..b`, `a..=b`) and fixed arrays `[T; N]`, and desugars via `Iterable` for all other types. Because `T?` flattens (`T?? == T?`), `Iterator::next` returns a tagged `[#Next(Self::Item) | #Done]` variant rather than `Self::Item?` so iterating containers of nullable values (e.g., `Vec[Int?]`) never mistakes a `null` element for end-of-iteration:

```blowfish
pub interface Iterator {
    type Item
    fn next(mut self) -> [#Next(Self::Item) | #Done]
}

pub interface Iterable {
    type Iter: Iterator
    fn iter(self) -> Self::Iter
}
```

---

## 3. Type System

Blowfish uses **Hindley-Milner (HM) type inference** extended with **static row polymorphism** (for records, algebraic variants, and effects) and **static Interfaces** (typeclasses/traits).

### 3.1 Primitive Types & Built-in Primitives

Blowfish keeps its primitive set minimal, orthogonal, and 1:1 compatible with Rust's scalar layout:

| Category | Types | Notes |
| :--- | :--- | :--- |
| **Default Numerics** | `Int` (alias of `i64`), `Float` (alias of `f64`) | Default inferred types for integer (`42`) and float (`3.14`) literals |
| **Signed Integers** | `i8`, `i16`, `i32`, `i64`, `i128`, `isize` | Full Rust signed integer set |
| **Unsigned Integers** | `u8`, `u16`, `u32`, `u64`, `u128`, `usize` | Full Rust unsigned integer set |
| **Floating Point** | `f32`, `f64` | IEEE-754 single and double precision |
| **Core Scalars** | `Bool`, `Char`, `Unit` (`()`), `Null` (`null`), `Never` | `Char` is a 4-byte Unicode scalar value (matches Rust `char`); `Null` forms the nullable supertype `T?`; `Never` is the bottom diverging type (`return`, `break`, `continue`, `panic`, `io.exit`, non-breaking `loop`) |
| **Strings & Bytes** | `Str`, `Bytes` | Immutable sequence of `Char` stored as UTF-8 (`Str`, Perceus RC) and zero-copy sliceable, CoW-mutable raw byte buffer (`Bytes`, 24-byte view over an internal Perceus byte buffer) |
| **Fixed-Size Arrays** | `[T; N]` | Fixed-size homogeneous array with **const-generic** compile-time length `N` (`const N: usize`) and repeat literal `[val; N]`. Small arrays (`sizeof(T) * N <= 32` bytes) live inline on the stack; large arrays (`> 32` bytes) are **heap-allocated under Perceus RC** (`[ header: i64 | data: T[N] ]`) with $O(1)$ value passing, CoW mutation, and zero-copy cross-thread `mark_shared`. Directly iterable in `for` loops. |
| **Tuples & Ranges** | `(A, B, ...)`, `a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..` | Positional fixed-arity product tuples (e.g., `let (host, port) = ("127.0.0.1", 8080)`) and first-class range values (`Range[T]`, `RangeInclusive[T]`, `RangeFrom[T]`, `RangeTo[T]`, `RangeFull`) used in `for` loops and `.slice(...)`. |
| **Collections, Heap Box & Weak Refs** | `Vec[T]`, `Map[K, V]`, `RawVal[T]`, `Weak[T]` | Runtime-backed Perceus CoW collections (`std::collections::{Vec, Map}`), explicit single-value Perceus heap box (`std::mem::RawVal[T]`), and Swift-style sidecar weak pointers (`std::mem::Weak[T]`). |

#### Numeric Conversions (Automatic Widening & Explicit Downcasting)
To eliminate numeric cast friction while preserving static safety and Rust FFI precision:
- **Automatic Lossless Widening (Site-Local Coercion & Deterministic Join):** Smaller numeric types automatically widen at expression/argument/branch sites when precision and sign are preserved:
  - Signed: `i8` → `i16` → `i32` → `i64` (`Int`) → `i128`
  - Unsigned: `u8` → `u16` → `u32` → `u64` → `u128`
  - Unsigned-to-larger-Signed: `u8` → `i16`, `u16` → `i32`, `u32` → `i64`, `u64` → `i128`
  - Float: `f32` → `f64` (`Float`)
  - Exact integer-to-float: `i8`/`u8`/`i16`/`u16` → `f32`, `i32`/`u32` → `f64`
  - **Invariance in Type Constructors:** Numeric widening (and `T -> T?`) is strictly a **site-local implicit coercion**, never structural variance inside containers, arrays, records, or function types (`Vec[i16]` does **not** coerce to `Vec[Int]`, and `[i16; 4]` does **not** coerce to `[Int; 4]`).
  - **Deterministic Join Priority:** When unifying two distinct numeric types in a branch or array literal (`if c { a } else { b }`), **integer widening takes precedence over integer-to-float** (so `join(u16, i16) = i32`, `join(u32, i32) = i64`, `join(u64, i64) = i128`). Pairs with no lossless join (`i32` + `f32`, `i64` + `f64`, `u128` + `i128`) are a compile-time error requiring an explicit conversion.
- **Explicit Downcasting (Narrowing Conversions):** Narrowing conversions (e.g., `i64` → `i32`, `Int` → `u8`, `f64` → `f32`) are always explicit via two built-in conversion forms:
  - **Checked downcasting:** `x.try_to_i32()` → returns `[#Ok(i32) | #Overflow]` (composable with `?`).
  - **Truncating / wrapping downcasting:** `x.trunc_to_i32()` / `x.trunc_to_u8()` for deliberate low-level bit truncation.

```blowfish
let a: i16 = 40
let b: Int = a + 2                // Automatic widening: i16 -> Int (i64)
let x: f32 = 1.5
let y: Float = x + 2.5            // Automatic widening: f32 -> Float (f64)

let small = b.try_to_u8()?        // Checked downcast: [#Ok(u8) | #Overflow]
let low_byte = b.trunc_to_u8()    // Explicit truncating downcast: u8

// Const-generic fixed-size arrays
fn sum[const N: usize](arr: [Int; N]) -> Int {
    let mut total = 0
    for item in arr { total = total + item }
    total
}

let grid: [Int; 4] = [10, 20, 30, 40]
let total = sum(grid)             // N inferred as 4; monomorphized for [Int; 4]
```

#### Built-in `hash`, Structural `==` (`Eq`), and Universal `to_str` (Every Type Is Printable)
Blowfish provides three compiler-intrinsic structural operations that work out of the box on **every non-opaque type** without boilerplate `#[derive(...)]` macros:

1. **`hash(value) -> u64` (`Hashable`):**
   - **Primitives & Intra-Process Purity:** Fast HashDoS-resistant SipHash-1-3 keyed with a per-process random seed initialized at `bf_rt_init`. `hash` is **intra-process pure** (deterministic for the entire process lifetime and callable from pure `fn`, but not stable across separate runs or platforms—do not persist `hash()` values to disk). For `f32`/`f64`, `-0.0` is canonicalized to `+0.0` and all `NaN` payloads canonicalize to a single quiet-`NaN` bit pattern so `a == b => hash(a) == hash(b)`.
   - **Records, Variants, Fixed-Size Arrays:** Compiler automatically derives structural hashing field-by-field / tag+payload.
   - **Custom Override (`Hashable`):** Any nominal `type` or `opaque type` implementing the `Hashable` interface overrides the built-in `hash(x)` dispatch (and must maintain consistency with `Eq`: `a == b => hash(a) == hash(b)`); an `opaque type` without `Hashable` cannot be hashed outside its defining module (preserving encapsulation).

2. **Structural `==` / `!=` (`Eq`) & Ordering (`Ord`):**
   - `==` and `!=` compare primitives, records, variants, tuples, and fixed arrays structurally by default. Any nominal `type` or `opaque type` implementing `Eq` (`fn eq(self, other: Self) -> Bool`) overrides `==`/`!=` (required for external equality on `opaque type`).
   - `<`, `<=`, `>`, `>=` are built-in for numerics, `Char`, and `Str`, and extensible to nominal types via `Ord` (`fn cmp(self, other: Self) -> [#Less | #Equal | #Greater]`).

3. **`to_str(value) -> Str` (Universal Printability & Interpolation):**
   - **Every value of every type is printable** via `to_str(x)` / `x.to_str()`, `io.println(x)`, and `"{x}"` string interpolation (no format-specifier micro-language inside `{...}`; use helper methods for padding/precision):
     - **Primitives & `null`:** Formatted naturally (`42`, `3.14`, `true`, `'❤'`, `()`, `null`).
     - **Fixed-Size Arrays:** `"[1, 2, 3]"`.
     - **Nominal & Structural Records:** `"User { name: \"Ada\", score: 100 }"` (nominal) / `"{ name: \"Ada\", score: 100 }"` (anonymous structural).
     - **Nominal Newtypes / ADTs & Structural `#Tag` Variants:** `"UserId(42)"`, `"Shape(#Circle(3.0))"`, `"#Ok(42)"`, `"#Empty"`.
     - **Functions / Closures:** `"<fn parse_bonus>"` / `"<closure>"` (via runtime `Meta`).
     - **Custom Override (`Display`):** Any nominal `type` or `opaque type` implementing `Display` (`fn to_str(self) -> Str`) overrides the default representation everywhere (`to_str(x)` and `"{x}"`). An `opaque type` without `Display` defaults to `"<module::TypeName>"` to preserve encapsulation.

```blowfish
let h1 = hash(42)
let h2 = hash({ name: "Ada", coords: [1, 2, 3] })
let h3 = hash(#Ok("ready"))

let msg = "User={ { name: "Ada", ok: true } }, res={#Ok(42)}, none={null}"
```

#### Standard CoW Collections (`Vec[T]`, `Map[K, V]`) & Explicit Heap Box (`RawVal[T]`)
Rather than exposing raw unmanaged memory buffers, Blowfish provides runtime-backed, Perceus-CoW collections in `std::collections` alongside a single-value heap box in `std::mem` (all backed by `mimalloc` with thread-local size-class slabs and 1.5x geometric growth to minimize heap fragmentation):

1. **`Vec[T]` (Growable Perceus CoW Vector, `std::collections::Vec`):**
   - Contiguous runtime-managed Perceus buffer (`{ rc: i64, cap: usize, init_len: usize, data: T[cap] }`), quantized to `mimalloc` size classes with 1.5x growth (min capacity 4).
   - **Creation & Capacity:** `Vec.new[T]()`, `Vec.with_capacity[T](cap: usize)`, `v.len()`, `v.cap()`, `v.is_empty()`, `v.shrink_to_fit(mut self)`.
   - **Mutation (In-Place when `rc == 1`, automatic CoW when `rc > 1`):** `v.push(mut self, item: T)`, `v.pop(mut self) -> [#Ok(T) | #Empty]`, `v.swap_remove(mut self, idx: usize) -> [#Ok(T) | #OutOfBounds]`, `v[idx] = val`, `v.clear(mut self)`.
   - **Reading & Iteration:** `v.get(idx: usize) -> T?`, `v.try_get(idx: usize) -> [#Ok(T) | #OutOfBounds]` (unambiguous for `Vec[Int?]`), `v[idx] -> T`, and `for item in v` (CoW snapshot iteration: `iter()` `dup`s the buffer handle so mutating `v` inside the loop CoW-clones `v` while the loop finishes iterating the original immutable snapshot).
2. **`Map[K: Hashable + Eq, V]` (Perceus CoW Hash Map, `std::collections::Map`):**
   - Uses Blowfish's intra-process SipHash-1-3 (`hash`) and `Eq` (`==`), supporting `Map.new()`, `m.insert(mut self, k, v)`, `m.remove(mut self, k) -> [#Ok(V) | #Missing]`, `m.get(k) -> V?`, `m.try_get(k) -> [#Ok(V) | #Missing]`, `m[k]`, and `m[k] = v`.
3. **`RawVal[T]` (Single-Value Perceus Heap Box, `std::mem::RawVal`):**
   - Optional explicit heap cell `{ header: i64, value: T }` (`RawVal[T]?` uses the `0x0` null-pointer niche; recursive nominal ADTs/records are also automatically Perceus-boxed by the compiler):
   - `RawVal.alloc(val: T) -> RawVal[T]`, `cell.read() -> T`, `cell.write(mut self, val: T)` (mutates in-place when thread-local strong-unique—`header == 1`, or sidecar attached with thread-local `strong_rc == +1` so single-thread `Weak[RawVal[T]]` observers see updated values—and automatically CoW-clones when `strong_rc > 1` or cross-thread shared `strong_rc < 0`, preventing reference cycles and data races), `cell.into_inner(self) -> T`, `cell.clone() -> RawVal[T]`.
4. **`Weak[T]` (Swift-Style Sidecar Weak Reference, `std::mem::Weak`):**
   - Separate, explicit non-owning weak reference backed by a lazily allocated 24-byte `SideTableEntry` (zero overhead on objects that never have weak references; zero new grammar keywords):
   - **Allowed Targets (`T`):** Non-null, guaranteed heap-boxed types: `RawVal[U]`, `Str`, `Bytes`, `Vec[U]`, `Map[K, V]`, `dyn Interface`, and `Thread[Msg, Ret]`. (Small/unboxed types wrap explicitly in `RawVal[U]`; OS handles `File`/`Socket`/`ChildProcess` and `RawPtr` are excluded so `Weak` can never smuggle concurrent OS-handle aliases across threads.)
   - **API:** `Weak.new(val: T) -> Weak[T]`, `w.upgrade() -> T?` (returns `null` once all strong references drop; unambiguous because `T` is non-null), `w.is_alive() -> Bool` (advisory).
   - **Lifetime:** Perceus may release the last strong owner after its final use, before the end of its lexical scope. Use the owner after an upgrade when the upgrade must succeed. A successful upgrade itself owns one strong reference.
   - **Identity & Structural Ops:** `w1 == w2` and `hash(w)` compare sidecar/immortal pointer identity (plus `offset`/`len` for `Weak[Bytes]`), remaining consistent even after the referent is freed; `to_str(w)` formats as `"<Weak: alive>"` or `"<Weak: dead>"`. `Weak[T]?` uses the `0x0` null-pointer niche.

```blowfish
use std::mem::{RawVal, Weak}

// Weak cache entry (Bytes freed immediately when strong refs drop — no zombie memory!)
let payload = Bytes.from("large cached payload")
let cached: Weak[Bytes] = Weak.new(payload)
let hit = cached.upgrade()
let payload_len = payload.len()  // Keep the owner live across the upgrade.
if hit != null {
    io.println("Cache hit: {hit.len()} bytes")
}

// Single-threaded RawVal observer (in-place write when thread-local strong_rc == 1!)
let mut box_val = RawVal.alloc(10)
let obs: Weak[RawVal[Int]] = Weak.new(box_val)
box_val.write(20)
let seen = obs.upgrade()           // RawVal[Int]? -> reads 20!
let current = box_val.read()       // Last strong use follows the upgrade.

// Recursive binary tree node using `RawVal` + optional fields (`0x0` niche!)
type TreeNode[T] = {
    value: T,
    left?: RawVal[TreeNode[T]],
    right?: RawVal[TreeNode[T]],
}

fn leaf[T](v: T) -> RawVal[TreeNode[T]] {
    RawVal.alloc(TreeNode { value: v })
}

let mut nums = Vec.with_capacity[Int](8)
nums.push(10)
nums.push(20)
let first = nums.try_get(0)        // [#Ok(Int) | #OutOfBounds]
```

#### `Bytes`: Zero-Copy Sliceable, CoW-Mutable Binary Buffers
`Bytes` is a first-class 24-byte value handle `{ buf: ptr, offset: usize, len: usize }` (unboxed on stack/registers; `Bytes?` uses the `buf == 0x0` null-pointer niche with zero overhead) backed by an internal Perceus byte buffer `{ rc: i64, cap: usize, init_len: usize, data: u8[cap] }`. It combines **$O(1)$ zero-copy slicing** for parsers/networking with **Perceus Copy-on-Write (CoW) mutation** when bound as `mut`:

- **Creation & Literals:**
  - `b"\x89PNG\r\n"` — static `.rodata` buffer (`rc == 0` immortal sentinel, zero heap allocation).
  - `Bytes.new()` / `Bytes.with_capacity(cap: usize)` — empty unique buffer (`rc == 1`, `offset == 0`).
  - `Bytes.from(s: Str)` / `s.to[Bytes]()` — explicit conversion from UTF-8 `Str`.
  - `Bytes.from(arr: [u8; N])` / `arr.to[Bytes]()` — copy all N bytes into an independent buffer.
  - `b.try_to_array[N]() -> [#Ok([u8; N]) | #LengthMismatch]` — for a compile-time `usize` length N, copy the visible view into an independent array if `b.len() == N`. Both shorter and longer views fail. N may be zero or a const generic parameter. Both directions take O(N) time on success.
  - `Bytes.from(v: Vec[u8])` — explicit conversion from a byte vector (zero-copy when `rc == 1`).
- **Reading, Iteration & Endian Decoding:**
  - `b.len() -> usize`, `b.is_empty() -> Bool`.
  - `b.get(idx: usize) -> u8?` (safe nullable access) and `b[idx] -> u8` (bounds-checked; traps on out-of-bounds).
  - `for byte in b { ... }` — implements `Iterable` (`Item = u8`).
  - Typed binary readers (bounds-checked): `b.read_u16_be(off)` / `read_u16_le`, `read_u32_be` / `read_u32_le`, `read_u64_be` / `read_u64_le`, `read_f32_be` / `read_f64_be`, returning `[#Ok(T) | #OutOfBounds]`.
- **$O(1)$ Zero-Copy Slicing & Compaction:**
  - `b.slice(range) -> [#Ok(Bytes) | #OutOfBounds]` — accepts `lo..hi`, `lo..=hi`, `lo..`, `..hi`, `..=hi`, or `..` and returns a new `Bytes` sharing the same backing buffer (single non-atomic `dup`, adjusted `offset` and `len`; zero memory copy).
  - `b.compact() -> Bytes` — copies `[offset .. offset + len]` into an exact-size `rc == 1` buffer (useful before storing a tiny slice long-term to release a large backing buffer).
- **Value-Semantic CoW Mutation (on `mut Bytes`):**
  - `b[idx] = byte`, `b.push(byte: u8)`, `b.append(other: Bytes)`, `b.write_u16_be(v)`, `b.write_u32_be(v)`, `b.write_u64_be(v)`, `b.clear()`, `b.truncate(new_len)`.
  - **In-Place vs. CoW Rule:** If `b.buf.rc == 1` (thread-local unique) and `b.offset == 0 && b.len == b.buf.init_len`, mutation executes **in-place** (with 1.5x growth when needed, and `clear()`/`truncate(new_len)` updating `b.buf.init_len` in-place so subsequent `push`/`append` stays unique). If `b.buf.rc != 1` (locally shared `rc > 1`, cross-thread shared-immutable `rc < 0`, or `.rodata` `rc == 0`) or `b` is a sub-slice (`offset > 0` or `len < init_len`), Perceus automatically **CoW-clones** only `[offset .. offset + len]` into a fresh thread-local `rc == 1`, `offset == 0` buffer before mutating—preventing aliasing bugs across sibling slices and threads.
  - **CoW Snapshot Iteration Guarantee:** Mutating a `mut Bytes` (or `mut Vec[T]`) inside a `for` loop iterating over itself is completely safe and never invalidates the iterator: `iter()` holds a Perceus-`dup`ped reference to the original buffer (`rc != 1`), so the first mutation inside the loop CoW-clones the mutated binding while the loop finishes iterating over the original immutable snapshot.
- **String Conversion & Thread Transfer:**
  - `s[i]` reads a zero-based `Char` and panics on an invalid index. `s.get(i)` returns `Char?` instead. A `mut` binding permits replacing the string, while individual characters remain immutable.
  - `s.slice(range)` returns `[#Ok(Str) | #OutOfBounds]` using scalar offsets. All six range forms work as for `Bytes.slice`. Use `Bytes.from(s)` for byte offsets.
  - `for c in s`, `s.iter()` and `s.chars()` visit Unicode scalars in order. Iteration is linear and uses a UTF-8 byte cursor. Repeated random indexing can be quadratic. `s.byte_len()` and `s.is_empty()` take constant time and `s.len()` scans the string.
  - `s.char_count()` is equivalent to `s.len()`. `s.bytes()` yields `u8`. `s.char_indices()` yields `(usize, Char)` pairs with UTF-8 byte offsets. `s.is_char_boundary(i)` tests a byte offset, including the end, in constant time.
  - `s.to_lowercase()` and `s.to_uppercase()` apply Unicode case mapping to the whole string. `c.is_whitespace()` tests the Unicode White_Space property of a `Char`.
  - `s.parse[Int]()` and `s.parse[Float]()` are equivalent to `Int.parse(s)` and `Float.parse(s)`, respectively.
  - [String operations in the manual](docs-template/text.md) cover the `std::str` helpers. Search results and substring bounds use scalar indexes. Literal patterns accept `Str` and `Char` through the `Pattern` interface.
  - `Str.from_utf8(b: Bytes) -> [#Ok(Str) | #InvalidUtf8(usize)]` — validates UTF-8 explicitly (returns failing byte index on error).
  - Sending `Bytes` to another thread (`spawn` / `worker.send(b)`) is **always $O(1)$ zero-copy**: if `b.buf.rc == 1` it transfers staying thread-local non-atomic; if `b.buf.rc > 1` it promotes `b.buf` to shared-immutable (`rc < 0`) so any number of threads can read slices concurrently with zero bytes copied until mutated.

```blowfish
effect fn parse_and_build_packet(raw: Bytes) -> [#Ok(Bytes) | #OutOfBounds | #InvalidUtf8(usize)] {
    // O(1) zero-copy slicing over incoming socket/file bytes
    let magic = raw.slice(0..4)?
    let payload_len = raw.read_u32_be(4)?
    let body = raw.slice(8..(8 + payload_len))?
    let title = Str.from_utf8(body)?

    // In-place CoW building on a unique `mut Bytes` (zero extra allocations)
    let mut out = Bytes.with_capacity(64)
    out.append(magic)
    out.write_u32_be(title.len().trunc_to_u32())
    out.append(Bytes.from(title))
    #Ok(out)
}
```

### 3.2 Nullability (`T?` & `null`) and Perceus RC
Blowfish eliminates null-pointer crashes while keeping absence ergonomic and orthogonal:
- **Non-Null by Default:** Every type `T` is non-null.
- **Nullable Supertype `T?`, Bare `null` & Idempotent Flattening (`T?? == T?`):** For every type `T`, `T?` is the flat union supertype of `T` and `Null` (`T <: T?`, `Null <: T?`, and `(T?)? == T?`). Any `T` automatically widens to `T?`, and bare `null` infers an unconstrained nullable type `?T?` (so `let mut x = null; x = 42` infers `Int?`, and `join(i16, Null) = i16?`; numeric widening does not implicitly coerce `i16?` to `i32?`).
- **Replaces `Option[T]`:** Standard APIs return `T?` instead of `[#Some(T) | #None]`, reserving `#Tag` variants for multi-case ADTs, typed errors (`[#Ok(T) | #Overflow]`), and unambiguous container lookups when `T` may itself be nullable (e.g., `Vec.try_get(idx) -> [#Ok(T) | #OutOfBounds]` alongside convenient `Vec.get(idx) -> T?`).
- **Perceus RC Semantics:** Assigning `x = null` **decrements `x`'s old reference count** (freeing the allocation immediately if `rc` reaches `0`) and stores the `null` sentinel (`0x0`, no heap allocation / effective `rc == 0`).
- **Zero-Overhead Representation:** Perceus-managed heap types (`Str?`, `Bytes?`, `Vec[T]?`, `Map[K, V]?`, `RawVal[T]?`, heap records) use the **`0x0` null-pointer niche** (zero extra tag bytes). Plain stack scalars (`Int`, `Float`) remain raw unboxed Cranelift values, while nullable scalars (`Int?`, `Float?`) use a compact `{ tag: u8, value: T }` layout.
- **Safe Narrowing & Smart-Cast Invalidation:** Accessing the inner `T` requires handling `null` via `??` (null-coalescing), `?.` (short-circuiting optional field/method chaining—skipping method evaluation when the receiver is `null`), `if x != null { ... }` / `x != null and ...` / early-return `if x == null { return ... }` (flow-sensitive smart-cast), or `match`. On a `mut` binding or mutable record field, any subsequent write or `mut` call on that place immediately **invalidates** its active smart-cast back to `T?`.

```blowfish
let mut cached: Str? = "expensive buffer"
cached = null                           // Decrements old RC (frees immediately if rc == 1), stores 0x0

let label = cached ?? "default"         // Str
if cached != null {
    io.println(cached)                  // Smart-cast: `cached` has type Str here
}
```

### 3.3 Nominal Types, Explicit Conversions & Row-Polymorphic Records/Variants

Blowfish combines **nominal named types** (for strong domain safety, unambiguous interface coherence, and zero accidental type conflation) with **static row polymorphism** (for flexible field reads across records and zero-boilerplate `#Tag` open errors).

#### Three Orthogonal Type Declarations (`type`, `opaque type`, `alias`)
1. **`type Name = ...` (Nominal Type — Public Representation):**
   - Always creates a **distinct nominal type**—whether wrapping a record (`type ServerConfig = { ... }`), a primitive/newtype (`type UserId = u64`), or a closed ADT (`type Shape = [#Circle(Float) | #Rect(Float, Float)]`).
   - Two nominal types are **never implicitly interchangeable**, even if they have identical underlying layouts (`UserId` ≠ `OrderId`, `User` ≠ `Admin`, and raw `{ host: "a" }` ≠ `ServerConfig`).
   - **Explicit Construction & Functional Update:** Nominal records are constructed with `Name { ... }` and updated in-place (via Perceus FBIP) with `Name { ..old, field: val }`. Nominal newtypes and named ADTs are constructed with `Name(val)` and unwrapped explicitly via `.inner()` (when non-opaque).
2. **`opaque type Name = ...` (Encapsulated Nominal Type):**
   - Identical nominal identity, except its fields, constructor, and `.inner()` are **private to the defining module** (Section 3.4).
3. **`alias Name = ...` (Transparent Type Alias):**
   - Creates a pure synonym that is 100% interchangeable with its target type (e.g., `alias Int = i64`, `alias Result[T, E] = [#Ok(T) | #Err(E)]`).

#### Explicit Conversions (`From[S]` & `.to[T]()`)
Conversions between distinct nominal types are always explicit via the standard `From` interface and its built-in `.to[T]()` helper:

```blowfish
pub interface From[S] {
    fn from(src: S) -> Self
}

// Nominal newtypes & nominal records (all distinct types!)
type UserId  = u64
type OrderId = u64
type User    = { id: UserId, name: Str }
type Admin   = { id: UserId, name: Str }

impl From[User] for Admin {
    fn from(u: User) -> Admin {
        Admin { id: u.id, name: u.name }
    }
}

let uid = UserId(42)
let u   = User { id: uid, name: "Ada" }
// let a: Admin = u             // COMPILE ERROR: nominal mismatch (`User` vs `Admin`)
// let oid: OrderId = uid       // COMPILE ERROR: nominal mismatch (`UserId` vs `OrderId`)

let a1  = Admin.from(u)         // OK: explicit conversion via `From`
let a2  = u.to[Admin]()         // OK: ergonomic method form (`Target.from(x)`)
let raw: u64 = uid.inner()      // OK: explicit newtype unwrap
```

#### Nominal Records, Optional Fields & Row-Polymorphic Reads
Record types support **optional fields (`field?: T`)**:
- An optional field `port?: Int` has type `Int?` and may be omitted in record literals. A required nullable field `port: Int?` has the same value type `Int?` but **cannot** be omitted in record literals; writing syntactic `port?: Int?` is a compile-time redundancy error (whereas instantiating a generic `type Node[T] = { val?: T }` with `T = Int?` silently flattens `val` to `Int?`).
- **Unified absence:** Omitting an optional field is identical to providing `port: null` (no separate `undefined` concept).
- **Row-Lacks Constraints & Optional Row Matching:** Row unification enforces explicit **lacks constraints** (`r \ {host, port}`), statically preventing duplicate field names when extending or unifying rows. Passing a record that omits `port` completely (e.g., `{ host: "localhost", debug: true }`) into `fn f(cfg: { host: Str, port?: Int, ..r })` succeeds—monomorphization lowers `cfg.port` to constant `null`—whereas passing a record with a **conflicting type** for `port` (e.g., `{ host: "localhost", port: "bad" }`) is always a compile-time type error.
- **Row-Polymorphic Access on Non-Opaque Nominal Records:** While nominal types never implicitly convert to one another, a row-polymorphic function or `impl[r] Interface for { host: Str, ..r }` can access (and mutate via `mut`) the public fields of any **non-opaque** nominal record as well as anonymous records `{ host: "localhost" }`. Inside `impl[r] Interface for { ..., ..r }`, `{ ..self, ... }` preserves the concrete `Self` nominal type on non-opaque records (invariants belong strictly to `opaque type`, which never matches row-polymorphic parameters or row `impl`s). In free row-polymorphic functions without a `Self` target, `{ ..x, host: "new" }` produces an anonymous structural record.

```blowfish
type ServerConfig = {
    host: Str,
    port?: Int,          // optional: type Int?, defaults to null when omitted
    tls_cert?: Str,
}

let dev  = ServerConfig { host: "127.0.0.1" }
let prod = ServerConfig { host: "0.0.0.0", port: 443, tls_cert: "/etc/cert.pem" }

// Row-polymorphic function reading public fields of any nominal OR anonymous record
fn endpoint(cfg: { host: Str, port?: Int, ..r }) -> Str {
    let p = cfg.port ?? 8080
    cfg.host + ":" + p.to_str()
}

endpoint(dev)                                            // OK -> "127.0.0.1:8080"
endpoint(prod)                                           // OK -> "0.0.0.0:443"
endpoint({ host: "localhost", port: 9000, debug: true }) // OK -> "localhost:9000"

// Functional nominal record update (reuses allocation in-place via Perceus when rc == 1)
let updated = ServerConfig { ..dev, port: 3000 }
```
*(Note: To update a concrete nominal record outside a `Self`-returning row `impl`, use its nominal constructor `ServerConfig { ..dev, ... }`.)*

#### Nominal ADTs & Sigil-Prefixed Row-Polymorphic Variants (`#Tag`)
Variant tags are prefixed with `#` (`#PascalCase`), unambiguously distinguishing variant constructors from types, interfaces, variables, and `.` field/method chains in the lexer and parser:
- **Open Structural Variants (`[#Tag(...) | ..r]`):** Used for composable, zero-boilerplate error propagation (`?`) and anonymous sum types. Transparent names use `alias`.
- **Closed Nominal ADTs (`type Name = [#A(...) | #B(...)]`):** Create a distinct nominal sum type wrapped with `Name(#A(...))` for domain models and interface implementations.

```blowfish
// Transparent alias for open/closed structural Result
alias Result[T, E] = [#Ok(T) | #Err(E)]

// Nominal ADT (distinct nominal type; supports `impl Interface for Shape`)
type Shape = [ #Circle(Float) | #Rect({ w: Float, h: Float }) ]

let c = Shape(#Circle(3.0))

// Open structural variant return (inferred: fn(Str) -> [#Ok(Int) | #Empty | #InvalidInt(Str)])
fn parse_port(raw) {
    if raw == "" {
        #Empty
    } else {
        match Int.parse(raw) {
            #Ok(n)         => #Ok(n)
            #InvalidInt(s) => #InvalidInt(s)
        }
    }
}

// Exhaustive pattern matching
fn describe(res) {
    match res {
        #Ok(port)      => "Port: " + port.to_str()
        #Empty         => "No port specified"
        #InvalidInt(s) => "Bad port: " + s
    }
}
```

**Typo Safety:** The compiler warns (error under strict mode) if a structural variant tag is constructed in a module and never matched anywhere, and `pub fn` may annotate a closed return type to seal the variant set explicitly.

**Compilation Strategy:** Row-polymorphic functions are **monomorphized** per concrete nominal or anonymous record/variant layout (zero runtime dictionary lookup overhead in generated Cranelift code).

### 3.4 Encapsulation via `opaque type` + `interface`
Unlike a regular nominal `type` (whose fields, constructor, and `.inner()` are visible wherever the type is public), Blowfish uses **`opaque type`** together with **`interface`** for module-level encapsulation:
- Inside the defining module, an `opaque type` behaves like a regular nominal type (direct field access, nominal construction `Account { ... }`, and functional updates).
- Outside the defining module, the underlying representation is completely hidden—external code cannot read fields (not even via row-polymorphic `{ id: u64, ..r }`), cannot construct it directly, and can only interact through public functions and `interface` implementations.
- Interfaces use **static dispatch (monomorphized)** by default, with opt-in dynamic dispatch via `dyn Interface`.
- **Coherence (Ordered Orphan Rule), Associated Types & Row-Polymorphic `impl`s:**
  - **Ordered Orphan Rule (RFC-2451 Style):** An `impl Interface[A, ...] for SelfType` is coherent iff the current bundle defines `Interface`, **or** a local nominal type appears in `(SelfType, A, ...)` **strictly before** any uncovered generic type parameter (e.g., `impl From[LocalUserId] for Str` is valid because `Str` is concrete and `LocalUserId` is local; blanket `impl[T] From[LocalUserId] for T` is **rejected** because uncovered `T` precedes `LocalUserId`, preventing cross-bundle overlap with `impl[S] From[S] for ForeignBar`). Impls accessing private fields of an `opaque type` must reside in its defining module.
  - **Row-Polymorphic `impl`s & Associated-Type Soundness:** Row-polymorphic impls (`impl[r] Interface for { name: Str, ..r }`) must reside in the bundle defining `Interface`. Overlapping nominal and row-polymorphic impls are permitted and dispatched **most-specific-first** (Section 3.6); incomparable ties are a compile-time ambiguity error. To preserve HM type soundness between Stage 2 and Stage 3, **overlapping specialized `impl`s cannot override associated types (`type Assoc`)** to a different type than the more-general `impl` (associated types in specialized impls must match identically). To preserve global coherence across module boundaries, an **`opaque type` never matches row-polymorphic `impl[r] Interface for { ... }`**, even inside its own defining module—it only satisfies an interface via an explicit `impl Interface for MyOpaqueType`.
- **Standard Indexing Interfaces (`Index` & `IndexMut`):** `x[idx]` and `x[idx] = val` lower directly for built-in `[T; N]` and `Bytes`, and desugar via `std::ops::{Index, IndexMut}` for stdlib/user collections (such as `Vec[T]` and `Map[K, V]`). `index_modify` moves the slot out in-place (`rc` stays `1`), avoiding $O(N)$ CoW clones on nested mutations like `grid[i].push(5)`:
  ```blowfish
  pub interface Index[Idx] {
      type Output
      fn index(self, idx: Idx) -> Self::Output
  }
  pub interface IndexMut[Idx]: Index[Idx] {
      fn index_set(mut self, idx: Idx, val: Self::Output)
      effect fn index_modify[R, e](mut self, idx: Idx, f: effect<e> fn(mut Self::Output) -> R) -> R
  }
  ```
- **Interface Method Effects:** A pure `fn` method in an `interface` requires strictly pure `impl`s. An `effect fn` method in an `interface` accepts either pure or effectful `impl`s (effect-polymorphic per concrete `impl` under static dispatch); when invoked on a generic `T` or open row `{ ..., ..r }`, Stage 2 always assigns a fresh effect variable `e` (never collapsing it to a general blanket/row `impl`'s effect row) and verifies concrete effect ceilings after Stage 3 specialization. For `dyn Interface` object safety, effectful methods must declare a closed effect ceiling (e.g., `effect<io, fs> fn`) so callers know the static upper bound.
- **Super-Interface Bounds:** An interface may require one or more super-interfaces (`pub interface IndexMut[Idx]: Index[Idx]`). Implementing a sub-interface requires the type to also implement all of its super-interfaces, and a generic bound `T: IndexMut[usize]` automatically implies `T: Index[usize]`.
- **Default Methods:** Interfaces may supply default method implementations that implementors inherit or override (effectful default methods attribute their direct effects to the interface's defining bundle in `bf audit`).

```blowfish
pub opaque type Account = { id: u64, balance: Int }

pub interface Ledger {
    fn balance(self) -> Int
    fn deposit(mut self, amount: Int)

    // Default method implementation
    fn is_empty(self) -> Bool {
        self.balance() == 0
    }
}

pub interface Hashable {
    fn hash(self) -> u64
}

pub fn new_account(id: u64) -> Account {
    Account { id: id, balance: 0 }
}

impl Ledger for Account {
    fn balance(self) -> Int { self.balance }
    fn deposit(mut self, amount: Int) {
        self.balance = self.balance + amount
    }
}

impl Hashable for Account {
    fn hash(self) -> u64 { hash(self.id) }
}

// Static dispatch (monomorphized, zero-cost)
fn bucket[T: Hashable](item: T, size: u64) -> u64 {
    item.hash() % size
}

// Opt-in dynamic dispatch (vtable + Perceus RC pointer)
effect fn log_all[const N: usize](items: [dyn Hashable; N]) {
    for item in items {
        io.println(item.hash().to_str())
    }
}
```

### 3.5 Pattern Matching (`match`) & Row Narrowing
`match` is an exhaustive expression supporting a compact, orthogonal pattern language:
- **Literals & `null`:** `0`, `"hi"`, `true`, `null`
- **Bindings & Wildcard:** `x`, `_`
- **Sigil Variants:** `#Ok(v)`, `#InvalidInt(s)`, `#Empty`
- **Nominal Records, Newtypes & ADTs:** `ServerConfig { host, port: p, .. }`, `UserId(raw)`, `Shape(#Circle(r))`
- **Structural Records:** `{ host, port: p, .. }` (`..` ignores unspecified fields in row-polymorphic records and matches public fields of non-opaque nominal records)
- **Fixed-Size Arrays:** `[first, second, ..rest]`
- **Or-Patterns:** `#Empty | #Timeout => ...`
- **Guards:** `#Ok(n) if n > 0 => ...` (guarded arms do not count toward exhaustiveness by themselves)
- **Open-Variant Row Narrowing:** A catch-all binding `other => ...` narrows `other`'s static type to **only the remaining unmatched variant tags**, making multi-stage error handling effortless:

```blowfish
// Input type: [#Ok(Int) | #Empty | #InvalidInt(Str)]
// Output type: [#Ok(Int) | #InvalidInt(Str)]  (#Empty has been statically eliminated!)
fn default_on_empty(res) {
    match res {
        #Empty => #Ok(8080)
        other  => other
    }
}

fn inspect_cfg(cfg: { host: Str, port?: Int, ..r }) -> Str {
    match cfg {
        { host: "localhost", port: null, .. } => "local default"
        { host, port: p, .. } if p != null    => host + ":" + p.to_str()
        { host, .. }                          => host + ":80"
    }
}
```

### 3.6 Method Calls, Associated Functions, In-Out `mut`, UFCS & Most-Specific Dispatch
1. **Associated Functions (`fn Type.name`):**
   - Constructors and type-scoped static functions (e.g., `Vec.new[Int]()`, `Int.parse(raw)`, `Bytes.with_capacity(64)`) are declared in the defining module with flat qualified syntax `pub fn Vec.new[T]() -> Vec[T] { ... }`—avoiding extra `impl Type { ... }` nesting while preventing name collisions when multiple types share one module. Interface methods without `self` (e.g., `Admin.from(u)`) are also invoked via `Type.method(...)`.
2. **In-Out `mut` Desugaring, Disjoint Places & Nested CoW Paths:**
   - A function or interface method with a `mut self` parameter (e.g., `fn push[T](mut self: Vec[T], item: T)`) can only be invoked on a `mut` binding/place (`let mut v = Vec.new(); v.push(1)` — method receiver omits `mut` at the call site).
   - Non-`self` `mut` parameters (in both regular Blowfish functions and `extern "C"` functions, e.g., `fn translate(mut p: Point, dx: f64, dy: f64)`) **require an explicit `mut` keyword at the call site** (`translate(mut p, 3.0, 4.0)`) so in-out mutations are immediately visible to humans and LLMs.
   - **Disjoint-Place Aliasing Check:** Within a single call or assignment, passing overlapping mutable places as two `mut` arguments (e.g., `swap(mut v, mut v)` or `merge(mut a.b, mut a)`), or mutating place `P` inside any sibling argument or RHS of a call/assignment already taking `mut P` (e.g., `foo(mut b, { b.push(1); 0 })` or `v[0] = { v.push(9); 42 }`), is a **compile-time error** (preventing lost write-backs without needing a borrow checker). Passing the same binding once as `mut` and once as read-only (`append(mut b, b)`) is safe and allowed (the read copy is `dup`'d first, triggering CoW).
   - **Nested `Place` Path-Copy CoW Lowering:** Mutating a nested place (`state.grid[i].push(5)` or `a.b.c = 10`) lowers in Stage 4 to root-to-leaf CoW uniqueness enforcement (using `IndexMut::index_modify` for user/stdlib collections), moving the inner slot out (preserving `rc == 1`), applying the mutation, and writing the updated value back along the path.
   - At lowering time, in-out `mut` transfers `v` into the callee and writes the updated value back alongside the return value (`(v, ret) = push(v, 1)`).
3. **Uniform Function Call Syntax (UFCS), Cross-Module Overload Merging & Tier Order:**
   - When resolving `x.foo(a, b)`, the compiler checks in strict tier order:
     1. Record field `x.foo` (if `x` is a non-opaque record containing a callable field `foo`).
     2. In-scope `interface` method `foo` implemented for `x`'s concrete type (resolved **most-specific to least-specific**).
     3. In-scope free function `foo(x, a, b)` via UFCS, including overloaded `fn foo` definitions (resolved **most-specific to least-specific** by receiver / first-parameter signature in **lexical scope**).
   - Importing two `fn`s of the same name from different modules with **distinct** receiver signatures merges them into the local UFCS overload set; importing two `fn`s with **identical** receiver signatures is a compile-time collision error (resolve with `use mod::foo as bar`).
4. **Most-Specific-to-Least Row Dispatch (Strict Subsumption Partial Order):**
   - Both `impl Interface[A, ...] for SelfType` specializations (ordered by the product partial order over `(SelfType, A, ...)`) and overloaded free functions (`fn foo(self, ...)`) are ordered by **strict type subsumption** (`A` is more specific than `B` iff every concrete type accepted by `A` is also accepted by `B`, and not vice versa):
     1. **Exact nominal type** (`Admin`)
     2. **Closed structural record** (`{ name: Str, role: Str }`)
     3. **More-specific open row** (`{ name: Str, role: Str, ..r }` beats `{ name: Str, ..r }`; required field `port: Int` beats optional `port?: Int`; concrete field type `Int` beats generic `T`)
     4. **Less-specific open row** (`{ name: Str, ..r }`)
     5. **Unconstrained generic / blanket** (`[T]`)
   - **Compile-Time Ambiguity Error on Incomparable Ties:** Because specificity is a partial order, if two matching candidates are incomparable (e.g., `{ name: Str, age: Int, ..r }` vs `{ name: Str, role: Str, ..r }` called with `{ name: "Ada", age: 30, role: "admin" }`), the compiler **always rejects the call with an ambiguity error** rather than silently breaking ties by declaration order or field count. Resolve by adding a more specific signature (`{ name, age, role, ..r }`) or calling explicitly via qualified path/interface.
   - **Stage 2 Lexical UFCS vs Stage 3 Monomorphized `interface` Dispatch:**
     - **Interface methods (`impl Interface for ...`):** Stage 2 checks the interface signature & effect row (keeping Stage 2 HM type/effect inference 100% deterministic!), and Stage 3 monomorphizes row-polymorphic helpers (`fn log(x: { name: Str, ..r }) { x.describe() }`) per concrete caller type (`Admin`, `{ name, role, id }`, etc.), dispatching to the **most specific** `impl`—guaranteeing identical dispatch whether called directly, through a cross-module row-polymorphic helper, or via a `dyn Interface` vtable.
     - **Overloaded free UFCS functions (`fn greet`):** Resolved in **Stage 2** within the **lexical scope** of the call site using the known static receiver type (so overloads may have distinct return types or effects without breaking Stage 2 HM/effect inference). For open cross-module specialization inside generic helpers, declare an `interface`. Referencing an overloaded free function without a call receiver (e.g., `let f = greet` or `meta.info(greet)`) requires explicit type disambiguation when multiple overloads are in scope.

```blowfish
pub interface Describable {
    fn describe(self) -> Str
}

// 1. Most specific: exact nominal type
impl Describable for Admin {
    fn describe(self) -> Str { "Admin: " + self.name + " (" + self.role + ")" }
}

// 2. More-specific open row (requires `name` and `role`)
impl[r] Describable for { name: Str, role: Str, ..r } {
    fn describe(self) -> Str { self.name + " [" + self.role + "]" }
}

// 3. Least-specific open row (requires `name` only)
impl[r] Describable for { name: Str, ..r } {
    fn describe(self) -> Str { self.name }
}

// Overloaded free UFCS functions follow the exact same specificity order:
fn greet(entity: { name: Str, role: Str, ..r }) -> Str {
    "Hello, " + entity.role + " " + entity.name
}
fn greet(entity: { name: Str, ..r }) -> Str {
    "Hello, " + entity.name
}

// Monomorphized concrete `interface` dispatch vs Stage 2 lexical UFCS dispatch:
fn log_entity(x: { name: Str, ..r }) -> Str {
    x.describe()       // Dispatched via `Describable` interface per concrete caller type!
}

let a  = Admin { name: "Ada", role: "root" }
let r1 = { name: "Bob", role: "editor", active: true }
let r2 = { name: "Eve", score: 10 }

log_entity(a)    // describe -> Admin (#1)
log_entity(r1)   // describe -> { name, role, ..r }
log_entity(r2)   // describe -> { name, ..r }
a.greet()        // Stage 2 lexical UFCS -> { name, role, ..r }
r2.greet()       // Stage 2 lexical UFCS -> { name, ..r }

// Ambiguity error example (incomparable rows):
// fn tag(x: { name: Str, age: Int, ..r }) -> Str { ... }
// fn tag(x: { name: Str, role: Str, ..r }) -> Str { ... }
// { name: "Ada", age: 30, role: "root" }.tag()  // COMPILE ERROR: ambiguous row dispatch
```

### 3.7 Closures & Capture Semantics
Closures reuse the exact same function syntax (`fn(x) { ... }` for pure, `effect fn(x) { ... }` for effectful)—no separate `|x|` lambda syntax:
- **Uniform Immutable Value-Capture:** Single-thread closures capture outer bindings by Perceus RC value (`dup` on capture, `drop` when the closure is freed). Because Blowfish has no affine types, closures have one uniform repeatable `fn` type with zero `Fn`/`FnOnce` split.
- **No Mutable Outer Captures:** If a closure references an outer `mut` local variable, it captures an **immutable CoW snapshot** of its value at closure-creation time. Attempting to mutate an outer `mut` variable from inside a closure is a **compile-time error** (use a `for`/`while` loop or return an updated value instead).
- **Guarantee:** Forbidding shared mutable capture cells guarantees closures can **never** create Perceus reference cycles (e.g., a closure capturing a mutable cell pointing back to itself).
- **Cross-Thread Captures:** `spawn` / `try_spawn` bodies capture outer bindings with the exact same immutable CoW snapshot semantics (zero `move`/`copy` syntax required; promoted transparently via Biased Perceus RC—see Section 4.1).

```blowfish
let scale = 10
let mul = fn(x) { x * scale }                  // Pure closure capturing `scale`
let log_val = effect fn(x) { io.println(x) }   // Effectful closure (<io>)
```

### 3.8 Runtime Metadata (`std::meta` — Type, Name & `///` Docs)
Type names, item names, and doc comments (`///`) are preserved past compilation into the binary's static read-only data (`.rodata`), enabling lightweight runtime type/name inspection, diagnostics, self-documenting CLIs, and REPL `:doc` with zero reflection boilerplate:

- **Attached Targets:** Values (including `dyn Interface` concrete types), functions (`fn`, `effect fn`), nominal types (`type`, `opaque type`), transparent aliases (`alias`), `interface`, interface methods, record fields, and modules (`//!`).
- **Static Zero-Cost Storage:** Metadata strings and `Meta` records are emitted lazily (only for items inspected via `meta.*` or `dyn` vtables) as **immortal static `.rodata` constants** (`header == 0`, zero heap allocation, zero startup cost; `dup`/`drop` skip immortal sentinels).
- **Introspection API (`std::meta`):**
  ```blowfish
  pub type Meta = {
      name: Str,          // short name: "User", "parse_bonus", "name"
      module: Str,        // defining module: "app::models"
      type_name: Str,     // canonical type: "User", "Int", "fn(Str) -> [#Ok(Int) | ...]"
      kind: [#Fn | #Type | #OpaqueType | #Alias | #Interface | #Field | #Module],
      doc: Str?,          // null if no `///` doc comment was written
  }

  /// Parses a positive bonus score from text.
  fn parse_bonus(raw: Str) { ... }

  effect fn show_help(item: dyn Hashable) {
      // Value-level & function-level inspection (resolves concrete type through `dyn Interface`!):
      let t:  Str  = meta.type_name(item)        // e.g. "Account"
      let n:  Str  = meta.name(parse_bonus)      // "parse_bonus"
      let d:  Str? = meta.doc(parse_bonus)
      let f:  Meta = meta.info(parse_bonus)      // { name, module, type_name, kind, doc }
      let v:  Meta = meta.info(item)             // Concrete runtime Meta for `item`

      // Compile-time type, alias, interface & field inspection via `[T]`:
      let user_type:  Str   = meta.type_name[User]()
      let user_info:  Meta  = meta.info[User]()
      let field_info: Meta? = meta.field_info[User]("name")
      let mod_info:   Meta  = meta.module_info()
      io.println("{f.name} ({f.type_name}): {d ?? \"(undocumented)\"}")
  }
  ```
- **Encapsulation & Transparent Aliases:** `meta.field_info[OpaqueType](...)` returns `null` outside `OpaqueType`'s defining module (preserving encapsulation). `meta.info[MyAlias]()` resolves the syntactic `alias` declaration before transparent alias expansion so `kind == #Alias` is preserved; passing a generic/row-polymorphic function (`meta.info(greet)`) inspects its unmonomorphized static descriptor.
- **Dynamic Dispatch Support:** Each `dyn Interface` vtable includes a pointer to the concrete type's static `Meta` descriptor so `meta.type_name(val)`, `meta.name(val)`, and `meta.info(val)` always report the concrete runtime type.
- **Release Size Escape Hatch:** Doc comments are **retained by default**; `--strip-docs` strips **only** `doc: Str?` strings (making `doc` return `null`) while keeping `name` and `type_name` intact so runtime inspection never breaks in stripped builds.

### 3.9 Generics & Polymorphism
Blowfish combines **Hindley-Milner automatic generalization**, **unambiguous square-bracket `[...]` generic syntax** (eliminating Rust's `<...>` turbofish ambiguity), and **zero-cost compile-time monomorphization**.

#### Unified `[...]` Generic Parameters
A single `[...]` parameter list handles all forms of static polymorphism:
- **Type parameters:** `fn swap[A, B](a: A, b: B)`
- **Interface bounds (`+` for multiple bounds):** `fn bucket[T: Hashable + Display](item: T, size: u64) -> u64`
- **Const generics (`const N: usize`) & `const` Declarations:** Compile-time integer constants for fixed-size arrays `[T; N]` (including valid zero-length `[T; 0]` arrays) and basic constant expressions (e.g., `[T; N + 1]`) evaluated with **checked arithmetic** at monomorphization time (overflow, underflow such as `[T; N - 1]` when `N == 0`, or division by zero fails compilation with `E_CONST_EVAL`). Top-level `const` items support scalars, `Str`/`Bytes`, and constant arrays/records/nominal values stored as immortal `.rodata` (`rc == 0`).
- **Row & effect variables:** Record rows (`..r`), variant rows (`| ..r`), and higher-order effect rows are generalized automatically by Hindley-Milner inference.

```blowfish
// Explicit type & interface bounds
fn bucket[T: Hashable + Display](item: T, size: u64) -> u64 {
    item.hash() % size
}

// Const-generic fixed-size array function with compile-time length arithmetic
fn prepend[T, const N: usize](head: T, tail: [T; N]) -> [T; N + 1] { ... }

// Full HM automatic generalization (annotations optional!)
// Inferred: fn[r](entity: { name: Str, ..r }) -> Str
fn greet(entity) {
    "Hello, {entity.name}"
}

// Call-site inference; explicit type args use `[T]` (no `::<>` turbofish)
let mut xs = Vec.new[Int]()
```

#### Inference vs. Explicit Annotations
- **Full HM Inference:** Local and private functions generalize automatically without annotations; explicit `[...]` and type signatures are optional on `pub fn` (though recommended on public boundaries for API stability and clear `Meta`).
- **Monomorphization & Perceus RC Synergy:** Stage 3 specializes every generic function, const-generic `[T; N]`, and row-polymorphic `{ name: Str, ..r }` per concrete call site. Field offsets become fixed byte offsets, and Perceus RC elides `dup`/`drop` completely for unboxed scalar `T` while emitting precise biased RC & `mark_shared` for heap `T`.
- **Opt-In Dynamic Dispatch:** Use `dyn Interface` whenever heterogeneous containers or a single non-monomorphized code path is preferred.
- **Compile-Time Restrictions:**
  - **No polymorphic recursion:** Recursive calls that construct infinitely growing type arguments (e.g., `fn f[T](x: T) { f(RawVal.alloc(x)) }`) are rejected at compile time because monomorphization would not terminate.
  - **Concrete FFI exports:** `extern "C"` functions cannot be generic and must export concrete monomorphized signatures.

---

## 4. Memory Model, Mutability & Concurrency (Biased Perceus RC)

Blowfish replaces Rust's borrow checker and lifetimes with **Biased Perceus Reference Counting** (Lean 4 / Koka style):

1. **Biased Signed RC with Lazy Sidecar Table (`header: i64`):** The compiler inserts `dup` (increment) and `drop` (decrement/free) operations in the custom Perceus IR so objects are freed deterministically right after their last strong use, while keeping **zero overhead on the single-thread hot path (`header > 0`)**:
   - **`header > 0` (`1, 2, 3, ...`):** **Thread-local inline non-atomic RC** (plain integer `+1`/`-1`, `is_unique` is `header == 1`).
   - **`header == 0`:** **Immortal static `.rodata` constant** (string/byte literals, `const` composites, `///` doc metadata)—skipped by `dup`, `drop`, and `mark_shared`.
   - **`header < 0 && (header & 1) == 0` (`-2, -4, -6, ...`):** **Cross-thread shared-immutable inline atomic RC** (`atomic_fetch_sub(2, Relaxed)` on `dup`, `atomic_fetch_add(2, AcqRel)` on `drop`, freeing when `-2 -> 0`). Values only enter this state when shared across threads.
   - **`header < 0 && (header & 1) == 1`:** **Swift-style Sidecar Table pointer** (`side_ptr = (header & 0x7FFF_FFFF_FFFF_FFFE) as *mut SideTableEntry`), lazily installed on the first `Weak.new(x)` (using a CAS loop if `x` is already shared-immutable; never uninstalled, eliminating ABA). When `strong_rc` hits `0`, the object's fields drop and the full object payload (`mi_free(obj_ptr)`) frees **immediately** (`obj_ptr = 0x0`, zero zombie memory); only the 24-byte `SideTableEntry` lives until `weak_rc == 0`.
2. **FBIP (Functional But In-Place) Reuse:** When a value is destructured or updated and `header == 1` (thread-local inline unique), Perceus reuses the existing heap allocation in-place with zero new allocation.
3. **Immutable by Default, Opt-in Value-Semantic `mut` (CoW) & `Weak` Interaction:**
   - Bindings and parameters are immutable by default.
   - Marking a binding `mut` allows rebinding and mutating fields/array elements.
   - **Copy-on-Write (CoW) Semantics:** Mutating a `mut` heap value checks `header == 1`. If `header == 1`, it mutates in-place in $O(1)$ with zero atomics; if `header != 1` (locally shared `header > 1`, cross-thread shared-immutable, `.rodata` `header == 0`, or sidecar-attached on `Bytes`/`Vec`/`Map`/records), Perceus allocates a fresh **thread-local `header == 1`** copy of the mutated node/buffer (structurally sharing unchanged children via `dup`!) and mutates the unique copy.
   - **`RawVal.write` In-Place Observer Rule:** Exclusively for `RawVal[T]`, `cell.write(val)` mutates in-place when `header == 1` **or** when a sidecar is attached with thread-local `strong_rc == +1` (so single-thread `Weak[RawVal[T]]` observers see updated values while remaining 100% cycle-free). If `strong_rc > 1` (aliased) or `strong_rc < 0` (shared across threads via `mark_shared`), `RawVal.write` automatically CoW-clones into a fresh `header == 1` cell to guarantee zero cycles and zero data races.

```blowfish
fn set_first(mut arr: [Int; 4], val: Int) -> [Int; 4] {
    arr[0] = val
    arr
}
```

**Key Guarantee — Cycle Freedom & Deterministic Perceus OS Handles:**
- **Cycle-Free Perceus Memory:** Because safe Blowfish has value-semantic `mut`, no shared mutable heap references, and no mutable closure captures, **reference cycles are impossible in safe Blowfish**. Perceus RC therefore guarantees deterministic, zero-leak destruction without a tracing GC, borrow checker, or affine type system.
- **Perceus-Refcounted OS Handles (`File`, `Socket`, `ChildProcess`):** Every OS handle is a standard opaque Perceus-refcounted object (`{ rc: i64, handle, closed: Bool }`). On a single thread, handles behave like normal values (duplicable via non-atomic `rc`, storable in `Vec`/`Map`, capturable by closures); when the last reference drops (`rc == 0`), Perceus deterministically closes the underlying OS handle. Calling `.close()` explicitly closes the OS handle early and marks `closed = true`, so any subsequent operation on an alias cleanly returns `#Closed` (zero double-close, zero use-after-close).

### 4.1 CoW Message-Passing OS-Thread Concurrency (`spawn`, `Thread[Msg, Ret]`, `Inbox[Msg]`, `Reply[R]`)
Blowfish uses **OS threads with typed bounded mailboxes** and **true lazy Copy-on-Write message passing**—there are **no** separate `Channel` types, fibers, locks, `move`/`copy` keywords, or shared mutable memory:

#### 1. Spawning Threads (`spawn` & `try_spawn`)
- **Mailbox Worker (`spawn(inbox) { ... }` / `spawn(inbox, cap: N) { ... } -> Thread[Msg, Ret]`):** Launches an OS thread with a **bounded** typed mailbox (default capacity `64`). The message type `Msg` is **inferred automatically** by Hindley-Milner row polymorphism from `inbox.recv()`'s `match` arms—no boilerplate `enum Msg` required!
- **Fork-Join Shorthand (`spawn { expr } -> Thread[Never, Ret]`):** Launches a compute OS thread without a mailbox (zero mailbox allocation).
- **Fallible Spawn:** `try_spawn { ... }` and `try_spawn(inbox, cap: N) { ... }` return `[#Ok(Thread[Msg, Ret]) | #SpawnFailed(Str)]`.

Mailbox capacity must be positive. An explicit `cap: 0` produces `#SpawnFailed` with `try_spawn` and traps with `spawn`. Use the fork-join shorthand for a worker without a mailbox. If inference leaves the message type unconstrained, it defaults to `Never`. An unconstrained reply payload defaults to `Unit`.

#### 2. Mailbox & Request-Reply Operations
- **`Thread[Msg, Ret]` (Send & Join Handle — Shareable Across Threads):**
  - `worker.send(msg) -> [#Ok(()) | #Closed]` — enqueues `msg` into `worker`'s bounded mailbox (blocks if full until space frees or the worker exits/closes).
  - `worker.try_send(msg) -> [#Ok(()) | #Full | #Closed]` — non-blocking send.
  - `worker.ask(fn(reply) { ... }) -> [#Ok(R) | #Closed | #NoReply]` — constructs a message carrying a fresh one-shot **`Reply[R]`** handle, sends it (blocking if full), and waits for the worker to invoke `reply.send(val)` (returning `#NoReply` immediately if the worker drops `reply` without replying, or `#Closed` if the mailbox is closed).
  - `worker.ask_timeout(ms: u64, fn(reply) { ... }) -> [#Ok(R) | #Timeout | #Closed | #NoReply]` — after the builder returns, one deadline covers both waiting for queue space and waiting for the reply.
  - `worker.close()` — closes the mailbox from the sender side (draining already-queued messages before `inbox.recv()` sees `#Closed`).
  - `worker.join() -> Ret` (and `worker.try_join() -> [#Ok(Ret) | #AlreadyJoined]`) — waits for the thread to exit and returns `Ret` zero-copy. Joining an already-joined handle traps with `AlreadyJoinedError` (exit `101`); self-joining or self-`ask`ing traps immediately with `DeadlockError` (exit `101`). Dropping the last `Thread[Msg, Ret]` without joining detaches the thread non-blockingly; returning from `main()` exits the process.
- **`Inbox[Msg]` (Thread-Confined Receiver):**
  - Strictly **thread-confined** to its owning `spawn(inbox)` thread (capturing `inbox` in a nested `spawn` or sending it in a message is a **compile-time error**—guaranteeing mailbox queues can never form `Inbox` reference cycles). Local aliases and synchronous helpers with explicit `Inbox[Msg]` parameters are allowed. Closures cannot capture the inbox. When a thread exits, its mailbox closes and drains remaining queued messages immediately.
  - `inbox.recv() -> [#Msg(Msg) | #Closed]` — blocks until a message arrives or the mailbox is closed and drained.
  - `inbox.try_recv() -> [#Msg(Msg) | #Empty | #Closed]` — non-blocking receive.
  - `inbox.recv_timeout(ms: u64) -> [#Msg(Msg) | #Timeout | #Closed]` — bounded wait.
- **`Reply[R]` (One-Shot Request-Reply Handle — Shareable Across Threads):**
  - `reply.send(val) -> [#Ok(()) | #AlreadyReplied | #CallerGone]` — fulfills the waiting `ask` / `ask_timeout` caller (can even be forwarded to another worker thread!). If a builder forwards the reply and the original enqueue fails, a later attempt to reply returns `#CallerGone`. Dropping all references to `Reply[R]` without calling `.send(...)` automatically wakes the caller with `#NoReply`.

#### 3. Lazy Cross-Thread CoW & Unique-Only OS Handles (`mark_shared`)
Whenever a value crosses a thread boundary (`spawn` capture, `worker.send`, `worker.ask`, `reply.send`, or thread return):
1. **Pure Data — True Zero-Copy CoW (`mark_shared`):**
   - **Unique fast path (`rc == 1`):** If Perceus liveness analysis transfers the sender's last reference and the graph is uniquely owned (`rc == 1`), it transfers **zero-copy staying thread-local non-atomic (`rc == 1`)**—zero atomic overhead even after crossing threads!
   - **Shared broadcast path (`rc > 1`):** If the sender still holds aliases, `mark_shared` walks any thread-local (`rc > 0`) nodes once, encoding the local count as `-(2 * rc)` (**shared-immutable atomic**) and stopping immediately at already-shared (`rc < 0`) or `.rodata` (`rc == 0`) subtrees. Broadcasting a large `Bytes`, `Vec`, or `Map` to 100 workers copies **0 bytes** (and sends 2..100 finish in **$O(1)$**)! If any receiving thread later mutates a `mut` copy, Perceus sees `rc != 1` and **CoW-clones lazily on write** into a fresh thread-local `rc == 1` node.
   - **Zero Data Races:** Shared-immutable nodes (`rc < 0`) are strictly read-only; mutation always CoW-clones first.
2. **OS Handles (`File`, `Socket`, `ChildProcess`) & `RawPtr[T]` — Unique-Only Transfer:**
   - Because OS handles mutate kernel state rather than pure CoW memory, they **cannot** be promoted to shared-immutable (`rc < 0`).
   - Passing an OS handle (or a composite value transitively containing one) across a thread boundary requires **exclusive ownership** (`internal_hits == rc`, zero external aliases on the sending thread): obvious same-scope aliases are rejected at compile time by Perceus liveness, and any remaining runtime alias traps fail-fast with **`AliasedHandleError`** (exit `101`). On success, the handle transfers zero-copy (`rc == 1`) to the receiving thread. Pure data values never contain OS handles and can **never** fail with `AliasedHandleError`.

```blowfish
// Typed bounded-mailbox worker; Msg inferred as `[#Hash(Bytes, Reply[u64]) | #Stop]`!
effect fn run_hasher(payload: Bytes) {
    let worker = spawn(inbox, cap: 64) {
        let mut processed = 0
        loop {
            match inbox.recv() {
                #Msg(#Hash(data, reply)) => {
                    // `data` is zero-copy shared-immutable CoW; mutating a `mut` copy clones lazily!
                    let _ = reply.send(hash(data))
                    processed = processed + 1
                }
                #Msg(#Stop) | #Closed => break processed
            }
        }
    }

    // Broadcast the same `payload` with zero bytes copied; `payload` stays usable here!
    if let #Ok(digest) = worker.ask(fn(reply) { #Hash(payload, reply) }) {
        io.println("Hash of {payload.len()} bytes = {digest}")
    }
    let _ = worker.send(#Stop)
    let count = worker.join()
    io.println("Processed: {count}")
}
```

---

## 5. Effect System & Error Handling

Blowfish separates **side effects** (tracked by the `effect` system) from **recoverable errors** (pure row-polymorphic variant values + `?` propagation).

### 5.1 Purity by Default & Signature-Level `effect fn`
- A function declared as `fn name(...)` (**without** `effect` in its signature) is **strictly pure** (`<>` empty effect row).
- Calling an `effect fn` from a pure `fn` is a **compile-time error**.
- Declaring `effect fn name(...)` marks the function as effectful in its signature. The compiler **infers the exact set of effects** automatically from the function body and inherits all effects from callees.
- Calling an `effect fn` from another function requires the caller to also be declared `effect fn`.

### 5.2 Built-in Side-Effect Catalog
Side effects are tracked as an inferred effect row `<e1, e2, ...>` over a compact built-in set:

| Effect Tag | Covers |
| :--- | :--- |
| `io` | Standard input/output (`stdin`, `stdout`, `stderr`), process exit (`io.exit`), environment variables |
| `fs` | Filesystem reads/writes/metadata |
| `net` | Network sockets, HTTP, DNS |
| `proc` | Spawning child OS processes and configuring stdio (`stdin`/`stdout`/`stderr`) |
| `time` | Wall-clock time, monotonic timers, sleep |
| `rand` | Non-deterministic randomness / OS entropy |
| `conc` | Spawning OS threads & bounded-mailbox message passing (`spawn`, `try_spawn`, `Thread`, `Inbox`, `Reply`) |
| `ffi` | Calling `extern "C"` / Rust FFI functions |

*(Optional explicit effect constraints on public APIs, e.g., `pub effect<io, fs> fn load(...)`, restrict the inferred row to at most the listed effects; bare `effect fn` accepts and infers any subset. Whole-bundle and transitive capabilities across all 8 effects are automatically reported as JSON by `bf audit`; see [RUNTIME.md](./RUNTIME.md).)*

```blowfish
// Pure function — inferred: fn(Int) -> Int
fn double(x) {
    x * 2
}

// Effectful function — inferred: effect<io> fn(Str) -> Unit
effect fn log_info(msg) {
    io.println("[INFO] " + msg)
}

// Inherits <io> from log_info and adds <fs> from fs.read_text
// Inferred: effect<io, fs> fn(Str) -> [#Ok(Str) | #IoError(Str)]
effect fn read_required(path) {
    log_info("Reading " + path)
    fs.read_text(path)
}

// Compile error! Pure `fn` cannot call `effect fn` `log_info`
fn broken(x) {
    log_info("nope")     // ERROR: effectful call in pure function; mark signature `effect fn`
    x + 1
}
```

### 5.3 Higher-Order Effect Polymorphism
Higher-order functions (e.g., `map`, `filter`, `fold` on arrays/iterators) are **effect-polymorphic**: their effect row is parameterized by an inferred effect variable `e` from the callback:
- Passing a pure `fn(...)` keeps the call **pure** (`e = <>`).
- Passing an `effect fn(...)` makes the call **effectful** (`e = <...>`), requiring the enclosing function to be `effect fn`.

```blowfish
// Pure! Passing a pure closure keeps `map` pure
fn scale_all(nums: [Int; 4]) -> [Int; 4] {
    nums.map(fn(x) { x * 2 })
}

// Effectful! Passing an `effect fn` closure makes `map` effectful (requires `effect fn`)
effect fn print_all(nums: [Int; 4]) {
    nums.map(effect fn(x) { io.println(x.to_str()) })
}
```

### 5.4 Recoverable Errors via Pure Polymorphic Variants + `?`
Recoverable errors do **not** require `effect fn`—they are ordinary structural variant values. The postfix `?` operator operates strictly on `[#Ok(T) | ..r]` variants (never on nullable `T?`, which uses `?.`/`??`): it unwraps `#Ok(val)` and automatically forwards every other variant in the expression's row into the enclosing function's inferred return type, with **zero `From` conversion boilerplate**. Because `#Tag` variants are structural, two `?` sites in the same function forwarding the same tag name (e.g., `#Err(Str)` and `#Err(i32)`) must unify their payload types—incompatible payloads on the same tag are a compile-time type error (use distinct descriptive tags such as `#InvalidInt(Str)` or `#IoError(Str)`). `return`, `break`, `continue`, and `?` are lexically scoped to their innermost enclosing `fn`/closure/loop and never jump across closure or `spawn` boundaries.

**Entry Point (`main`):** An executable `app` bundle's `main` function may be pure (`fn main`) or effectful (`effect fn main`), optionally taking `(args: Vec[Str])`, and returning `Unit`, `i32`/`Int` (exit code `0..=99`; out-of-range traps with `InvalidExitCode`, exit `101`), or `[#Ok(()) | ..]` (printing the unmatched error variant to `stderr` and exiting `1`).

```blowfish
// Pure!
// `Int.parse` returns [#Ok(Int) | #InvalidInt(Str)]
// Inferred return type: [#Ok(Int) | #Empty | #InvalidInt(Str) | #OutOfRange(Int)]
fn parse_valid_port(raw: Str) {
    if raw == "" {
        return #Empty
    }
    let port = Int.parse(raw)?     // unwraps #Ok(Int), forwards #InvalidInt(Str)
    if port < 1 or port > 65535 {
        #OutOfRange(port)
    } else {
        #Ok(port)
    }
}
```

---

## 6. Modules, Visibility & Packages

Blowfish follows a **File = Module** rule with zero `mod.rs` boilerplate:
- **1:1 Path Mapping:** Every `.bf` source file under `src/` automatically defines a module matching its relative path (e.g., `src/net/http.bf` → module `net::http`, `src/main.bf` → binary entry point).
- **Private by Default & Re-Exports (`pub use`):** All top-level `fn`, `type`, `opaque type`, `interface`, and `const` declarations are module-private unless prefixed with `pub`. Library root modules (`src/lib.bf`) may re-export items from submodules via `pub use net::http::{Client, get}`.
- **Explicit Imports (`use`) & Module Member Access:** No glob `use foo::*` imports in idiomatic code (discouraged/linted so LLMs always know where every symbol originates). Importing a module (`use std::io`) binds its namespace identifier, whose items may be accessed via `.` (`io.println(...)`) or `::` (`std::io::println(...)`). Shadowing an imported module binding with a local `let` triggers a compiler warning (use `::` to disambiguate explicitly).
  ```blowfish
  use std::io
  use std::collections::Vec
  use net::http::{Client, get}
  use math::vector as vec
  ```
- **Bundles & Manifests:** A project is packaged as an `app` or `lib` **bundle** with a minimal `bundle.json` manifest (declaring bundle metadata, Blowfish dependencies, and optional Rust/Cargo FFI build inputs) and a deterministic `bundle.lock`. Running `bf audit` generates a source-verified JSON report of exact direct & transitive capabilities; see [RUNTIME.md](./RUNTIME.md).

---

## 7. Rust FFI Compatibility & Interop

Because Rust does not guarantee a stable native ABI across compiler versions, Blowfish achieves seamless, zero-surprise Rust interoperability through two complementary layers:

### 7.1 Direct `extern "C"` & `repr(C)` Layer
- All Blowfish numeric and scalar primitives (`i8..i128`, `u8..u128`, `isize`, `usize`, `f32`, `f64`, `Bool`, `Char`) match Rust's exact byte size and alignment. Across `extern "C"` boundaries: `Bool` passes `0`/`1` and normalizes non-zero C returns to `1`; raw `Char` is disallowed in `extern "C"` (pass/return `u32` and validate via `Char.from_u32` to prevent invalid Unicode surrogate UB); and `i128`/`u128` follow Rust 1.78+ C ABI (prefer `extern "rust"` for 128-bit interop on Windows MSVC where standard C lacks `__int128`).
- `repr(C)` fixes field ordering and alignment of flat nominal records and fixed-size arrays `[T; N]` to C/Rust `#[repr(C)]` layout (nested `[T; N]` fields inside a `repr(C)` record remain **inline** in the struct payload even when `> 32` bytes—such as `Matrix4 = { m: [f64; 16] }`—while the outer `> 32`-byte `repr(C)` record itself is Perceus-boxed as `[ header: i64 | payload ]`). To prevent ABI and RC corruption, `repr(C)` records may only contain C-ABI scalars, fixed arrays of `repr(C)` types, `RawPtr[T]`/`RawPtr[T]?`, and other `repr(C)` records—never Perceus-managed heap pointers (`Str`, `Bytes`, `Vec`, `Map`, `RawVal`, `Weak`, closures); use `extern "rust"` (`BfStr` / `BfBytes`) for heap-managed buffers.
- **Passing `repr(C)` Structs in `extern "C"`:**
  1. **By Value (`a: Point` → C `Point`):** Lowered in Stage 5 through a generated Rust `extern "C"` adapter so the host compiler selects the C ABI (`SystemV` x86_64 register splitting/`sarg`/`sret`; `WindowsFastcall` 1/2/4/8-byte scalar register vs hidden stack pointer + `sret`; `AAPCS64` HFA/`sret`). For Perceus-boxed `> 32`-byte `repr(C)` structs, the compiler reads from `payload_ptr` (`ptr + 8`, stripping the 8-byte Perceus `rc` header) before passing per C ABI.
  2. **By Read-Only Pointer (`ref m: Matrix4` → C `const Matrix4*`):** Zero-copy call-scoped pointer directly to the struct payload (`ptr + 8` if Perceus-boxed, or stack-slot address if unboxed; valid strictly for the duration of the FFI call).
  3. **By Mutable In-Out Pointer (`mut p: Point` → C `Point*`):** Integrates directly with Blowfish's value-semantic in-out `mut` CoW—the adapter prepares an exclusive copy of the payload for C, then returns the updated value through the normal `mut` writeback path. Existing aliases retain their original contents.
- **Opaque & Nullable C Handles (`std::ffi::RawPtr[T]`):** `RawPtr[T]` represents a non-RC machine pointer for opaque C handles (e.g., `sqlite3*`, `FILE*`), with `RawPtr[T]?` using the `0x0` null-pointer niche. `RawPtr[T]` cannot be dereferenced or subjected to pointer arithmetic in safe Blowfish code—it is strictly passed back to `extern "C"` / `extern "rust"` functions.
- Functions declared `pub extern "C" fn` export standard C-ABI symbols callable from Rust/C (also supporting `ref` / `mut` parameters for C pointer interop). To prevent cross-thread non-atomic RC corruption or dangling returned buffer views when invoked from multi-threaded C/Rust hosts, `pub extern "C" fn` parameters and return values are restricted to `repr(C)` scalars/structs and `RawPtr[T]` (never raw Perceus-RC heap pointers or dangling `BfStr`/`BfBytes` views—use `extern "rust"` or explicit `bf_alloc_str`/`bf_free_str` C ownership helpers for owned strings/bytes). Exporting a pure `pub extern "C" fn` does **not** carry the `<ffi>` effect; only calling foreign `extern "C" { ... }` / `extern "rust" { ... }` imports requires `<ffi>`. When compiling a Blowfish bundle as a Rust/C-linkable staticlib (`bf build --staticlib`), the runtime exports `bf_rt_init()` which host programs must call once before invoking any effectful exported Blowfish function.

```blowfish
use std::ffi::RawPtr

repr(C) type Point   = { x: f64, y: f64 }
repr(C) type Matrix4 = { m: [f64; 16] }
opaque type DbHandle = Unit

extern "C" {
    // 1. By value (C: `Point midpoint(Point a, Point b)`)
    effect fn midpoint(a: Point, b: Point) -> Point

    // 2. Read-only pointer (C: `void draw_mesh(const Matrix4* m)`) — zero-copy!
    effect fn draw_mesh(ref m: Matrix4)

    // 3. Mutable in-out pointer (C: `void translate(Point* p, double dx, double dy)`)
    effect fn translate(mut p: Point, dx: f64, dy: f64)

    // 4. Opaque nullable C handle (C: `DbHandle* db_open(uint16_t port)`)
    effect fn db_open(port: u16) -> RawPtr[DbHandle]?
}

effect fn move_point() {
    let mut p = Point { x: 1.0, y: 2.0 }
    translate(mut p, 3.0, 4.0)      // Perceus ensures unique payload, passes &mut p
}
```

### 7.2 Automated `extern "rust"` Bridge (`blowfish-ffi`)
For ergonomic interop with Rust crates (using `String`, `Vec<u8>`, slices, `Result<T, E>`), Blowfish supports declarative `extern "rust"` blocks backed by an auto-generated Cargo bridge crate (`blowfish-ffi`):

```blowfish
// Zero-copy C-ABI struct & exported function
repr(C) type Point = { x: f64, y: f64 }

pub extern "C" fn distance(a: Point, b: Point) -> f64 {
    let dx = a.x - b.x
    let dy = a.y - b.y
    (dx * dx + dy * dy).sqrt()
}

// High-level Rust crate import via auto-generated `blowfish-ffi` shim
extern "rust" from "flate2" {
    effect fn decompress(data: Bytes) -> [#Ok(Bytes) | #Err(Str)]
}
```

**How `blowfish-ffi` works:**
1. Reads `extern "rust"` signatures and Cargo dependencies declared in `bundle.json` (reported automatically under `ffi` by `bf audit`; see [RUNTIME.md](./RUNTIME.md)). For real-world crates whose public API uses builders/traits/structs rather than flat free functions (such as `flate2`), the bundle may declare a Rust glue file under `ffi.rust_bridge` (e.g., `"rust_bridge": "ffi/bridge.rs"`), referenced via `extern "rust" from "bridge" { ... }` and compiled into an isolated per-bundle module (`mod bf_bridge_<bundle_hash>`) inside the synthesized shim crate to prevent cross-bundle symbol collisions.
2. Emits a thin Rust shim crate (one `__bf_import_<index>` entry per imported function) that marshals between standard Blowfish C-ABI descriptors (scalars, `repr(C)` structs, `RawPtr[T]`, `T?`, `BfStr { ptr, len }`, `BfBytes { ptr, len }`, `BfResult { tag, ok, err }`) and native Rust types (`&str`/`String`, `&[u8]`/`Vec<u8>`, `Option<T>`, `Result<T, E>`). Every generated shim wraps its Rust call in `std::panic::catch_unwind`, routing any Rust panic cleanly into `bf_rt_panic` (exit `101`) instead of unwinding across `extern "C"`.
3. Allocates returned buffers through Blowfish's `bf_alloc_bytes` / `bf_alloc_str` runtime entry points (giving them fresh `rc = 1` Perceus headers; under JIT `cdylib` mode, these hooks and `bf_rt_panic` are supplied via an initialized `BfRtVtable` pointer for cross-platform Windows/Linux/macOS DLL compatibility) so Blowfish frees them deterministically with zero leaks.
4. **Effect Safety:** Every call to an imported `extern "C"` or `extern "rust"` function automatically carries the `ffi` effect—foreign code can never silently run inside a pure `fn`.

---

## 8. Custom Perceus IR, Memory Layout & Cranelift Backend

### 8.1 Compiler Pipeline Overview

```text
Source (.bf)
   │
   ▼
[1. Lexer & Parser]            (Minimal grammar, flat operators, `#Tag` variants, AST)
   │
   ▼
[2. HM Type & Effect Checker]  (Type & effect-row inference, record/variant row unification,
   │                            numeric widening, null smart-casts, interface coherence,
   │                            `effect fn` enforcement)
   ▼
[3. Monomorphizer & Lowering]  (Specialize generics, const array sizes `[T; N]`,
   │                            row-polymorphic records/variants, in-out `mut self`,
   │                            most-specific interface & UFCS dispatch -> Typed HIR)
   ▼
[4. Custom Perceus IR]         (SSA block-parameter IR, borrow inference, biased signed
   │                            `dup`/`drop`, FBIP reuse tokens, CoW lowering,
   │                            monomorphized `mark_shared` for cross-thread CoW)
   ▼
[5. Cranelift Backend]         (CLIF IR -> native object files via `cranelift-object`
   │                            or in-memory execution via `cranelift-jit`)
   ▼
Native Binary / Rust-Linkable Staticlib (.a / .lib)
```

### 8.2 Value & Heap Memory Layout

Blowfish uses a **hybrid unboxed / Perceus-boxed representation** to avoid unnecessary heap allocation on hot value types:

| Type Category | Representation | RC Header? | Nullable `T?` Layout |
| :--- | :--- | :--- | :--- |
| Scalars (`Int`, `Float`, `Bool`, `Char`, `Unit`, `Never`) | Unboxed CPU register / stack | No | `{ tag: u8, val: T }` |
| Small flat records & non-recursive variants (`<= 32` bytes) | Unboxed stack/register struct (or `{ tag, payload }`) | No | `{ tag: u8, val: T }` |
| Small fixed arrays `[T; N]` (`sizeof(T) * N <= 32` bytes) | Inline stack/register array | No | `{ tag: u8, val: T }` |
| Large fixed arrays `[T; N]` (`sizeof(T) * N > 32` bytes) | Perceus heap pointer (`mimalloc`, `[ header: i64 \| data: T[N] ]`) | Yes (`{ header: i64, ... }`) | **`0x0` null-pointer niche** (0 overhead) |
| `Str`, `Vec[T]`, `Map[K, V]`, `RawVal[T]`, OS/Thread handles | Perceus heap pointer (`mimalloc`) | Yes (`{ header: i64, ... }`) | **`0x0` null-pointer niche** (0 overhead) |
| `Bytes` | Unboxed 24-byte view `{ buf: ptr, offset: usize, len: usize }` | Yes (on `buf`) | **`buf == 0x0` null-pointer niche** (0 overhead) |
| `Weak[T]` (`std::mem::Weak`) | 8B `side_ptr` (`Weak[Bytes]`: 24B `{ side_ptr, offset, len }`; `Weak[dyn I]`: 16B `{ side_ptr, vtable_ptr }`) | Sidecar `SideTableEntry` (bit 0 = `1` for immortal `.rodata`) | **`side_ptr == 0x0` null-pointer niche** (0 overhead) |
| Recursive ADTs, large records (`> 32` bytes), closures with captures | Perceus heap pointer (`mimalloc`) | Yes (`{ header: i64, ... }`) | **`0x0` null-pointer niche** (0 overhead) |
| `RawPtr[T]` (`std::ffi`) | Unboxed machine pointer (opaque C handle) | No | **`0x0` null-pointer niche** (0 overhead) |
| `dyn Interface` | Fat pointer `{ data_ptr, vtable_ptr }` | Yes (on `data_ptr`) | `data_ptr == 0x0` niche |

**Perceus Heap Header & Sidecar Formats:**
- **Standard Boxed Node (`RawVal[T]` / Large `[T; N]` / Record / Variant / Closure / OS Handle):** `[ header: i64 | payload... ]` (8-byte signed biased header: `header > 0` = thread-local inline non-atomic RC starting at `1`; `header == 0` = immortal `.rodata`; `header < 0 && (header & 1) == 0` = shared-immutable inline atomic RC `-2, -4, ...` stepped by `2`; `header < 0 && (header & 1) == 1` = tagged pointer `(side_ptr | (1 << 63) | 1)` to a lazily allocated `SideTableEntry`). Large fixed arrays (`sizeof(T) * N > 32` bytes) store `[ header: i64 | data: T[N] ]` with no `len`/`cap` overhead (`N` is statically known), giving $O(1)$ passing, in-place CoW mutation when `header == 1`, CoW snapshot iteration, and zero-copy cross-thread `mark_shared` broadcast.
- **Sidecar Entry (`SideTableEntry`, 24 bytes, `mimalloc`):** `{ obj_ptr: ptr, strong_rc: i64, weak_rc: i64 }` (where `strong_rc` and `weak_rc` are signed biased counts: `> 0` thread-local non-atomic, `< 0` shared-immutable atomic, `0` = dead). The live object holds `+1` implicit weak count (so `weak_rc` starts at `2` on the first `Weak.new`: `1` for the new `Weak[T]` + `1` for the live object). When `strong_rc` reaches `0`, `obj_ptr`'s fields drop and `mi_free(obj_ptr)` runs immediately (`obj_ptr = 0x0`), followed by releasing the object's implicit weak count; whichever `weak_drop` or `bf_rt_side_drop` transitions `weak_rc` to `0` (`AcqRel` when atomic) frees `SideTableEntry` race-free. Taking `Weak.new` on an immortal `.rodata` object (`header == 0`) encodes `(obj_ptr | 1)` directly in `Weak[T]` with zero allocation and zero `.rodata` writes.
- **Internal Flexible Buffer (`Str`, `Vec[T]`, `Bytes` backing buffer):** `[ header: i64 | cap: usize | init_len: usize | data: T[cap] ]`. (`Bytes` holds `{ buf, offset, len }` and marshals to FFI `BfBytes { ptr: buf.data + offset, len }`.)
- **`dyn Interface` Vtable:** Contains function pointers for interface methods, a type `drop` hook, a `mark_shared` hook (for cross-thread CoW transfer, enforcing unique-only on concrete types containing OS handles), and a static pointer to the concrete type's `Meta` descriptor.
- **Null Sentinel:** `0x0` pointer (`header` is never dereferenced on `null`; `dup(null)` and `drop(null)` are fast branch/no-op checks, and setting `x = null` drops the old value and writes `0x0`).
- **Default Allocator:** `mimalloc` (thread-local size-class slabs with safe cross-thread free support when a shared-immutable `header < 0` object or `SideTableEntry` drops to `0` on another thread).

### 8.3 Custom Perceus IR (Blowfish SSA Block-Parameter IR)

The mid-level IR uses **SSA basic blocks with typed block parameters** (no PHI nodes—mapping 1:1 to Cranelift CLIF and MLIR) augmented with explicit ownership and Perceus RC instructions.

#### Ownership & Borrow Inference
Before inserting RC operations, a **borrow inference pass** (Koka / Lean 4 style) analyzes each monomorphized function's parameters:
- Parameters that are only read (never stored in an escaping structure, returned, or mutated in-out) are marked **`borrowed`**—callers pass them without emitting `dup`/`drop`.
- Parameters that are stored, returned, or mutated in-out are marked **`owned`**—ownership transfers cleanly into the callee.

#### Core Perceus IR Instruction Set
| Instruction | Semantics |
| :--- | :--- |
| `dup %x` | Biased strong RC increment: if `%x != 0`: if `%x->header > 0` non-atomic `%x->header += 1` (hot path); else if `%x->header < 0`: if `(%x->header & 1) == 0` `atomic_fetch_sub(&%x->header, 2, Relaxed)`, else call `bf_rt_side_dup(%x)`; else (`header == 0`) immortal no-op |
| `drop %x, TypeId` | Biased strong RC decrement: if `%x != 0`: if `%x->header > 0` { if `--%x->header == 0` { `drop_fields(%x); mi_free(%x)` } } (hot path); else if `%x->header < 0`: if `(%x->header & 1) == 0` { if `atomic_fetch_add(&%x->header, 2, AcqRel) == -2` { `drop_fields(%x); mi_free(%x)` } } else call `bf_rt_side_drop(%x, drop_fields_fn)`; else (`header == 0`) immortal no-op |
| `is_unique %x -> %b` | `%b = (%x != 0) && (%x->header == 1)` (only thread-local inline unique objects return `true`; aliased `> 1`, shared-immutable `< 0`, sidecar-attached, and `.rodata == 0` return `false`, triggering lazy CoW into a fresh `header == 1` copy; `RawVal.write` additionally checks `is_sidecar && side->strong_rc == +1`) |
| `drop_reuse %x -> %tok` | If `%x != 0 && %x->header == 1`, drops child fields and returns `%x` as reuse token `%tok`; else drops `%x` via `drop` and returns `null` token |
| `alloc_reuse %tok, Size -> %p` | If `%tok != 0`, reuses `%tok` in-place (`header = 1`); else calls `mi_malloc(Size)` (`header = 1`) |
| `weak_new %x -> %w` | Separate weak creation: if `%x->header == 0` returns immortal `(%x \| 1)` (zero alloc); else calls `bf_rt_weak_new(%x)` to lazily allocate/attach `SideTableEntry` (via CAS if already shared-immutable) and increment `weak_rc` |
| `weak_dup %w` / `weak_drop %w` | Separate weak RC ops on `SideTableEntry.weak_rc` (no-op if `%w == 0` or `(%w & 1) == 1` immortal; biased `weak_rc > 0` non-atomic / `< 0` atomic; frees `SideTableEntry` race-free when `weak_rc` hits `0`, since the live object holds `+1` implicit weak count released when `strong_rc` hits `0`) |
| `weak_upgrade %w -> %x?` | Separate weak upgrade: if `%w == 0` returns `null`; if `(%w & 1) == 1` returns `(%w & !1)` (immortal); else checks `side->strong_rc` (if `0` → `null`; if `> 0` → `strong_rc += 1`, returns `obj_ptr`; if `< 0` → atomic CAS `s -> s - 1` while `s != 0`, returning `obj_ptr` or `null`) |
| `mark_shared %x, TypeId` | Monomorphized cross-thread CoW transfer: for pure data, stops at inline shared/immortal (`header == 0` or `header < 0 && (header & 1) == 0`), keeps unique (`header == 1` everywhere, no sidecar) graphs thread-local non-atomic, and promotes aliased inline nodes by marking children and setting `header = -(header * 2)`. For sidecar-attached nodes or `Weak[T]` values with thread-local `strong_rc > 0` / `weak_rc > 0`, flips **both** `strong_rc` and `weak_rc` negative (atomic) and recursively runs `mark_shared` on `obj_ptr`'s children before mailbox `Release`. If `TypeId` transitively contains an OS handle (`File`/`Socket`/`ChildProcess`/`RawPtr`), verifies `internal_hits == rc` (exclusive unique ownership) along the handle path—transferring zero-copy (`header == 1`) or trapping with `AliasedHandleError` (exit `101`) |
| `br_if`, `jump`, `switch_tag`, `call`, `call_indirect`, `return` | Standard Cranelift-aligned CFG control flow |

#### Example — Perceus IR with FBIP Reuse & Borrow Inference
```text
// Lowered from: fn set_active(r: BoxedUser, flag: Bool) -> BoxedUser { BoxedUser { ..r, active: flag } }
fn set_active(owned %r: ptr, borrowed %flag: i8) -> ptr:
  bb0(%r: ptr, %flag: i8):
    %name = load_field %r, offset=8      // Str pointer inside record
    dup %name                            // keep field alive across reuse
    %tok = drop_reuse %r, User           // if rc==1, drops old fields & returns %r as token!
    %out = alloc_reuse %tok, size=24     // zero allocation when rc==1!
    store_field %out, offset=8, %name
    store_field %out, offset=16, %flag
    return %out
```

#### IR Verification & Inspection (`bf dump`)
Every Stage 4 function passes a built-in **Perceus IR Verifier** (validating SSA dominance, block-parameter types/arity, RC balance / no use-after-drop, and valid `drop_reuse`/`alloc_reuse` token pairing) before Stage 5 runs Cranelift's `verify_function`. Developers and tests can inspect canonical text or `--json` IR & RC stats at any stage via `bf dump perceus [--pass=pre-rc|post-borrow|post-rc|post-fbip] [--fn glob]` and `bf dump clif [--pass=pre-opt|post-opt]` (see [RUNTIME.md §6.2](./RUNTIME.md)).

### 8.4 Cranelift Codegen, ABI & Runtime Safety

- **Backend Targets:**
  - **AOT (`cranelift-object`):** Emits native `.o` / `.obj` files linked with the tiny Blowfish C/Rust runtime (`mimalloc`, thread/OS primitives) into standalone executables or Rust-linkable static libraries.
  - **JIT (`cranelift-jit`):** In-memory native execution for rapid compiler tests, scripting, and REPL workflows.
- **Calling Conventions:**
  - Internal Blowfish functions use Cranelift's `Fast` calling convention (supporting multi-value returns natively for in-out `mut self` desugaring `(updated_self, ret)`!).
  - `extern "C"` functions use the platform C ABI (`SystemV` / `WindowsFastcall`).
- **Runtime Safety & Panics:**
  - **Integer overflow:** Checked in debug builds (traps on overflow), wrapping in release builds; `--checked-overflow` compiler flag enables checked arithmetic in release builds too.
  - **Bounds checking:** Fixed arrays `[T; N]`, `Vec[T]`, and `Bytes` are bounds-checked at runtime (with obvious constant/loop-bound checks elided where provable).
  - **Non-Unwinding Process-Wide Fail-Fast Panics:** Unrecoverable faults (`AliasedHandleError`, `AlreadyJoinedError`, `DeadlockError` on self-join/self-ask, `InvalidExitCode`, index out-of-bounds, division by zero, or explicit `panic(msg)`) print a diagnostic and immediately abort the **entire process** without C++/DWARF stack unwinding—eliminating leaked heaps/FDs while keeping Cranelift codegen simple and binaries small. All recoverable failures use pure `#Tag` variants + `?`.

---

## 9. Formal Core Grammar (EBNF Summary)

See [Blowfish.ebnf](./Blowfish.ebnf) for the standalone grammar, including operator precedence, lexical rules and newline handling.

```ebnf
Program        := ModuleDoc* Item*
ModuleDoc      := "//!" Text Newline
DocComment     := "///" Text Newline
Item           := DocComment* ( UseDecl | ConstDecl | TypeDecl | AliasDecl | InterfaceDecl | ImplDecl | ExternBlock | FnDecl )

UseDecl        := "pub"? "use" ( Ident "::" )* ( ( Ident | PascalIdent ) ( "as" ( Ident | PascalIdent ) )?
                                                | "{" ImportItem ( "," ImportItem )* "}" )
ImportItem     := ( Ident | PascalIdent ) ( "as" ( Ident | PascalIdent ) )?
ConstDecl      := "pub"? "const" ( Ident | PascalIdent ) ":" TypeExpr "=" ConstExpr
TypeDecl       := "pub"? ( "repr(C)" )? "opaque"? "type" PascalIdent TypeParams? "=" TypeExpr
AliasDecl      := "pub"? "alias" PascalIdent TypeParams? "=" TypeExpr
InterfaceDecl  := "pub"? "interface" PascalIdent TypeParams? ( ":" BoundList )? "{" ( DocComment* ( AssocType | FnDecl | FnSig ) )* "}"
AssocType      := "type" PascalIdent ( ":" BoundList )?
ImplDecl       := "impl" TypeParams? TypePath TypeArgs? "for" TypeExpr "{" ( DocComment* ( AssocTypeBind | FnDecl ) )* "}"
AssocTypeBind  := "type" PascalIdent "=" TypeExpr
ExternBlock    := "extern" ( "\"C\"" | "\"rust\"" "from" StringLit ) "{" ( DocComment* ExternFnSig )* "}"
ExternFnSig    := "pub"? EffectPrefix? "fn" Ident "(" ExternParamList? ")" ( "->" TypeExpr )?
ExternParam    := ( "mut" | "ref" )? Ident ":" TypeExpr

FnDecl         := "pub"? ( "extern" "\"C\"" )? EffectPrefix? "fn" ( TypePath "." )? Ident TypeParams?
                  "(" ParamList? ")" ( "->" TypeExpr )? Block
FnSig          := EffectPrefix? "fn" Ident TypeParams? "(" ParamList? ")" ( "->" TypeExpr )?
EffectPrefix   := "effect" ( "<" Ident ( "," Ident )* ">" )?
Param          := ( "mut" | "ref" )? Ident ( ":" TypeExpr )?   (* `ref` permitted only on `extern "C"` fn *)

Block          := "{" Stmt* Expr? "}"
Stmt           := LetStmt | AssignStmt | WhileStmt | ForStmt | ExprStmt
LetStmt        := "let" "mut"? Pattern ( ":" TypeExpr )? "=" Expr
AssignStmt     := Place "=" Expr
Place          := Ident ( "." Ident | "[" Expr "]" )*
WhileStmt      := "while" ( "let" Pattern "=" Expr | Expr ) Block   (* header expr disallows bare NominalCtor `{...}` *)
ForStmt        := "for" Pattern "in" Expr Block                     (* header expr disallows bare NominalCtor `{...}` *)

Expr           := RangeExpr
RangeExpr      := CoalesceExpr ( ( ".." | "..=" ) CoalesceExpr? )?
                | ( ".." | "..=" ) CoalesceExpr
                | ".."
CoalesceExpr   := LogicExpr ( "??" CoalesceExpr )?
LogicExpr      := CmpExpr ( ( "and" | "or" ) CmpExpr )*             (* mixing and/or requires parens *)
CmpExpr        := AddExpr ( CmpOp AddExpr )?                        (* non-associative *)
AddExpr        := MulExpr ( ( "+" | "-" ) MulExpr )*
MulExpr        := UnaryExpr ( ( "*" | "/" | "%" ) UnaryExpr )*
UnaryExpr      := ( "-" | "not" ) UnaryExpr | PostfixExpr
PostfixExpr    := Primary ( "." Ident TypeArgs? "(" ArgList? ")"
                          | "." Ident
                          | "?." Ident TypeArgs? "(" ArgList? ")"
                          | "?." Ident
                          | TypeArgs "(" ArgList? ")"               (* disambiguated from index by trailing `(`; call array element via `(arr[i])(x)` *)
                          | "(" ArgList? ")"                        (* newline before `(` or `[` terminates stmt *)
                          | "[" Expr "]"
                          | "?" )*
ArgList        := Arg ( "," Arg )* ","?
Arg            := "mut"? Expr                                       (* explicit `mut` required for non-`self` `mut` params *)

Primary        := Literal | "null" | ValuePath | TypePath TypeArgs? "." Ident
                | TypePath                                          (* `const` item path; bare `{...}` disallowed in if/while/for/match headers *)
                | "#" PascalIdent ( "(" ArgList? ")" )?
                | NominalCtor | RecordLit | Block | ArrayLit | TupleOrParen
                | IfExpr | MatchExpr | LoopExpr | ReturnExpr | BreakExpr | ContinueExpr
                | ClosureExpr | SpawnExpr
ValuePath      := ( Ident "::" )* Ident
NominalCtor    := TypePath TypeArgs? ( RecordLit | "(" ArgList? ")" )

IfExpr         := "if" ( "let" Pattern "=" Expr | Expr ) Block
                  ( "else" ( IfExpr | Block ) )?
MatchExpr      := "match" Expr "{" MatchArm* "}"
MatchArm       := Pattern ( "if" Expr )? "=>" Expr ( "," | ";" )?
Pattern        := OrPattern
OrPattern      := AtomPattern ( "|" AtomPattern )*
AtomPattern    := "-"? IntLit | "-"? FloatLit | Literal | "null" | "_"
                | "mut"? Ident
                | TypePath                                          (* `const` pattern *)
                | "#" PascalIdent ( "(" PatternList? ")" )?
                | TypePath "(" PatternList? ")"
                | TypePath "{" RecordPatFields? ( ".." )? "}"
                | "{" RecordPatFields? ( ".." )? "}"
                | "[" ( Pattern ( "," Pattern )* ( "," ".." Ident? )? )? "]"
                | "(" PatternList? ")"
RecordPatField := "mut"? Ident ( ":" Pattern )?
LoopExpr       := "loop" Block
ReturnExpr     := "return" Expr?
BreakExpr      := "break" Expr?
ContinueExpr   := "continue"
TupleOrParen   := "(" ")"                                           (* Unit *)
                | "(" Expr ")"                                      (* Parenthesized expr *)
                | "(" Expr "," ( Expr ( "," Expr )* ","? )? ")"     (* 1+ tuple; trailing `,` required for 1-tuple *)
RecordLit      := "{" ( ".." Expr "," )? Ident ":" Expr ( "," Ident ":" Expr )* ","? "}"  (* LL(2): `Ident ":"` or `".."` vs Block; empty `{}` is Unit *)
ArrayLit       := "[" ( Expr ";" ConstExpr | ( Expr ( "," Expr )* ","? )? ) "]"
ClosureExpr    := EffectPrefix? "fn" "(" ParamList? ")" ( "->" TypeExpr )? Block
SpawnExpr      := ( "spawn" | "try_spawn" ) ( "(" Ident ( "," "cap" ":" Expr )? ")" )? Block

ConstExpr      := IntLit | FloatLit | BoolLit | CharLit | StrLit | BytesLit | Ident | TypePath
                | "(" ConstExpr ")"
                | "[" ( ConstExpr ";" ConstExpr | ( ConstExpr ( "," ConstExpr )* ","? )? ) "]"
                | ( TypePath TypeArgs? )? "{" Ident ":" ConstExpr ( "," Ident ":" ConstExpr )* ","? "}"
                | TypePath TypeArgs? "(" ConstExpr ( "," ConstExpr )* ","? ")"
                | "-" ConstExpr | "not" ConstExpr
                | ConstExpr ( "+" | "-" | "*" | "/" | "%" ) ConstExpr

TypeParams     := "[" TypeParam ( "," TypeParam )* "]"
TypeParam      := PascalIdent ( ":" BoundList )? | Ident | "const" PascalIdent ":" TypeExpr
BoundList      := TypePath TypeArgs? ( "+" TypePath TypeArgs? )*
TypeArgs       := "[" ( TypeExpr | ConstExpr | EffectRow ) ( "," ( TypeExpr | ConstExpr | EffectRow ) )* "]"
EffectRow      := "<" ( Ident ( "," Ident )* )? ">" | Ident
PrimType       := "i8" | "i16" | "i32" | "i64" | "i128" | "isize"
                | "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "f32" | "f64"
TypePath       := ( Ident "::" )* PascalIdent | "Self" "::" PascalIdent
TypeExpr       := BaseType "?"?
BaseType       := PrimType
                | TypePath TypeArgs?
                | "(" ")"
                | "(" TypeExpr ")"
                | "(" TypeExpr "," ( TypeExpr ( "," TypeExpr )* ","? )? ")"
                | "[" TypeExpr ";" ConstExpr "]"
                | "{" RecordTypeFields? ( ".." Ident )? "}"
                | "[" VariantArm ( "|" VariantArm )* ( "|" ".." Ident )? "]"
                | "dyn" ( TypePath TypeArgs? | "(" BoundList ")" )
                | EffectPrefix? "fn" "(" TypeList? ")" ( "->" TypeExpr )?   (* regular owned/borrowed params; no mut *)
RecordTypeField:= DocComment* Ident "?"? ":" TypeExpr
VariantArm     := "#" PascalIdent ( "(" TypeList ")" )?
```

---

## 10. End-to-End Reference Example

```blowfish
use std::io

pub opaque type Player = {
    name: Str,
    score: Int,
    nickname?: Str,
}

pub interface Formatter {
    fn format(self) -> Str
}

pub fn new_player(name: Str, score: Int, nickname: Str?) -> Player {
    Player { name: name, score: score, nickname: nickname }
}

impl Formatter for Player {
    fn format(self) -> Str {
        let display = self.nickname ?? self.name
        "{display} ({self.score})"
    }
}

/// Pure, polymorphic variant return + `?` propagation.
fn parse_bonus(raw: Str) {
    let b = Int.parse(raw)?
    if b < 0 { #NegativeBonus(b) } else { #Ok(b) }
}

/// Pure row-narrowing helper: statically eliminates `#NegativeBonus`.
fn clamp_negative(res) {
    match res {
        #NegativeBonus(_) => #Ok(0)
        other             => other    // Narrowed to [#Ok(Int) | #InvalidInt(Str)]
    }
}

// Effectful: signature marked `effect fn`, infers <io, conc> from body
effect fn main() {
    let raw_bonuses: [Str; 2] = ["25", "-5"]

    // Typed bounded-mailbox worker: Msg inferred as `[#Process([Str; 2], Reply[...]) | #Stop]`
    let worker = spawn(inbox, cap: 16) {
        let mut jobs = 0
        loop {
            match inbox.recv() {
                #Msg(#Process(items, reply)) => {
                    let results = items.map(fn(s) { s.parse_bonus().clamp_negative() })
                    let _ = reply.send(results)
                    jobs = jobs + 1
                }
                #Msg(#Stop) | #Closed => break jobs
            }
        }
    }

    // Zero-copy CoW message passing with one-shot `ask` request-reply (zero `move`/`copy`!)
    if let #Ok(computed) = worker.ask(fn(reply) { #Process(raw_bonuses, reply) }) {
        for res in computed {
            match res {
                #Ok(b)         => io.println("Bonus: {b} hash={hash(b)}")
                #InvalidInt(s) => io.println("Not an int: {s}")
            }
        }
    }
    let _ = worker.send(#Stop)
    let total_jobs = worker.join()
    io.println("Jobs completed: {total_jobs}")
}
```

---

## Spec Iteration Tracker

- [x] **Round 1:** Core syntax, flat operators, blocks, signature-marked `effect fn` inference, row-polymorphic records & variants, Perceus CoW `mut`, strict `move`/`copy` concurrency, Interfaces, Rust FFI direction.
- [x] **Round 2:** Primitives (`Int`/`Float` + all Rust numerics, automatic widening + explicit checked/truncating downcasting, const-generic `[T; N]` arrays, `mimalloc` anti-fragmentation, built-in `hash`), nullability (`T?` supertype, `null` decrements RC, `0x0` niche), optional structural record fields (`field?: T`), pure variant errors + `?`, `#Tag` sigil variants, `opaque type` + `interface`, higher-order effect polymorphism, OS threads with strict `move`/`copy` and zero atomic RC.
- [x] **Round 3:** File = Module & `use` visibility, immutable value-capture closures (`fn`/`effect fn`), in-out `mut self` desugaring, UFCS for row-polymorphic records, full `match` patterns & open-variant row narrowing, Interface coherence (orphan rule) & default methods.
- [x] **Round 4:** Hybrid unboxed/Perceus-boxed memory layout, custom SSA block-parameter Perceus IR (borrow inference, `dup`/`drop`, FBIP reuse tokens, monomorphized `assert_unique` & `deep_clone`), Cranelift ABI & runtime safety, `extern "C"` / `repr(C)` / `extern "rust"` (`blowfish-ffi`) bridge, and formal EBNF core grammar.
- [x] **Round 5:** Nominal `type` declarations (records, newtypes, named ADTs) with explicit `From[S]` / `.to[T]()` conversions and `.inner()` unwrap, transparent `alias` declarations, row-polymorphic access across non-opaque nominal records, most-specific-to-least row-polymorphic method & UFCS dispatch, zero-copy sliceable CoW `Bytes`, and `proc` + `bundle.json` sync with [RUNTIME.md](./RUNTIME.md).
- [x] **Round 6–8 (Hardening):** Immortal `.rodata` RC sentinel (`rc == u64::MAX`), flat `T?? == T?` + `Iterator::next -> [#Next(T) | #Done]`, CoW snapshot iteration, linear $O(V+E)$ first-visit-only DAG `assert_unique`, RFC-2451 ordered coherence + no associated-type overrides in specialized impls, `Index`/`IndexMut`, flat associated functions (`fn Type.func`), disjoint-place `mut` aliasing checks, nested `Place` path-copy CoW, Stage 2 lexical UFCS vs Stage 3 `interface` dispatch, site-local numeric widening + integer-first join, row-lacks constraints, intra-process pure SipHash `hash` + Float `-0.0`/`NaN` canonicalization, `meta.info[T]()`, `rust_bridge` + `catch_unwind` + hardened `extern "C"` ABI, mode-stack interpolation lexing, checked `ConstExpr`, and process-wide fail-fast panics.
- [x] **Round 9 (Major Simplification & Pass-3 Hardening):** Abandoned channels, stackless fibers (`yield`/`Poller`), `RawBuf[T]`, and affine (`move`-only) types—unifying Blowfish around pure Perceus RC, runtime-backed `Vec[T]`/`Map[K, V]`/`Bytes`, and deterministic Perceus-refcounted OS handles. Added `Never` diverging type + `return`/`break`/`continue` expressions, built-in structural `==`/`!=` (`Eq`) & `Ord`, `IndexMut::index_modify`, Stage 2 effect-polymorphism for open-row `effect fn` interface calls, multi-parameter specificity tuple order, non-opaque row `mut`/`Self` updates, sibling-mutation disjoint-place checks, left-to-right eval order, `mut` smart-cast invalidation, bare `null` `?T?` inference, `pub use` re-exports, `main` signature rules, Windows JIT `cdylib` `BfRtVtable` + `extern "rust" from "bridge"`, multiline `Str` `\r\n` normalization, original byte-counting `Str.len()` (now `Str.byte_len()`), `meta.field_info` opaque guard + pre-expansion `meta.info[Alias]()`, and repaired all 10 EBNF grammar bugs.
- [x] **Round 10 (Biased-RC Shared-Immutable CoW Message Passing):** Upgraded Perceus RC to **Lean 4 / Koka-style signed biased RC (`rc: i64`)** (`rc > 0` thread-local non-atomic, `rc < 0` cross-thread shared-immutable atomic, `rc == 0` immortal `.rodata`), replacing `assert_unique`/`deep_clone` and eliminating `move`/`copy` keywords from the language completely (`SpawnExpr := ("spawn" | "try_spawn") ( "(" Ident ( "," "cap" ":" Expr )? ")" )? Block`). Added **typed bounded-mailbox message passing** (`Thread[Msg, Ret]`, thread-confined `Inbox[Msg]`, one-shot `ask` / `ask_timeout` / `Reply[R]`, `send` / `try_send` / `recv` / `try_recv` / `recv_timeout`, plus fork-join `spawn { ... }`) with true lazy zero-copy CoW broadcast (`mark_shared`) for pure data and exclusive unique-only transfer (`AliasedHandleError`) for OS handles (`File`/`Socket`/`ChildProcess`/`RawPtr`).
- [x] **Round 11 (Swift-Style Sidecar Weak Pointers `Weak[T]`):** Added explicit `std::mem::Weak[T]` (`Weak.new`, `upgrade() -> T?`, `is_alive() -> Bool`) targeting non-null guaranteed heap-boxed types (`RawVal[U]`, `Str`, `Bytes`, `Vec[U]`, `Map[K, V]`, `dyn Interface`, `Thread[Msg, Ret]`, excluding OS handles/`RawPtr`) with zero new grammar keywords and **zero single-thread fast-path overhead** (`header > 0` remains inline non-atomic `+1`/`-1`, `header < 0 && (header & 1) == 0` is shared-immutable atomic `-2, -4, ...`, `header < 0 && (header & 1) == 1` is a lazily allocated 24-byte `SideTableEntry { obj_ptr, strong_rc, weak_rc }` freeing object memory immediately on `strong_rc == 0`). Handled immortal `.rodata` weak refs via zero-alloc bit-0 tag `(obj_ptr | 1)`, `Weak[Bytes]`/`Weak[dyn Interface]` view/fat-pointer layouts, thread-local `strong_rc == +1` in-place `RawVal.write` observer mutation (auto-CoW when aliased or cross-thread shared), race-free cross-thread `mark_shared` promotion of `Weak[T]`, and separate Perceus IR instructions (`weak_new`, `weak_dup`, `weak_drop`, `weak_upgrade`).
- [x] **Round 12 (Large Heap Arrays, `Meta` Type/Name & Audit-Only Sync):** Clarified Perceus RC heap backing for large `[T; N]` (`> 32`B) + `[val; N]` repeat literals + inline `repr(C)` array fields; upgraded `DocMeta` → `Meta` (`name`, `module`, `type_name`, `kind`, `doc` + `meta.type_name`/`meta.name`/`meta.info` resolving concrete `dyn` types); synced with [RUNTIME.md](./RUNTIME.md) Round 9 audit-only capability reporting (removing `$caller`, `BundleId`, `#PermissionDenied(PolicyError)`, `#QuotaExceeded(QuotaError)`, and `"on_violation": "panic"`, updating `try_spawn` to `[#Ok(Thread[Msg, Ret]) | #SpawnFailed(Str)]`).
