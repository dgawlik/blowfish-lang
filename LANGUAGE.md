# Blowfish Language Specification

> **Status:** v1.0 Draft — Complete Specification (Rounds 1–8)
> **Implementation Language:** Rust
> **Backend:** Custom Perceus RC IR → Cranelift

---

## 1. Design Philosophy & Goals

Blowfish is a statically typed, compiled systems-to-application language inspired by **Rust** and **Koka**, engineered for **high ergonomics**, **memory safety without a borrow checker or tracing GC**, and **first-class LLM code generation**.

Core pillars:
1. **Perceus Reference Counting (No Borrow Checker, No Tracing GC, Zero Atomic RC):** Deterministic memory management via compile-time Perceus RC insertion and Functional-But-In-Place (FBIP) reuse analysis. All Perceus RC operations are **100% non-atomic**.
2. **Pure by Default, Signature-Marked Inferred Effects:** Every function without `effect` in its signature is guaranteed pure. Functions marked `effect fn` automatically infer their exact effect row from the body and inherit effects from callees.
3. **LLM-Friendly Minimal Grammar:** Flat, non-ambiguous operators, brace-delimited newline-separated statements, and a small orthogonal set of primitives.
4. **Expressive Static Typing:** Hindley-Milner type inference, **nominal `type` declarations with explicit conversions** (`From` / `.to[T]()`), transparent `alias`es, static row polymorphism for record field reads and sigil-prefixed open variants (`#Tag`), const generics for fixed-size arrays, and encapsulation via `opaque type` + static Interfaces (with opt-in `dyn`).
5. **Immutable by Default with Value-Semantic `mut` & Affine Resources:** Safe opt-in mutation backed by Copy-on-Write (CoW) and Perceus uniqueness checks—making reference cycles impossible in pure Perceus data—paired with compile-time **affine (`move`-only)** tracking for non-duplicable OS/concurrency handles (`Fiber`, `Receiver`, `RawPtr`, `File`, `Socket`, `Poller`).
6. **Strict `move` / `copy` OS-Thread & Stackless Fiber Concurrency:** OS threads, typed MPSC channels (with self-cycle & Go-style global deadlock detection), and isolated **stackless `Fiber[Y, R, E]`s** (compiler-transformed Perceus state machines with inferred `yield(Y)` and suspended effect row `E`) never share Perceus heaps; cross-thread transfer is directed explicitly via `move` (zero-copy isolated-graph transfer) or `copy` (isolated deep clone), enabling full M:N green-thread reactors as pure libraries with zero `async`/`await` coloring, zero platform assembly, and deterministic Perceus cleanup on cancellation.
7. **Practical Systems Interop & Fast Builds:** Compiles via a custom Perceus IR to **Cranelift**, with full Rust FFI compatibility over `extern "C"` and automated Rust bridge generation.

---

## 2. Lexical Structure & Core Syntax

### 2.1 Source Encoding, Literals, Comments & Identifiers
- **UTF-8 Source Files:** All `.bf` source files are encoded as **UTF-8** (invalid UTF-8 sequences are a compile-time error; an optional leading UTF-8 BOM is stripped). Full UTF-8 characters are permitted in comments, `Str`/`Char` literals, and identifiers (Unicode XID per UAX #31).
- **Character, String & Bytes Literals:**
  - **`'...'` (`Char`):** Single Unicode scalar value (e.g., `'a'`, `'ą'`, `'\n'`, `'\u{2764}'`).
  - **`"..."` (`Str`):** UTF-8 string literals supporting **multiline content directly** (literal newlines preserved) and **inline string interpolation (`{expr}`)**—any expression can be interpolated because every type is printable (Section 3.1). Escape a literal `{` with `\{`. The lexer operates with an explicit **mode stack** inside string interpolation, so nested `{ ... }` expressions may freely contain record literals and nested `"..."` string literals without ambiguity.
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

Every block is an expression whose value is its final expression (or `Unit` `()` if the last item is a statement like `let` or assignment). An empty `{}` in expression position always parses as an empty block evaluating to `Unit` `()` (zero-field anonymous record literals are disallowed; use `Unit`).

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
To eliminate precedence traps for humans and LLMs, Blowfish keeps a **small, flat 6-level precedence hierarchy** and removes exotic infix operators:

| Precedence (High → Low) | Category | Operators | Associativity |
| :--- | :--- | :--- | :--- |
| 1 | Unary / Postfix | `-`, `not`, `?` (error propagation), `?.` (null-safe access) | Prefix / Postfix |
| 2 | Multiplicative | `*`, `/`, `%` | Left |
| 3 | Additive | `+`, `-` | Left |
| 4 | Comparison | `==`, `!=`, `<`, `<=`, `>`, `>=` | **Non-associative** (`a < b < c` is an error) |
| 5 | Logical | `and`, `or` | Left (**mixing `and` & `or` requires parentheses**) |
| 6 | Null-Coalescing | `??` | Right (`a ?? b ?? c` = `a ?? (b ?? c)`) |

**Deliberate exclusions:**
- **No infix bitwise operators** (`&`, `|`, `^`, `<<`, `>>`) — use explicit functions/methods (`bit_and`, `bit_or`, `bit_xor`, `bit_not`, `shl`, `shr`) to avoid C/Rust bitwise-vs-comparison precedence bugs.
- **No assignment-as-expression** — `x = 10` is a statement yielding `Unit`, never a value.
- **No `++` / `--`** and **no ternary `?:`** — `if cond { a } else { b }` is already an expression.

```blowfish
let area = width * height + margin       // OK: (width * height) + margin
let valid = (a > 0 and b > 0) or force   // OK: explicit parens when mixing and/or
let mask = bit_and(flags, 0xFF)          // OK: explicit bitwise function
```

### 2.4 Bindings, Shadowing, Functions, and Control Flow
- **Shadowing (`let`):** Local `let` bindings may shadow an earlier binding of the same name in either the **same block** or an **inner block**, including changing type or mutability. Because the shadowed binding becomes unreachable immediately, Perceus RC drops (or FBIP-reuses) the previous value right away.
  - **Guardrails:** The compiler warns if an inner block shadows an outer `mut` variable that remains live after the inner block (catching accidental `let count = ...` instead of `count = ...`). Top-level `type`, `alias`, and `interface` items and duplicate bindings within a single pattern (`{ a, a }`) cannot shadow each other. Top-level `fn` items may overload on distinct receiver (first-parameter) nominal/row signatures (resolved most-specific-first in Section 3.6); duplicate identical receiver signatures are a compile-time error.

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
| **Core Scalars** | `Bool`, `Char`, `Unit` (`()`), `Null` (`null`) | `Char` is a 4-byte Unicode scalar value (matches Rust `char`); `Null` forms the nullable supertype `T?` |
| **Strings & Bytes** | `Str`, `Bytes` | Immutable UTF-8 string (`Str`, Perceus RC) and zero-copy sliceable, CoW-mutable raw byte buffer (`Bytes`, 24-byte view over `RawBuf[u8]`) |
| **Fixed-Size Arrays** | `[T; N]` | Stack/inline fixed-size homogeneous array with **const-generic** compile-time length `N` (`const N: usize`). Directly iterable in `for` loops. **No built-in `List` or borrowed slice lifetime primitive** (growable collections live in stdlib). |
| **Tuples & Ranges** | `(A, B, ...)`, `a..b`, `a..=b` | Positional fixed-arity product tuples (e.g., `let (tx, rx) = Channel.new()`) and half-open / inclusive integer ranges for `for` loops. |
| **Low-Level Heap Primitives** | `RawVal[T]`, `RawBuf[T]` | Minimal runtime-managed, Perceus-RC heap primitives (`std::mem`): single-value heap box (`RawVal[T]`) and contiguous heap buffer (`RawBuf[T]`) used to build recursive structures and growable collections (`Vec[T]`, `Map[K, V]`). |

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

#### Built-in `hash` and Universal `to_str` (Every Type Is Printable)
Blowfish provides two compiler-intrinsic structural operations that work out of the box on **every type** without boilerplate `#[derive(...)]` macros:

1. **`hash(value) -> u64`:**
   - **Primitives & Intra-Process Purity:** Fast HashDoS-resistant SipHash-1-3 keyed with a per-process random seed initialized at `bf_rt_init`. `hash` is **intra-process pure** (deterministic for the entire process lifetime and callable from pure `fn`, but not stable across separate runs or platforms—do not persist `hash()` values to disk). For `f32`/`f64`, `-0.0` is canonicalized to `+0.0` and all `NaN` payloads canonicalize to a single quiet-`NaN` bit pattern so `a == b => hash(a) == hash(b)`.
   - **Records, Variants, Fixed-Size Arrays:** Compiler automatically derives structural hashing field-by-field / tag+payload.
   - **Custom Override (`Hashable`):** Any nominal `type` or `opaque type` implementing the `Hashable` interface overrides the built-in `hash(x)` dispatch; an `opaque type` without `Hashable` cannot be hashed outside its defining module (preserving encapsulation).

2. **`to_str(value) -> Str` (Universal Printability & Interpolation):**
   - **Every value of every type is printable** via `to_str(x)` / `x.to_str()`, `io.println(x)`, and `"{x}"` string interpolation (no format-specifier micro-language inside `{...}`; use helper methods for padding/precision):
     - **Primitives & `null`:** Formatted naturally (`42`, `3.14`, `true`, `'❤'`, `()`, `null`).
     - **Fixed-Size Arrays:** `"[1, 2, 3]"`.
     - **Nominal & Structural Records:** `"User { name: \"Ada\", score: 100 }"` (nominal) / `"{ name: \"Ada\", score: 100 }"` (anonymous structural).
     - **Nominal Newtypes / ADTs & Structural `#Tag` Variants:** `"UserId(42)"`, `"Shape(#Circle(3.0))"`, `"#Ok(42)"`, `"#Empty"`.
     - **Functions / Closures:** `"<fn parse_bonus>"` / `"<closure>"` (via runtime `DocMeta`).
     - **Custom Override (`Display`):** Any nominal `type` or `opaque type` implementing `Display` (`fn to_str(self) -> Str`) overrides the default representation everywhere (`to_str(x)` and `"{x}"`). An `opaque type` without `Display` defaults to `"<module::TypeName>"` to preserve encapsulation.

```blowfish
let h1 = hash(42)
let h2 = hash({ name: "Ada", coords: [1, 2, 3] })
let h3 = hash(#Ok("ready"))

let msg = "User={ { name: "Ada", ok: true } }, res={#Ok(42)}, none={null}"
```

#### Low-Level Heap Primitives (`RawVal[T]` & `RawBuf[T]`)
Rather than hard-coding growable lists or separate `Box`/`Rc` types into the grammar, Blowfish provides two orthogonal runtime primitives in `std::mem`:

1. **`RawVal[T]` (Single-Value Perceus Heap Box):**
   A single heap-allocated Perceus-refcounted cell with header `{ rc: u64, value: T }`. Ideal for explicit heap boxing of large values, recursive data structures (trees, linked nodes), and explicit single-cell CoW mutation (`RawVal[T]?` uses the `0x0` null-pointer niche with zero overhead):
   - `RawVal.alloc(val: T) -> RawVal[T]` — allocates a unique (`rc == 1`) heap cell containing `val`.
   - `cell.read() -> T` — reads the stored value (`dup`s `T` if heap-managed).
   - `cell.ensure_unique() -> RawVal[T]` — $O(1)$ no-op if `rc == 1`; otherwise allocates a fresh `rc == 1` cell copying/`dup`ing `val`.
   - `cell.write(mut self, val: T)` — replaces `val` in-place if `rc == 1`, or **automatically CoW-clones** into a fresh `rc == 1` cell if `rc > 1` (preventing shared-alias mutation and reference cycles even on self-referential calls like `cell.write(Node { next: cell })`), dropping the old value and updating `self` in-out.
   - `cell.into_inner(move self) -> T` — consumes `self`, unwrapping `T` in $O(1)$ and freeing the cell shell when `rc == 1`; otherwise `dup`s `T` and decrements the cell's `rc`.
   - `cell.clone() -> RawVal[T]` — allocates a fresh `rc == 1` cell copying/Perceus-`dup`ing `val` *(cross-thread `copy cell` performs a recursive deep clone)*.

```blowfish
// Recursive binary tree node using `RawVal` + optional fields (`0x0` niche!)
type TreeNode[T] = {
    value: T,
    left?: RawVal[TreeNode[T]],
    right?: RawVal[TreeNode[T]],
}

fn leaf[T](v: T) -> RawVal[TreeNode[T]] {
    RawVal.alloc(TreeNode { value: v })
}
```

2. **`RawBuf[T]` (Contiguous Multi-Element Perceus Heap Buffer):**
   A Perceus-refcounted contiguous heap allocation with header `{ rc: u64, cap: usize, init_len: usize, data: T[cap] }`. Because `RawBuf[T]` tracks its initialized prefix (`init_len`), Perceus automatically handles `dup`/`drop` of stored `T` elements when cloning or freeing the buffer (zero manual destructors required):

- `RawBuf.alloc(cap: usize) -> RawBuf[T]` — allocates a unique (`rc == 1`) uninitialized buffer of capacity `cap` (`init_len = 0`), quantized to allocator size classes.
- `buf.cap() -> usize` — returns allocated element capacity.
- `buf.ensure_unique() -> RawBuf[T]` — no-op if `rc == 1`; otherwise CoW-clones the `init_len` initialized elements into a fresh `rc == 1` buffer.
- `buf.grow_unique(new_cap: usize) -> RawBuf[T]` — if `rc == 1`, expands via allocator `realloc` (in-place when adjacent/remappable, or raw `memcpy` without element `dup`/`drop`); if `rc > 1`, allocates a new `new_cap` buffer, clones `init_len` elements (Perceus-`dup`ing heap elements), and decrements the old buffer's `rc`.
- `buf.shrink_unique(new_cap: usize) -> RawBuf[T]` — shrinks capacity down to `max(new_cap, init_len)` (in-place/realloc if `rc == 1`, fresh exact-size clone if `rc > 1`), returning excess memory to the allocator.
- `buf.clone() -> RawBuf[T]` — explicitly allocates a fresh `rc == 1` buffer copying the `init_len` initialized elements (`memcpy` for scalar/POD `T`, Perceus `dup` for heap `T`). *(Note: cross-thread `copy buf` performs a compiler-driven **recursive deep clone** so nested elements also receive isolated `rc == 1` headers.)*
- `buf.read(idx: usize) -> T` — bounds-checked read (`idx < init_len`), `dup`s element as needed by Perceus.
- `buf.write(mut self, idx: usize, val: T)` — writes/appends at `idx <= init_len` (traps with exit `101` if `idx > init_len || idx >= cap`); automatically **CoW-clones** if `rc > 1`, drops the overwritten element if `idx < init_len`, advances `init_len` if `idx == init_len`, and updates `self` in-out.
- `buf.pop(mut self) -> [#Ok(T) | #Empty]` — automatically **CoW-clones** if `rc > 1`, moves out the last initialized element, decrements `init_len`, and updates `self` in-out (returns `[#Ok(T) | #Empty]` rather than `T?` so `RawBuf[Int?]` never confuses a stored `null` with an empty buffer).

**Heap Fragmentation Strategy:**
- **Default Runtime Allocator (`mimalloc`):** Blowfish pairs Perceus RC with **`mimalloc`** (a thread-sharded, size-class slab allocator—the same pairing used by Koka). Small/medium objects live in per-size-class pages isolated from large `RawBuf` allocations, and Blowfish's strict thread-isolated heaps mean allocations/frees stay almost entirely thread-local with zero lock contention.
- **Size-Class Quantization & 1.5x Growth:** `RawBuf` rounds requested byte sizes to allocator size classes (`good_size`) to eliminate internal bin slack. Stdlib `Vec[T]` uses **1.5x geometric growth** (after an initial minimum capacity of 4) so older freed contiguous blocks can coalesce and be reused by subsequent growth steps.
- **Perceus FBIP Reuse + Explicit Capacity Control:** Records/variants bypass the allocator via FBIP reuse tokens, while `Vec.with_capacity(n)` and `buf.shrink_unique(...)` prevent unnecessary churn on long-lived buffers.

**Example — Building `Vec[T]` in Pure Blowfish on Top of `RawBuf[T]`:**

```blowfish
pub opaque type Vec[T] = {
    buf: RawBuf[T],
    len: usize,
}

// Associated functions use flat `Type.func` syntax (callable as `Vec.new[Int]()`)
pub fn Vec.new[T]() -> Vec[T] {
    Vec { buf: RawBuf.alloc(0), len: 0 }
}

pub fn Vec.with_capacity[T](cap: usize) -> Vec[T] {
    Vec { buf: RawBuf.alloc(cap), len: 0 }
}

pub fn push[T](mut self: Vec[T], item: T) {
    let cap = self.buf.cap()
    if self.len == cap {
        // 1.5x growth (min 4) helps freed blocks coalesce and counters fragmentation
        let next_cap = if cap < 4 { 4 } else { cap + (cap / 2) }
        self.buf = self.buf.grow_unique(next_cap)    // in-place realloc if rc == 1, else CoW clone+grow
    } else {
        self.buf = self.buf.ensure_unique()          // O(1) no-op if rc == 1, else CoW clone
    }
    self.buf.write(self.len, item)
    self.len = self.len + 1
}

pub fn shrink_to_fit[T](mut self: Vec[T]) {
    self.buf = self.buf.shrink_unique(self.len)
}

pub fn get[T](self: Vec[T], idx: usize) -> T? {
    if idx < self.len {
        self.buf.read(idx)
    } else {
        null
    }
}

/// Unambiguous bounds-checked lookup for containers holding nullable elements (`Vec[Int?]`).
pub fn try_get[T](self: Vec[T], idx: usize) -> [#Ok(T) | #OutOfBounds] {
    if idx < self.len {
        #Ok(self.buf.read(idx))
    } else {
        #OutOfBounds
    }
}
```

#### `Bytes`: Zero-Copy Sliceable, CoW-Mutable Binary Buffers
`Bytes` is a first-class 24-byte value handle `{ buf: RawBuf[u8], offset: usize, len: usize }` (unboxed on stack/registers; `Bytes?` uses the `buf == 0x0` null-pointer niche with zero overhead). Built directly on `RawBuf[u8]`, it combines **$O(1)$ zero-copy slicing** for parsers/networking with **Perceus Copy-on-Write (CoW) mutation** when bound as `mut`:

- **Creation & Literals:**
  - `b"\x89PNG\r\n"` — static `.rodata` buffer (`rc = u64::MAX`, zero heap allocation).
  - `Bytes.new()` / `Bytes.with_capacity(cap: usize)` — empty unique buffer (`rc == 1`, `offset == 0`).
  - `Bytes.from(s: Str)` / `s.to[Bytes]()` — explicit conversion from UTF-8 `Str`.
  - `Bytes.from(arr: [u8; N])` / `Bytes.from(v: Vec[u8])` — explicit conversion from byte arrays/vectors (`Vec[u8]` transfers zero-copy when `rc == 1`).
- **Reading, Iteration & Endian Decoding:**
  - `b.len() -> usize`, `b.is_empty() -> Bool`.
  - `b.get(idx: usize) -> u8?` (safe nullable access) and `b[idx] -> u8` (bounds-checked; traps on out-of-bounds).
  - `for byte in b { ... }` — implements `Iterable` (`Item = u8`).
  - Typed binary readers (bounds-checked): `b.read_u16_be(off)` / `read_u16_le`, `read_u32_be` / `read_u32_le`, `read_u64_be` / `read_u64_le`, `read_f32_be` / `read_f64_be`, returning `[#Ok(T) | #OutOfBounds]`.
- **$O(1)$ Zero-Copy Slicing & Compaction:**
  - `b.slice(lo..hi) -> [#Ok(Bytes) | #OutOfBounds]` — returns a new `Bytes` sharing the same `RawBuf[u8]` (single non-atomic `dup`, adjusted `offset` and `len`; zero memory copy).
  - `b.compact() -> Bytes` — copies `[offset .. offset + len]` into an exact-size `rc == 1` buffer (useful before storing a tiny slice long-term or before cross-thread `move` on a shared slice).
- **Value-Semantic CoW Mutation (on `mut Bytes`):**
  - `b[idx] = byte`, `b.push(byte: u8)`, `b.append(other: Bytes)`, `b.write_u16_be(v)`, `b.write_u32_be(v)`, `b.write_u64_be(v)`, `b.clear()`, `b.truncate(new_len)`.
  - **In-Place vs. CoW Rule:** If `b.buf.rc == 1` and `b.offset == 0 && b.len == b.buf.init_len`, mutation executes **in-place** (with 1.5x `RawBuf.grow_unique` when growing). If `b.buf.rc > 1` (shared with another slice/binding) or `b` is a sub-slice (`offset > 0` or `len < init_len`), Perceus automatically **CoW-clones** only `[offset .. offset + len]` into a fresh `rc == 1`, `offset == 0` buffer before mutating—preventing aliasing bugs across sibling slices.
  - **CoW Snapshot Iteration Guarantee:** Mutating a `mut Bytes` (or `mut Vec[T]`) inside a `for` loop iterating over itself is completely safe and never invalidates the iterator: `iter()` holds a Perceus-`dup`ped reference to the original buffer (`rc >= 2`), so the first mutation inside the loop CoW-clones the mutated binding while the loop finishes iterating over the original immutable snapshot.
- **String Conversion & Thread Transfer:**
  - `Str.from_utf8(b: Bytes) -> [#Ok(Str) | #InvalidUtf8(usize)]` — validates UTF-8 explicitly (returns failing byte index on error).
  - Cross-thread `move b` succeeds in $O(1)$ when `b.buf.rc == 1` (and succeeds for isolated internal DAGs such as `Packet { header: raw.slice(0..4)?, body: raw.slice(4..)? }` once `raw` is dead; see Section 4.1), failing fast with `MoveAliasedError` only if an **external** sibling slice still shares `b.buf` (use `move b.compact()` or `copy b`).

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
- **Nullable Supertype `T?` & Idempotent Flattening (`T?? == T?`):** For every type `T`, `T?` is the flat union supertype of `T` and `Null` (`T <: T?`, `Null <: T?`, and `(T?)? == T?`). Any `T` automatically widens to `T?`, and `null` is a valid value for any `T?`.
- **Replaces `Option[T]`:** Standard APIs return `T?` instead of `[#Some(T) | #None]`, reserving `#Tag` variants for multi-case ADTs, typed errors (`[#Ok(T) | #Overflow]`), and unambiguous container lookups when `T` may itself be nullable (e.g., `Vec.try_get(idx) -> [#Ok(T) | #OutOfBounds]` alongside convenient `Vec.get(idx) -> T?`).
- **Perceus RC Semantics:** Assigning `x = null` **decrements `x`'s old reference count** (freeing the allocation immediately if `rc` reaches `0`) and stores the `null` sentinel (`0x0`, no heap allocation / effective `rc == 0`).
- **Zero-Overhead Representation:** Perceus-managed heap types (`Str?`, `Bytes?`, `RawVal[T]?`, `RawBuf[T]?`, heap records) use the **`0x0` null-pointer niche** (zero extra tag bytes). Plain stack scalars (`Int`, `Float`) remain raw unboxed Cranelift values, while nullable scalars (`Int?`, `Float?`) use a compact `{ tag: u8, value: T }` layout.
- **Safe Narrowing:** Accessing the inner `T` requires handling `null` via `??` (null-coalescing), `?.` (optional chaining), `if x != null { ... }` (flow-sensitive smart-cast), or `match`.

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
- An optional field `port?: Int` has type `Int?` and may be omitted in record literals. A required nullable field `port: Int?` has the same value type `Int?` but **cannot** be omitted in record literals; writing `port?: Int?` is a compile-time redundancy error.
- **Unified absence:** Omitting an optional field is identical to providing `port: null` (no separate `undefined` concept).
- **Row-Lacks Constraints & Optional Row Matching:** Row unification enforces explicit **lacks constraints** (`r \ {host, port}`), statically preventing duplicate field names when extending or unifying rows. Passing a record that omits `port` completely (e.g., `{ host: "localhost", debug: true }`) into `fn f(cfg: { host: Str, port?: Int, ..r })` succeeds—monomorphization lowers `cfg.port` to constant `null`—whereas passing a record with a **conflicting type** for `port` (e.g., `{ host: "localhost", port: "bad" }`) is always a compile-time type error.
- **Row-Polymorphic Read Access:** While nominal types never implicitly convert to one another, a row-polymorphic function accepting `{ host: Str, port?: Int, ..r }` can **read the public fields of any non-opaque nominal record** as well as anonymous records `{ host: "localhost" }`. (`opaque type` blocks external row-polymorphic field reads to preserve encapsulation.)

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
*(Note on functional updates in row-polymorphic functions: `{ ..x, host: "new" }` on a row-polymorphic `{ host: Str, ..r }` parameter produces an **anonymous structural record**—it never silently mints or bypasses invariants of a nominal type. Updating a nominal record always requires its explicit nominal constructor `ServerConfig { ..dev, ... }`.)*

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
- **Standard Indexing Interfaces (`Index` & `IndexMut`):** `x[idx]` and `x[idx] = val` lower directly for built-in `[T; N]` and `Bytes`, and desugar via `std::ops::{Index, IndexMut}` for stdlib/user collections (such as `Vec[T]` and `Map[K, V]`):
  ```blowfish
  pub interface Index[Idx] {
      type Output
      fn index(self, idx: Idx) -> Self::Output
  }
  pub interface IndexMut[Idx]: Index[Idx] {
      fn index_set(mut self, idx: Idx, val: Self::Output)
  }
  ```
- **Interface Method Effects:** A pure `fn` method in an `interface` requires strictly pure `impl`s. An `effect fn` method in an `interface` accepts either pure or effectful `impl`s (effect-polymorphic per concrete `impl` under static dispatch); for `dyn Interface` object safety, effectful methods must declare a closed effect ceiling (e.g., `effect<io, fs> fn`) so callers know the static upper bound.
- **Super-Interface Bounds:** An interface may require one or more super-interfaces (`pub interface IndexMut[Idx]: Index[Idx]`). Implementing a sub-interface requires the type to also implement all of its super-interfaces, and a generic bound `T: IndexMut[usize]` automatically implies `T: Index[usize]`.
- **Default Methods:** Interfaces may supply default method implementations that implementors inherit or override. (If a default method performs side effects, its lowered `BundleId` is stamped from the interface's defining bundle; interfaces with effectful default methods cannot live in `$caller` bundles without explicit importer binding.)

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
   - **Disjoint-Place Aliasing Check:** Within a single call, passing overlapping mutable places as two `mut` arguments (e.g., `swap(mut v, mut v)` or `merge(mut a.b, mut a)`) is a **compile-time error** (preventing lost write-backs without needing a borrow checker). Passing the same binding once as `mut` and once as read-only (`append(mut b, b)`) is safe and allowed (the read copy is `dup`'d first, triggering CoW).
   - **Nested `Place` Path-Copy CoW Lowering:** Mutating a nested place (`state.grid[i].push(5)` or `a.b.c = 10`) lowers in Stage 4 to root-to-leaf CoW uniqueness enforcement, moving the inner slot out (preserving `rc == 1`), applying the mutation, and writing the updated value back along the path.
   - At lowering time, in-out `mut` transfers `v` into the callee and writes the updated value back alongside the return value (`(v, ret) = push(v, 1)`).
3. **Uniform Function Call Syntax (UFCS), Cross-Module Overload Merging & Tier Order:**
   - When resolving `x.foo(a, b)`, the compiler checks in strict tier order:
     1. Record field `x.foo` (if `x` is a non-opaque record containing a callable field `foo`).
     2. In-scope `interface` method `foo` implemented for `x`'s concrete type (resolved **most-specific to least-specific**).
     3. In-scope free function `foo(x, a, b)` via UFCS, including overloaded `fn foo` definitions (resolved **most-specific to least-specific** by receiver / first-parameter signature in **lexical scope**).
   - Importing two `fn`s of the same name from different modules with **distinct** receiver signatures merges them into the local UFCS overload set; importing two `fn`s with **identical** receiver signatures is a compile-time collision error (resolve with `use mod::foo as bar`).
4. **Most-Specific-to-Least Row Dispatch (Strict Subsumption Partial Order):**
   - Both `impl Interface for ...` specializations and overloaded free functions (`fn foo(self, ...)`) are ordered by **strict type subsumption** (`A` is more specific than `B` iff every concrete type accepted by `A` is also accepted by `B`, and not vice versa):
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
- **Immutable Value-Capture Only:** Single-thread closures capture outer bindings by Perceus RC value (`dup` on capture, `drop` when the closure is freed).
- **No Mutable Outer Captures & No Affine Captures:** If a closure references an outer `mut` local variable, it captures an **immutable CoW snapshot** of its value at closure-creation time. Attempting to mutate an outer `mut` variable from inside a closure is a **compile-time error** (use a `for`/`while` loop or return an updated value instead). Regular `fn(...)` closures also **cannot capture affine (`move`-only) values** (keeping a single repeatable `fn` function type with zero `Fn`/`FnOnce` split—use `spawn(move ...)` / `Fiber.new(move ...)` for one-shot ownership transfers, or pass affine handles as parameters to the closure).
- **Guarantee:** Forbidding shared mutable capture cells guarantees closures can **never** create Perceus reference cycles (e.g., a closure capturing a mutable cell pointing back to itself).
- **Cross-Thread Closures:** Closures passed to `spawn` or `Fiber.new` require explicit `move`/`copy` capture lists (Section 4.1–4.2).

```blowfish
let scale = 10
let mul = fn(x) { x * scale }                  // Pure closure capturing `scale`
let log_val = effect fn(x) { io.println(x) }   // Effectful closure (<io>)
```

### 3.8 Runtime Doc Metadata (`///`)
Doc comments (`///`) are first-class metadata preserved past compilation into the binary's static read-only data (`.rodata`), enabling runtime introspection, self-documenting CLIs, REPL `:doc`, and automated tool/schema generation without duplicating docstrings:

- **Attached Targets:** Functions (`fn`, `effect fn`), nominal types (`type`, `opaque type`), transparent aliases (`alias`), `interface`, interface methods, record fields, and modules (`//!`).
- **Static Zero-Cost Storage:** Doc strings are emitted as **immortal static `Str` constants** in `.rodata` (no heap allocation, no startup cost; `dup`/`drop` skip immortal RC sentinels).
- **Introspection API (`std::meta`):**
  ```blowfish
  type DocMeta = {
      name: Str,
      module: Str,
      kind: [#Fn | #Type | #OpaqueType | #Alias | #Interface | #Field | #Module],
      doc: Str?,          // null if no `///` doc comment was written
  }

  /// Parses a positive bonus score from text.
  fn parse_bonus(raw: Str) { ... }

  effect fn show_help() {
      // Functions & `dyn Interface` values pass by value:
      let d: Str? = meta.doc(parse_bonus)
      let info: DocMeta = meta.info(parse_bonus)
      // Types, opaque types, aliases, interfaces & fields pass via generic type argument:
      let user_info: DocMeta = meta.info[User]()
      let field_info: DocMeta? = meta.field_info[User]("name")
      let mod_info: DocMeta = meta.module_info()
      io.println(info.name + ": " + (d ?? "(undocumented)"))
  }
  ```
- **Dynamic Dispatch Support:** Each `dyn Interface` vtable includes a pointer to the concrete type's static `DocMeta` descriptor so runtime inspection also works across trait objects.
- **Release Size Escape Hatch:** Doc metadata is **retained by default**; an optional `--strip-docs` compiler flag can drop `.rodata` doc strings (making `doc` return `null`) for minimal-size embedded builds.

### 3.9 Generics & Polymorphism
Blowfish combines **Hindley-Milner automatic generalization**, **unambiguous square-bracket `[...]` generic syntax** (eliminating Rust's `<...>` turbofish ambiguity), and **zero-cost compile-time monomorphization**.

#### Unified `[...]` Generic Parameters
A single `[...]` parameter list handles all forms of static polymorphism:
- **Type parameters:** `fn swap[A, B](a: A, b: B)`
- **Interface bounds (`+` for multiple bounds):** `fn bucket[T: Hashable + Display](item: T, size: u64) -> u64`
- **Const generics (`const N: usize`) & `const` Declarations:** Compile-time integer constants for fixed-size arrays `[T; N]` (including valid zero-length `[T; 0]` arrays) and basic constant expressions (e.g., `[T; N + 1]`) evaluated with **checked arithmetic** at monomorphization time (overflow, underflow such as `[T; N - 1]` when `N == 0`, or division by zero fails compilation with `E_CONST_EVAL`). Top-level `const` items support scalars, `Str`/`Bytes`, and constant arrays/records/nominal values stored as immortal `.rodata` (`rc = u64::MAX`).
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
- **Full HM Inference:** Local and private functions generalize automatically without annotations; explicit `[...]` and type signatures are optional on `pub fn` (though recommended on public boundaries for API stability and clear `DocMeta`).
- **Monomorphization & Perceus RC Synergy:** Stage 3 specializes every generic function, const-generic `[T; N]`, and row-polymorphic `{ name: Str, ..r }` per concrete call site. Field offsets become fixed byte offsets, and Perceus RC elides `dup`/`drop` completely for unboxed scalar `T` while emitting precise RC & `assert_unique` for heap `T`.
- **Opt-In Dynamic Dispatch:** Use `dyn Interface` whenever heterogeneous containers or a single non-monomorphized code path is preferred.
- **Compile-Time Restrictions:**
  - **No polymorphic recursion:** Recursive calls that construct infinitely growing type arguments (e.g., `fn f[T](x: T) { f(RawVal.alloc(x)) }`) are rejected at compile time because monomorphization would not terminate.
  - **Concrete FFI exports:** `extern "C"` functions cannot be generic and must export concrete monomorphized signatures.

---

## 4. Memory Model, Mutability & Concurrency (Perceus RC)

Blowfish replaces Rust's borrow checker and lifetimes with **Perceus Reference Counting**:

1. **Precise Compile-Time Non-Atomic RC:** The compiler inserts `dup` (increment) and `drop` (decrement/free) operations in the custom Perceus IR so objects are freed immediately after their last use (garbage-free, deterministic destruction). **There is zero atomic RC anywhere in user-space Blowfish.**
2. **FBIP (Functional But In-Place) Reuse:** When a value is destructured or updated and its runtime reference count is `1` (uniquely owned), Perceus reuses the existing heap allocation in-place with zero new allocation.
3. **Immutable by Default, Opt-in Value-Semantic `mut` (CoW):**
   - Bindings and parameters are immutable by default.
   - Marking a binding `mut` allows rebinding and mutating fields/array elements.
   - **Copy-on-Write (CoW) Semantics:** Mutating a `mut` heap value checks uniqueness (`rc == 1`). If unique, it mutates in-place in $O(1)$; if shared (`rc > 1`), Perceus clones the node/buffer first and mutates the unique copy.

```blowfish
fn set_first(mut arr: [Int; 4], val: Int) -> [Int; 4] {
    arr[0] = val
    arr
}
```

**Key Guarantee — Pure-Data Cycle Freedom & Affine OS/Concurrency Resources:**
- **Cycle-Free Pure Perceus Values:** Because safe Blowfish has value-semantic `mut` and no shared mutable heap references, **pure Perceus data values cannot construct reference cycles**. Pure Perceus RC therefore guarantees zero memory leaks on regular data without a tracing GC or backup cycle collector.
- **Compile-Time Affine (`move`-Only) Resource Types & Second-Class Borrowing:** Non-duplicable OS and concurrency handles—`Fiber[Y, R, E]`, `Receiver[T]`, `RawPtr[T]`, `JoinHandle`, `File`, `Socket`, `Poller`, and `ChildProcess`—have a built-in structural **affine (non-`Dup`)** kind:
  - Assigning, storing, returning, or passing an affine value to a **`move` parameter** (`fiber.resume(move self)`, `worker.join(move self)`, `File.close(move self)`, `tx.send(move v)`) **moves** ownership rather than emitting Perceus `dup`—using the binding afterward is a **compile-time error**.
  - **Zero-Lifetime Call-Scoped Borrow:** Passing an affine value to an **unmarked parameter/receiver** (`rx.recv()`, `sock.read()`, `poller.register_read(...)`, `db_exec(db, sql)`) or `mut` receiver temporarily **borrows** it strictly for the duration of the call—the callee may invoke non-`move` operations on it, but **cannot** store it in a heap/return value, capture it in `spawn`/`Fiber.new`, or pass it to a `move` parameter.
  - Any record, variant, tuple, or array containing an affine field is automatically affine, cannot be `copy`d across threads, and cannot be coerced into a `copy`-able `dyn (Interface + Copyable)` trait object (plain `dyn Interface` is `move`-only across threads unless bounded by `+ Copyable`). Regular `fn(...)` closures cannot capture affine values (preserving a single repeatable `fn` type with zero `Fn`/`FnOnce` split).

### 4.1 Concurrency: OS Threads, MPSC Channels, Deadlock Detection & Strict `move` / `copy`
Blowfish uses **OS threads** and **typed MPSC channels (`Channel[T]`)** (with blocking `send`/`recv` and non-blocking `try_send`/`try_recv`) with **strict heap isolation**—there is **no** `Shared[T]` or atomic-RC sharing of regular user values across threads.

- **Channel Semantics, Self-Cycle Guard & Go-Style Deadlock Detection:** `Channel[T]` is a runtime-internal synchronization primitive (its internal queue and endpoint refcounts use atomics inside the Rust runtime, while **all user-space Perceus RC remains 100% non-atomic**). `Sender[T]` is cloneable (`tx.clone()`) for multi-producer single-consumer (MPSC) fan-in; `Receiver[T]` is affine (`move`-only).
  - `tx.send(move v) -> [#Ok(()) | #Closed(T)]` (returns unsent `T` if the receiver has dropped).
  - `rx.recv() -> [#Ok(T) | #Closed]` (returns `#Closed` once all senders are dropped and the queue is drained).
  - `rx.try_recv() -> [#Ok(T) | #Empty | #Closed]`.
  - **Self-Cycle & Global Deadlock Detection (Go-Style):** Because runtime queues hold values internally, sending a channel's own single-consumer `Receiver` into itself (directly or inside a suspended `Fiber`) would create an uncollectable cycle/deadlock. During `tx.send(move v)`, the isolation walk checks if `v` transitively contains `tx`'s own `Receiver` handle—if so, it immediately fails fast with **`DeadlockError`** (exit `101`). Additionally, `libbf_rt` tracks runnable vs channel/join-blocked Blowfish OS threads (with the **waker** atomically transitioning a woken thread from `BLOCKED → RUNNABLE` *before* releasing the channel lock to prevent ping-pong wakeup races, and counting only Blowfish channel/join waits—never `Poller`, socket I/O, `time.sleep`, or FFI calls): if all live Blowfish threads become simultaneously channel/join-blocked with zero runnable threads remaining, the runtime aborts with a structured **`DeadlockError`** diagnostic (exit `101`). *(Under `--staticlib` or when foreign `ffi` threads may exist, global deadlock abort is automatically disabled while deterministic `Channel.send` self-cycle detection remains always active.)*

Crossing a thread boundary (`spawn`, `Channel.send`) is **explicitly directed** by two first-class keywords—**`move`** and **`copy`**:

1. **`move <expr>` (Zero-Copy Isolated Transfer — Fail Fast):**
   - **Compile-time consumption & alias rejection:** Consumes the binding in the sending scope; using it afterward is a compile-time error. Obvious same-scope aliases that remain live after `move` are rejected at compile time by Perceus liveness analysis.
   - **Runtime isolated-graph transfer (DAG-safe, linear $O(V+E)$):** At the thread boundary, `move` guarantees **zero-copy transfer** ($O(1)$ for flat buffers/scalar-element containers like `Bytes` or `Vec[Int]`; linear $O(V+E)$ for nested heap graphs). Immortal `.rodata` constants (`rc == u64::MAX`) are trivially transferable. On the fast path (`rc == 1` at each node), `assert_unique` checks headers directly; if it encounters a node with `1 < rc < u64::MAX`, it switches to an **internal-edge counting isolation walk** across the moved graph—incrementing `internal_hits[p] += 1` on every edge while pushing `p`'s children onto the worklist **only on the first visit to `p`**—succeeding zero-copy whenever every visited node satisfies `internal_hits[p] == p.rc` (so isolated multi-level DAGs like `Packet { header: raw.slice(0..4)?, body: raw.slice(4..)? }` or `Vec[Str]` with repeated strings transfer cleanly with zero false positives and zero exponential blowup!). Only if any node has `internal_hits[p] < p.rc` (a genuine **external** alias still alive on the sending thread) does `move` **fail fast** (`MoveAliasedError`, exit `101`). Callers intending to keep a local alias must explicitly write `copy <expr>` (or `.compact()`).
2. **`copy <expr>` (Explicit Isolated Deep Clone):**
   - **Non-consuming:** The original binding remains valid in the sending thread.
   - **Runtime transfer:** Explicitly deep-copies the value graph with fresh non-atomic RC headers (`rc == 1`) for the receiving thread, ensuring complete heap isolation (immortal `.rodata` constants with `rc == u64::MAX` may be shared as-is without copying).
3. **Thread-Boundary Enforcement & Zero Data Races:**
   - Every heap-allocated value captured by `spawn` or sent over a `Channel[T]` must specify `move` or `copy` (trivial scalar primitives like `Int`, `Float`, `Bool`, `Unit` are copied by value automatically; bare `Ident` captures in `spawn(...)` / `Fiber.new(...)` require binding sub-expressions first).
   - **Affine Types (`RawPtr[T]`, `Receiver[T]`, `Fiber[Y, R, E]`, OS Handles):** Affine types do **not** support `copy` and can only cross thread/fiber boundaries via explicit `move`—statically preventing unsynchronized C/OS data races, double-frees, and quota corruption. Plain `dyn Interface` is likewise `move`-only across threads; use `dyn (Interface + Copyable)` when `copy` across threads is needed.
   - Because no two OS threads ever hold pointers to the same mutable Perceus RC header, data races on regular values are impossible by construction and blocking C/Rust FFI calls work naturally without stalling a green-thread scheduler.

```blowfish
effect fn process_in_background(payload: Bytes, config: { retries: Int }) {
    let (tx, rx) = Channel.new()

    // Explicit capture list directs thread transfer per variable:
    // - `move payload`: consumed here; O(1) pointer transfer (fails fast if rc > 1)
    // - `copy config`: kept usable here; isolated clone sent to worker
    // - `move tx`: channel sender moved to worker (or `tx.clone()` for MPSC)
    let worker = spawn(move payload, copy config, move tx) {
        let h = hash(payload)
        let _ = tx.send(move h)
    }

    // `config` is still valid here; using `payload` or `tx` here is a compile error.
    io.println("Retries: " + config.retries.to_str())
    if let #Ok(digest) = rx.recv() {
        io.println("Hash: " + digest.to_str())
    }
    worker.join()
}
```

### 4.2 Isolated Stackless `Fiber` & Inferred `yield(Y)` Effect (Library-Level M:N Reactors)
Rather than baking an opinionated green-thread runtime or `async`/`await` function coloring into the compiler, Blowfish combines its **automatic effect inference** with **compiler-transformed stackless coroutines** (`std::conc::Fiber`) and OS readiness polling (`std::io::Poller`) so full **M:N work-stealing green-thread reactors** can be written cleanly as libraries:

1. **Non-Blocking Channel & OS I/O Poller (`std::io::Poller`):**
   - `Channel.try_send` / `Channel.try_recv` return immediately without blocking the OS thread.
   - `Poller` wraps OS readiness APIs (`epoll` on Linux, `kqueue` on macOS, Wepoll/IOCP-readiness on Windows) for multiplexing non-blocking cross-platform `Socket` handles. Each `Socket` exposes a lightweight copyable `PollToken` (`sock.poll_token() -> PollToken`) so a `Fiber` can yield `#WaitRead(sock.poll_token())` while continuing to own its affine `Socket` across the yield point.
2. **Isolated Stackless `Fiber[Y, R, E]` (`std::conc::Fiber`) with Inferred `yield(Y)` & Suspended Effects `E`:**
   - Calling `Fiber.yield(val)` introduces a compiler-inferred **`yield(Y)`** effect (part of `conc`, row-polymorphic over `#Tag` variants). Just like `Channel.send`, yielding a heap-allocated value out of a `Fiber` enforces **`move` / `copy` isolation** (`Fiber.yield(move buf)` / `Fiber.yield(copy buf)`; scalars and copyable `PollToken` pass automatically)—guaranteeing that a `Fiber`'s suspended frames remain a **100% isolated heap island** with zero aliases shared with the caller thread!
   - **Zero `async`/`await` Coloring:** Any `effect fn` calling `Fiber.yield(...)` (directly or transitively, including through monomorphized higher-order functions like `map` or `for_each`) automatically infers `yield(Y)` and compiles in Stage 4 (Perceus IR) into a **Perceus-managed state-machine frame** (`{ resume_fn, drop_fn, parent_frame, state, saved_locals... }`) rooted under a `Fiber` header `{ rc, owner_bundle_id, frame_bytes, active_frame }`. Pure `fn`s and non-yielding `effect fn`s remain zero-overhead OS-stack functions.
   - **Effect Soundness (`Fiber[Y, R, E]`):** `Fiber.new(move ..., copy ...) { ... }` (and `Fiber.try_new(...) { ... }`) enforces identical `move` / `copy` isolation as `spawn`, **discharges** `yield(Y)` (nesting `Fiber.new` inside another `Fiber` discharges only the inner body's `yield`), and **captures all remaining body effects into the HM-inferred effect-row parameter `E`** (`Fiber[Y, R, E]`). Creating a fiber requires `<conc>`, and **`fiber.resume(move self)` carries effect `<conc, E>`**—guaranteeing that side effects (`fs`, `net`, `ffi`) inside a fiber can never execute inside a pure `fn` or silently bypass an explicit `effect<...>` ceiling! M:N reactors stay polymorphic over `e` (`Fiber[WaitOp, Unit, e]`).
   - **Affine Consuming `resume` API (Zero Double-Resume):** `Fiber[Y, R, E]` is an **affine (`move`-only)** type, and `fiber.resume(move self)` **consumes** `self`, returning:
     `[#Yielded(Y, Fiber[Y, R, E]) | #Done(R) | #QuotaExceeded(QuotaError)]`
     Because the continuation `Fiber` is returned **only** in the `#Yielded` arm, resuming a completed or quota-aborted fiber is a **compile-time impossibility**!
   - **Recursion, Tail-Call Frame Reuse & $O(1)$ Trampoline:**
     - *Non-yielding recursion* inside a `Fiber` runs on the normal OS stack with zero overhead.
     - *Acyclic yielding calls* (`A -> B`) flatten **inline** into a single frame (zero extra allocation).
     - *Tail-recursive yielding calls* (`return crawl(next)`) reuse the current frame **in-place** ($O(1)$ memory, zero allocation).
     - *Direct & mutual yielding recursion* (`f -> f`, `a -> b -> a`, detected via call-graph SCC in Stage 3/4) automatically heap-allocates parent-linked child frames (`bf_rt_fiber_frame_alloc`, checked against `max_fiber_frame_kb`) driven by an **`active_frame` trampoline**—giving **$O(1)$ resume at any depth** and **zero OS stack growth**.
   - **Deterministic Per-State Iterative Cleanup & Frame Quota Errors:** Stage 4 emits **per-suspension-state drop tables** inside each frame's `drop_fn(cur)` so partially moved-out locals/fields (such as an in-out `mut state.buf` temporarily moved into a yielding child call) are owned strictly by the active child frame and never double-dropped on cancellation. Dropping an unfinished `Fiber` walks `cur = active_frame` up through `cur = cur.parent_frame` iteratively (zero OS stack recursion), freeing each frame and calling `bf_rt_fiber_drop(owner_bundle_id)`. If a recursive `bf_rt_fiber_frame_alloc` exceeds `max_fiber_frame_kb` under `"on_violation": "error"`, the trampoline runs this iterative cleanup and returns `#QuotaExceeded(QuotaError)` directly from `fiber.resume(move self)` without polluting user function signatures.
   - **Compact Footprint, Portable Codegen & $O(1)$ Work Stealing:** Each suspended `Fiber` stores only its live locals across yield points (~64–512 bytes, scaling to millions of fibers) using **100% portable Cranelift IR** (zero platform-specific stack-swap assembly). Because `Fiber` is affine (`rc == 1`) and `Fiber.yield` enforces heap isolation, a suspended `Fiber` is a completely isolated heap island and can be **`move`d between OS worker threads in $O(1)$** over a `Channel` with zero atomic RC (checking its frame chain only if the fiber transitively holds `Receiver` handles for `Channel.send` self-cycle detection).

```blowfish
// Unmarked affine `sock: Socket` is call-scoped borrowed; `sock.poll_token()` is copyable!
// Inferred: effect<net, yield(#WaitRead(PollToken))> fn(Socket) -> Bytes
effect fn nonblocking_read(sock: Socket) -> Bytes {
    Fiber.yield(#WaitRead(sock.poll_token()))
    socket_read_ready(sock)
}

// Inferred: effect<net, yield(#WaitWrite(PollToken))> fn(Socket, Bytes) -> Unit
effect fn nonblocking_write(sock: Socket, data: Bytes) {
    Fiber.yield(#WaitWrite(sock.poll_token()))
    socket_write_ready(sock, data)
}

// Inferred automatically via row polymorphism:
// effect<net, yield([#WaitRead(PollToken) | #WaitWrite(PollToken)])> fn(move Socket) -> Unit
effect fn handle_connection(move sock: Socket) {
    let req  = nonblocking_read(sock)        // Call-scoped borrow of `sock`
    let resp = build_response(req)           // pure fn: normal OS-stack call, 0 frame overhead
    nonblocking_write(sock, resp)            // Call-scoped borrow of `sock`
    Socket.close(move sock)                  // Explicit consuming close
}

// Discharges `yield(...)` into Fiber[WaitOp, Unit, <net>]
effect fn enqueue_connection(move sock: Socket, reactor_tx: Sender[Fiber[WaitOp, Unit, <net>]]) {
    let fiber = Fiber.new(move sock) {
        handle_connection(move sock)
    }
    let _ = reactor_tx.send(move fiber)
}

// Effect-polymorphic M:N green-thread worker step (inferred: effect<io, conc, e>)
effect fn run_worker[e](rx: Receiver[Fiber[WaitOp, Unit, e]], poller: Poller) {
    while let #Ok(fiber) = rx.recv() {       // `recv(self)` borrows `rx`; receives Fiber via O(1) move
        match fiber.resume() {               // `resume(move self)` consumes `fiber`; propagates `<conc, e>`
            #Yielded(#WaitRead(tok), next)  => poller.register_read(tok, move next)
            #Yielded(#WaitWrite(tok), next) => poller.register_write(tok, move next)
            #Done(())                       => ()     // Frame chain & quota cleanly released
            #QuotaExceeded(err)             => io.eprintln("Fiber killed ({err.limit} KiB frame limit)")
        }
    }
}
```

**Stackless Fiber Constraints:**
- **No unhandled `yield(Y)` at thread roots:** `main()` and `spawn(...) { ... }` bodies must have an empty `yield` row—an undischarged `yield(Y)` reaching `main` or `spawn` is a compile-time error (`E_UNHANDLED_YIELD`).
- **No yielding across foreign FFI frames:** `Fiber.yield` cannot suspend through an `extern "C"` or `extern "rust"` stack frame; blocking FFI work should be dispatched to an OS thread via `spawn`.
- **`dyn Interface` suspension:** Because `dyn Interface` calls are not monomorphized, an interface method intended to yield through `dyn` must declare `effect<..., yield(Y)>` in its signature so its vtable uses the suspendable frame ABI.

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
| `conc` | Spawning OS threads, blocking channel/sync operations, stackless `Fiber`s (including compiler-inferred `yield(Y)` discharged by `Fiber.new`) |
| `ffi` | Calling `extern "C"` / Rust FFI functions |

*(Optional explicit effect constraints on public APIs, e.g., `pub effect<io, fs> fn load(...)`, restrict the inferred row to at most the listed effects; bare `effect fn` accepts and infers any subset. Fine-grained capability restrictions for all 8 effects are enforced by the Blowfish Runtime via `bundle.json`; see [RUNTIME.md](./RUNTIME.md).)*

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
// Inferred: effect<io, fs> fn(Str) -> [#Ok(Str) | #IoError(Str) | #PermissionDenied(PolicyError)]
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
Recoverable errors do **not** require `effect fn`—they are ordinary structural variant values. The postfix `?` operator operates strictly on `[#Ok(T) | ..r]` variants (never on nullable `T?`, which uses `?.`/`??`): it unwraps `#Ok(val)` and automatically forwards every other variant in the expression's row into the enclosing function's inferred return type, with **zero `From` conversion boilerplate**. Because `#Tag` variants are structural, two `?` sites in the same function forwarding the same tag name (e.g., `#Err(Str)` and `#Err(i32)`) must unify their payload types—incompatible payloads on the same tag are a compile-time type error (use distinct descriptive tags such as `#InvalidInt(Str)` or `#IoError(Str)`). `return`, `break`, `continue`, and `?` are lexically scoped to their innermost enclosing `fn`/closure/loop and never jump across closure, `spawn`, or `Fiber.new` boundaries.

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
- **Private by Default:** All top-level `fn`, `type`, `opaque type`, `interface`, and `const` declarations are module-private unless prefixed with `pub`.
- **Explicit Imports (`use`) & Module Member Access:** No glob `use foo::*` imports in idiomatic code (discouraged/linted so LLMs always know where every symbol originates). Importing a module (`use std::io`) binds its namespace identifier, whose items may be accessed via `.` (`io.println(...)`) or `::` (`std::io::println(...)`). Shadowing an imported module binding with a local `let` triggers a compiler warning (use `::` to disambiguate explicitly).
  ```blowfish
  use std::io
  use std::collections::Vec
  use net::http::{Client, get}
  use math::vector as vec
  ```
- **Bundles & Manifests:** A project is packaged as an `app` or `lib` **bundle** with a `bundle.json` manifest (declaring bundle metadata, effect restrictions, Blowfish dependencies, and optional Rust/Cargo FFI dependencies) and a deterministic `bundle.lock`. See [RUNTIME.md](./RUNTIME.md) for the full bundle, audit, and capability model.

---

## 7. Rust FFI Compatibility & Interop

Because Rust does not guarantee a stable native ABI across compiler versions, Blowfish achieves seamless, zero-surprise Rust interoperability through two complementary layers:

### 7.1 Direct `extern "C"` & `repr(C)` Layer
- All Blowfish numeric and scalar primitives (`i8..i128`, `u8..u128`, `isize`, `usize`, `f32`, `f64`, `Bool`, `Char`) match Rust's exact byte size and alignment. Across `extern "C"` boundaries: `Bool` passes `0`/`1` and normalizes non-zero C returns to `1`; raw `Char` is disallowed in `extern "C"` (pass/return `u32` and validate via `Char.from_u32` to prevent invalid Unicode surrogate UB); and `i128`/`u128` follow Rust 1.78+ C ABI (prefer `extern "rust"` for 128-bit interop on Windows MSVC where standard C lacks `__int128`).
- `repr(C)` fixes field ordering and alignment of flat nominal records and fixed-size arrays `[T; N]` to C/Rust `#[repr(C)]` layout. To prevent ABI and RC corruption, `repr(C)` records may only contain C-ABI scalars, fixed arrays of `repr(C)` types, `RawPtr[T]`/`RawPtr[T]?`, and other `repr(C)` records—never Perceus-managed heap pointers (`Str`, `Bytes`, `RawVal`, `RawBuf`, closures); use `extern "rust"` (`BfStr` / `BfBytes`) for heap-managed buffers.
- **Passing `repr(C)` Structs in `extern "C"`:**
  1. **By Value (`a: Point` → C `Point`):** Lowered in Stage 5 (Cranelift) to each target's exact C ABI (`SystemV` x86_64 register splitting/`sarg`/`sret`; `WindowsFastcall` 1/2/4/8-byte scalar register vs hidden stack pointer + `sret`; `AAPCS64` HFA/`sret`). For Perceus-boxed `> 32`-byte `repr(C)` structs, the compiler reads from `payload_ptr` (`ptr + 8`, stripping the 8-byte Perceus `rc` header) before passing per C ABI.
  2. **By Read-Only Pointer (`ref m: Matrix4` → C `const Matrix4*`):** Zero-copy call-scoped pointer directly to the struct payload (`ptr + 8` if Perceus-boxed, or stack-slot address if unboxed; valid strictly for the duration of the FFI call).
  3. **By Mutable In-Out Pointer (`mut p: Point` → C `Point*`):** Integrates directly with Blowfish's value-semantic in-out `mut` CoW—Perceus guarantees `rc == 1` (CoW-cloning first if shared) before handing `&mut payload` to C, and writes the updated value back on return.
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
1. Reads `extern "rust"` signatures and audited Cargo dependencies declared in `bundle.json` (requires explicit `ffi` opt-in; see [RUNTIME.md](./RUNTIME.md)). For real-world crates whose public API uses builders/traits/structs rather than flat free functions (such as `flate2`), the bundle may declare an audited Rust glue file under `ffi.rust_bridge` (e.g., `"rust_bridge": "ffi/bridge.rs"`) compiled directly into the synthesized bridge crate.
2. Emits a thin Rust shim crate (`#[no_mangle] pub extern "C" fn __bf_ffi_...`) that marshals between standard Blowfish C-ABI descriptors (scalars, `repr(C)` structs, `RawPtr[T]`, `T?`, `BfStr { ptr, len }`, `BfBytes { ptr, len }`, `BfResult { tag, ok, err }`) and native Rust types (`&str`/`String`, `&[u8]`/`Vec<u8>`, `Option<T>`, `Result<T, E>`). Every generated shim wraps its Rust call in `std::panic::catch_unwind`, routing any Rust panic cleanly into `bf_rt_panic` (exit `101`) instead of unwinding across `extern "C"`.
3. Allocates returned buffers through Blowfish's `bf_alloc_bytes` / `bf_alloc_str` runtime entry points (giving them fresh `rc = 1` Perceus headers) so Blowfish frees them deterministically with zero leaks.
4. **Effect Safety:** Every `extern "C"` and `extern "rust"` call automatically carries the `ffi` effect—foreign code can never silently run inside a pure `fn`.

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
[4. Custom Perceus IR]         (SSA block-parameter IR, borrow inference, non-atomic
   │                            `dup`/`drop`, FBIP reuse tokens, CoW lowering,
   │                            monomorphized fail-fast `move` & recursive `copy`)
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
| Scalars (`Int`, `Float`, `Bool`, `Char`, `Unit`) | Unboxed CPU register / stack | No | `{ tag: u8, val: T }` |
| Small flat records & non-recursive variants (`<= 32` bytes) | Unboxed stack/register struct (or `{ tag, payload }`) | No | `{ tag: u8, val: T }` |
| Small fixed arrays `[T; N]` (`<= 32` bytes) | Inline stack array | No | `{ tag: u8, val: T }` |
| `Str`, `RawVal[T]`, `RawBuf[T]` | Perceus heap pointer (`mimalloc`) | Yes (`{ rc: u64, ... }`) | **`0x0` null-pointer niche** (0 overhead) |
| `Bytes` | Unboxed 24-byte view `{ buf: RawBuf[u8], offset: usize, len: usize }` | Yes (on `buf`) | **`buf == 0x0` null-pointer niche** (0 overhead) |
| Recursive ADTs, large records/arrays (`> 32` bytes), closures with captures | Perceus heap pointer (`mimalloc`) | Yes (`{ rc: u64, ... }`) | **`0x0` null-pointer niche** (0 overhead) |
| `RawPtr[T]` (`std::ffi`) | Unboxed machine pointer (opaque C handle) | No | **`0x0` null-pointer niche** (0 overhead) |
| `dyn Interface` | Fat pointer `{ data_ptr, vtable_ptr }` | Yes (on `data_ptr`) | `data_ptr == 0x0` niche |

**Perceus Heap Header Formats:**
- **Standard Boxed Node (`RawVal[T]` / Record / Variant / Closure):** `[ rc: u64 | payload... ]` (8-byte header; `rc` is **non-atomic**, starts at `1`; `rc == u64::MAX` marks **immortal static `.rodata` constants** such as string/byte literals and `///` doc metadata, skipped by `dup`/`drop`).
- **`RawBuf[T]` / `Str` Flexible Buffer:** `[ rc: u64 | cap: usize | init_len: usize | data: T[cap] ]`. (`Bytes` holds `{ buf: RawBuf[u8], offset, len }` and marshals to FFI `BfBytes { ptr: buf.data + offset, len }`.)
- **`dyn Interface` Vtable:** Contains function pointers for interface methods, a type `drop` hook, an `assert_unique` hook (for `move`), an optional `deep_clone` hook (present for `dyn (Interface + Copyable)`—absent for affine types), and a static pointer to the concrete type's `DocMeta` descriptor.
- **Null Sentinel:** `0x0` pointer (`rc` is never dereferenced on `null`; `dup(null)` and `drop(null)` are fast branch/no-op checks, and setting `x = null` drops the old value and writes `0x0`).
- **Default Allocator:** `mimalloc` (thread-local size-class slabs; zero lock contention under Blowfish's thread-isolated heaps).

### 8.3 Custom Perceus IR (Blowfish SSA Block-Parameter IR)

The mid-level IR uses **SSA basic blocks with typed block parameters** (no PHI nodes—mapping 1:1 to Cranelift CLIF and MLIR) augmented with explicit ownership and Perceus RC instructions.

#### Ownership & Borrow Inference
Before inserting RC operations, a **borrow inference pass** (Koka / Lean 4 style) analyzes each monomorphized function's parameters:
- Parameters that are only read (never stored in an escaping structure, returned, or mutated in-out) are marked **`borrowed`**—callers pass them without emitting `dup`/`drop`.
- Parameters that are stored, returned, or mutated in-out are marked **`owned`**—ownership transfers cleanly into the callee.

#### Core Perceus IR Instruction Set
| Instruction | Semantics |
| :--- | :--- |
| `dup %x` | Non-atomic `if %x != 0 && %x->rc != u64::MAX { %x->rc += 1 }` (no-op for unboxed POD types and immortal `.rodata` constants) |
| `drop %x, TypeId` | Non-atomic `if %x != 0 && %x->rc != u64::MAX { if --%x->rc == 0 { drop_fields(%x); mi_free(%x) } }` |
| `is_unique %x -> %b` | `%b = (%x != 0) && (%x->rc == 1)` (`u64::MAX` returns `false`, triggering CoW on `.rodata` buffers without mutating `.rodata`) |
| `drop_reuse %x -> %tok` | If `%x != 0 && %x->rc == 1`, drops child fields and returns `%x` as reuse token `%tok`; else if `%x != 0 && %x->rc != u64::MAX`, decrements `rc` and returns `null` token; else returns `null` token |
| `alloc_reuse %tok, Size -> %p` | If `%tok != 0`, reuses `%tok` in-place (`rc = 1`); else calls `mi_malloc(Size)` (`rc = 1`) |
| `assert_unique %x, TypeId [, %chan]` | Monomorphized isolation check for `move`: treats `rc == u64::MAX` (immortal `.rodata` literals) as trivially transferable; fast-paths `rc == 1` nodes, and on encountering `1 < rc < u64::MAX` switches to a linear $O(V+E)$ **first-visit-only internal-edge counting walk** (incrementing `internal_hits[p] += 1` per edge, pushing children only on first visit to `p`) so isolated multi-level DAGs (`Packet { header, body }`, `Vec[Str]`) succeed zero-copy while genuine external aliases (`internal_hits < rc`) trap with `MoveAliasedError` (exit `101`). When `%chan` is provided (`Channel.send`), also rejects any `Receiver` matching `%chan` with `DeadlockError` (exit `101`) |
| `deep_clone %x, TypeId -> %y` | Monomorphized recursive clone for cross-thread `copy` (rejected at compile time for affine types): produces an isolated graph where every mutable heap node has fresh `rc = 1` (immortal `.rodata` constants with `rc == u64::MAX` are shared as-is) |
| `coro_alloc / fiber_resume / fiber_drop` | Stackless state-machine lowering for `Fiber[Y, R, E]`: enforces `move`/`copy` isolation on `Fiber.yield` heap payloads (keeping `Fiber` a strict heap island for $O(1)$ cross-thread `move`), runs SCC cycle detection to flatten acyclic yielding frames inline, reuses tail-recursive frames in-place, lowers recursive yielding calls to parent-linked frames (`bf_rt_fiber_frame_alloc`) driven by an $O(1)$ `active_frame` trampoline, and emits **per-suspension-state drop tables** (preventing double-drops of partially moved-out `mut` fields) with iterative deterministic `drop` and `#QuotaExceeded` unwinding (100% portable Cranelift IR, zero platform assembly) |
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

### 8.4 Cranelift Codegen, ABI & Runtime Safety

- **Backend Targets:**
  - **AOT (`cranelift-object`):** Emits native `.o` / `.obj` files linked with the tiny Blowfish C/Rust runtime (`mimalloc`, thread/channel/fiber/poller primitives) into standalone executables or Rust-linkable static libraries.
  - **JIT (`cranelift-jit`):** In-memory native execution for rapid compiler tests, scripting, and REPL workflows.
- **Calling Conventions:**
  - Internal Blowfish functions use Cranelift's `Fast` calling convention (supporting multi-value returns natively for in-out `mut self` desugaring `(updated_self, ret)`!).
  - `extern "C"` functions use the platform C ABI (`SystemV` / `WindowsFastcall`).
- **Runtime Safety & Panics:**
  - **Integer overflow:** Checked in debug builds (traps on overflow), wrapping in release builds; `--checked-overflow` compiler flag enables checked arithmetic in release builds too.
  - **Bounds checking:** Fixed arrays `[T; N]` and `RawBuf[T]` are bounds-checked at runtime (with obvious constant/loop-bound checks elided where provable).
  - **Non-Unwinding Process-Wide Fail-Fast Panics:** Unrecoverable faults (`MoveAliasedError`, `DeadlockError`, `InvalidExitCode`, index out-of-bounds, division by zero, explicit `panic(msg)`, or `"on_violation": "panic"` runtime policy faults) print a diagnostic and immediately abort the **entire process** without C++/DWARF stack unwinding—eliminating leaked heaps/FDs/quotas while keeping Cranelift codegen simple and binaries small. All recoverable failures use pure `#Tag` variants + `?`.

---

## 9. Formal Core Grammar (EBNF Summary)

```ebnf
Program        := ModuleDoc* Item*
ModuleDoc      := "//!" Text Newline
DocComment     := "///" Text Newline
Item           := DocComment* ( UseDecl | ConstDecl | TypeDecl | AliasDecl | InterfaceDecl | ImplDecl | ExternBlock | FnDecl )

UseDecl        := "use" ( Ident "::" )* ( ( Ident | PascalIdent ) ( "as" ( Ident | PascalIdent ) )?
                                        | "{" ImportItem ( "," ImportItem )* "}" )
ImportItem     := ( Ident | PascalIdent ) ( "as" ( Ident | PascalIdent ) )?
ConstDecl      := "pub"? "const" ( Ident | PascalIdent ) ":" TypeExpr "=" ConstExpr
TypeDecl       := "pub"? ( "repr(C)" )? "opaque"? "type" PascalIdent TypeParams? "=" TypeExpr
AliasDecl      := "pub"? "alias" PascalIdent TypeParams? "=" TypeExpr
InterfaceDecl  := "pub"? "interface" PascalIdent TypeParams? ( ":" BoundList )? "{" ( AssocType | FnDecl | FnSig )* "}"
AssocType      := "type" PascalIdent ( ":" BoundList )?
ImplDecl       := "impl" TypeParams? TypePath TypeArgs? "for" TypeExpr "{" ( AssocTypeBind | FnDecl )* "}"
AssocTypeBind  := "type" PascalIdent "=" TypeExpr
ExternBlock    := "extern" ( "\"C\"" | "\"rust\"" "from" StringLit ) "{" ExternFnSig* "}"
ExternFnSig    := EffectPrefix? "fn" Ident "(" ExternParamList? ")" ( "->" TypeExpr )?
ExternParam    := ( "mut" | "ref" )? Ident ":" TypeExpr

FnDecl         := "pub"? ( "extern" "\"C\"" )? EffectPrefix? "fn" ( TypePath "." )? Ident TypeParams?
                  "(" ParamList? ")" ( "->" TypeExpr )? Block
FnSig          := EffectPrefix? "fn" Ident TypeParams? "(" ParamList? ")" ( "->" TypeExpr )?
EffectPrefix   := "effect" ( "<" EffectItem ( "," EffectItem )* ">" )?
EffectItem     := Ident ( "(" TypeExpr ")" )?
Param          := ( "mut" | "ref" | "move" )? Ident ( ":" TypeExpr )?   (* `ref` permitted only on `extern "C"` fn *)

Block          := "{" Stmt* Expr? "}"
Stmt           := LetStmt | AssignStmt | WhileStmt | ForStmt | BreakStmt | ContinueStmt | ReturnStmt | ExprStmt
LetStmt        := "let" "mut"? Pattern ( ":" TypeExpr )? "=" Expr
AssignStmt     := Place "=" Expr
Place          := Ident ( "." Ident | "[" Expr "]" )*
WhileStmt      := "while" ( "let" Pattern "=" Expr | Expr ) Block
ForStmt        := "for" Pattern "in" Expr Block
BreakStmt      := "break" Expr?
ContinueStmt   := "continue"
ReturnStmt     := "return" Expr?

Expr           := RangeExpr
RangeExpr      := CoalesceExpr ( ( ".." | "..=" ) CoalesceExpr )?
CoalesceExpr   := LogicExpr ( "??" CoalesceExpr )?
LogicExpr      := CmpExpr ( ( "and" | "or" ) CmpExpr )*    (* mixing and/or requires parens *)
CmpExpr        := AddExpr ( CmpOp AddExpr )?               (* non-associative *)
AddExpr        := MulExpr ( ( "+" | "-" ) MulExpr )*
MulExpr        := UnaryExpr ( ( "*" | "/" | "%" ) UnaryExpr )*
UnaryExpr      := ( "-" | "not" | "move" | "copy" ) UnaryExpr | PostfixExpr
PostfixExpr    := Primary ( "." Ident TypeArgs? "(" ArgList? ")"
                          | "." Ident
                          | "?." Ident
                          | TypeArgs "(" ArgList? ")"      (* disambiguated from index by trailing `(`; call array element via `(arr[i])(x)` *)
                          | "(" ArgList? ")"               (* newline before `(` or `[` terminates stmt *)
                          | "[" Expr "]"
                          | "?" )*
ArgList        := Arg ( "," Arg )* ","?
Arg            := "mut"? Expr                              (* explicit `mut` required for non-`self` `mut` params *)

Primary        := Literal | "null" | ValuePath | TypePath TypeArgs? "." Ident
                | "#" PascalIdent ( "(" ArgList? ")" )?
                | NominalCtor | RecordLit | ArrayLit | TupleOrParen | IfExpr | MatchExpr | LoopExpr
                | ClosureExpr | SpawnExpr | FiberExpr
ValuePath      := ( Ident "::" )* Ident
NominalCtor    := TypePath TypeArgs? ( RecordLit | "(" ArgList? ")" )

IfExpr         := "if" ( "let" Pattern "=" Expr | Expr ) Block
                  ( "else" ( IfExpr | Block ) )?
MatchExpr      := "match" Expr "{" MatchArm* "}"
MatchArm       := Pattern ( "if" Expr )? "=>" Expr ( "," | ";" )?
Pattern        := OrPattern
OrPattern      := AtomPattern ( "|" AtomPattern )*
AtomPattern    := "-"? IntLit | "-"? FloatLit | Literal | "null" | "_" | Ident
                | "#" PascalIdent ( "(" PatternList? ")" )?
                | TypePath "(" PatternList? ")"
                | TypePath "{" RecordPatFields? ( ".." )? "}"
                | "{" RecordPatFields? ( ".." )? "}"
                | "[" ( Pattern ( "," Pattern )* ( "," ".." Ident? )? )? "]"
                | "(" PatternList? ")"
RecordPatField := Ident ( ":" Pattern )?
LoopExpr       := "loop" Block
TupleOrParen   := "(" ")"                                  (* Unit *)
                | "(" Expr ")"                             (* Parenthesized expr *)
                | "(" Expr "," ( Expr ( "," Expr )* ","? )? ")"  (* 1+ tuple; trailing `,` required for 1-tuple *)
RecordLit      := "{" ( ".." Expr "," )? Ident ":" Expr ( "," Ident ":" Expr )* ","? "}"  (* empty `{}` is a Block -> Unit *)
ArrayLit       := "[" ( Expr ( "," Expr )* ","? )? "]"
ClosureExpr    := EffectPrefix? "fn" "(" ParamList? ")" ( "->" TypeExpr )? Block
SpawnExpr      := ( "spawn" | "try_spawn" ) "(" CaptureList? ")" Block
FiberExpr      := ( "Fiber.new" | "Fiber.try_new" ) "(" CaptureList? ")" Block
Capture        := ( "move" | "copy" )? Ident

ConstExpr      := IntLit | FloatLit | BoolLit | CharLit | StrLit | BytesLit | Ident | PascalIdent
                | "(" ConstExpr ")"
                | "[" ( ConstExpr ( "," ConstExpr )* ","? )? "]"
                | ( TypePath TypeArgs? )? "{" Ident ":" ConstExpr ( "," Ident ":" ConstExpr )* ","? "}"
                | TypePath TypeArgs? "(" ConstExpr ( "," ConstExpr )* ","? ")"
                | "-" ConstExpr | "not" ConstExpr
                | ConstExpr ( "+" | "-" | "*" | "/" | "%" ) ConstExpr

TypeParams     := "[" TypeParam ( "," TypeParam )* "]"
TypeParam      := PascalIdent ( ":" BoundList )? | Ident | "const" PascalIdent ":" TypeExpr
BoundList      := TypePath TypeArgs? ( "+" TypePath TypeArgs? )*
TypeArgs       := "[" ( TypeExpr | ConstExpr | EffectRow ) ( "," ( TypeExpr | ConstExpr | EffectRow ) )* "]"
EffectRow      := "<" ( EffectItem ( "," EffectItem )* )? ">" | Ident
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
                | EffectPrefix? "fn" "(" TypeList? ")" ( "->" TypeExpr )?   (* regular owned/borrowed params; no mut/move *)
RecordTypeField:= Ident "?"? ":" TypeExpr
VariantArm     := "#" PascalIdent ( "(" TypeList ")" )?
```

---

## 10. End-to-End Reference Example

```blowfish
use std::io
use std::conc::Channel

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
    let (tx, rx) = Channel.new()

    // Explicit `move` transfers fixed array & sender to OS thread (O(1) fail-fast)
    let worker = spawn(move raw_bonuses, move tx) {
        let results = raw_bonuses.map(fn(s) { s.parse_bonus().clamp_negative() })
        let _ = tx.send(move results)
    }

    if let #Ok(computed) = rx.recv() {
        for res in computed {
            match res {
                #Ok(b)         => io.println("Bonus: {b} hash={hash(b)}")
                #InvalidInt(s) => io.println("Not an int: {s}")
            }
        }
    }
    worker.join()
}
```

---

## Spec Iteration Tracker

- [x] **Round 1:** Core syntax, flat operators, blocks, signature-marked `effect fn` inference, row-polymorphic records & variants, Perceus CoW `mut`, strict `move`/`copy` concurrency, Interfaces, Rust FFI direction.
- [x] **Round 2:** Primitives (`Int`/`Float` + all Rust numerics, automatic widening + explicit checked/truncating downcasting, const-generic `[T; N]` arrays, `RawBuf[T]` primitive + `mimalloc` anti-fragmentation, built-in `hash`), nullability (`T?` supertype, `null` decrements RC, `0x0` niche), optional structural record fields (`field?: T`), pure variant errors + `?`, `#Tag` sigil variants, `opaque type` + `interface`, higher-order effect polymorphism, OS threads + `Channel[T]` + isolated stackful `Fiber[Y, R]` + `Poller` (strictly `move`/`copy`, zero atomic RC).
- [x] **Round 3:** File = Module & `use` visibility, immutable value-capture closures (`fn`/`effect fn`), in-out `mut self` desugaring, UFCS for row-polymorphic records, full `match` patterns & open-variant row narrowing, Interface coherence (orphan rule) & default methods.
- [x] **Round 4:** Hybrid unboxed/Perceus-boxed memory layout, custom SSA block-parameter Perceus IR (borrow inference, `dup`/`drop`, FBIP reuse tokens, monomorphized `assert_unique` & `deep_clone`), Cranelift ABI & runtime safety, `extern "C"` / `repr(C)` / `extern "rust"` (`blowfish-ffi`) bridge, and formal EBNF core grammar.
- [x] **Round 5:** Nominal `type` declarations (records, newtypes, named ADTs) with explicit `From[S]` / `.to[T]()` conversions and `.inner()` unwrap, transparent `alias` declarations, row-polymorphic read access across non-opaque nominal records, most-specific-to-least row-polymorphic method & UFCS dispatch (monomorphized concrete dispatch + compile-time ambiguity errors on incomparable rows), zero-copy sliceable CoW `Bytes` specification, and `proc` + `bundle.json` sync with [RUNTIME.md](./RUNTIME.md).
- [x] **Round 6 (Stress-Test Hardening & Stackless Fibers):** Migrated `Fiber[Y, R]` to **stackless Perceus state machines** with inferred `yield(Y)` effects (SCC inline flattening, tail-call frame reuse, `active_frame` trampoline for recursive yielding, iterative deterministic `drop`, and `fiber.resume()` `#QuotaExceeded` handling); guarded Perceus IR (`dup`/`drop`/`drop_reuse`/`assert_unique`) for immortal `.rodata` constants (`rc == u64::MAX`); specified MPSC `Channel[T]` close semantics (`[#Ok(T) | #Closed]`), flat `T?? == T?` + `Vec.try_get`, CoW snapshot iteration guarantee, generic-interface orphan rule (`impl From[Local] for Str`), `opaque type` coherence against row `impl`s, cross-module UFCS overload merging & `meta.info` disambiguation, explicit call-site `mut` args (`Arg := "mut"? Expr`), interface method effect rules, `repr(C)` by-value / `ref` (`const T*`) / `mut` (`T*`) C-ABI lowering + `move`-only opaque `RawPtr[T]` + `bf_rt_init` staticlib bootstrap, process-wide fail-fast panics, mode-stack interpolation lexing, empty `{}` = `Unit`, and repaired all missing/ambiguous EBNF productions.
- [x] **Round 7 (Deep Stress-Test Hardening):** Fixed `T?? == T?` container/iteration ambiguity (`Iterator::next -> [#Next(Self::Item) | #Done]`, `RawBuf.pop -> [#Ok(T) | #Empty]`); added **Go-style global deadlock detection & channel self-cycle guard** (`DeadlockError`, exit `101`); upgraded `move` (`assert_unique`) to an **internal-edge counting isolation walk** (zero-copy transfer for isolated internal DAGs like `Packet { header, body }` without false-positive aborts); introduced compile-time **affine (`move`-only)** resource semantics (`Fiber`, `Receiver`, `RawPtr`, `File`, `Socket`, `Poller`, `JoinHandle`, `ChildProcess`) and `dyn (Interface + Copyable)`; parameterized **`Fiber[Y, R, E]`** with its HM-inferred suspended effect row `E`, consuming `fiber.resume(move self) -> [#Yielded(Y, Fiber[Y, R, E]) | #Done(R) | #QuotaExceeded(QuotaError)]`, `E_UNHANDLED_YIELD`, and per-suspension-state drop tables; tightened interface coherence to **RFC-2451 ordered coverage** + no associated-type overrides in specialized impls; added `Index`/`IndexMut`, flat associated functions (`fn Type.func`), disjoint-place `mut` aliasing checks, nested `Place` path-copy CoW, Stage 2 lexical UFCS vs Stage 3 `interface` row dispatch, site-local numeric widening coercion + integer-first join priority, row-lacks constraints, auto-CoW `RawVal.write`/`RawBuf.write`/`RawBuf.pop`, intra-process pure SipHash `hash` + Float `-0.0`/`NaN` canonicalization, `meta.info[T]()` type introspection, `rust_bridge` + `catch_unwind` + C-ABI export bounds, and repaired all 11 EBNF/cross-spec bugs (`PrimType`, `ValuePath`, `TypePath.Ident`, `move` param, `Place`, `ConstExpr`, negative literal patterns, `try_spawn`/`try_new`, ASI before `(`/`[`, `Int.parse`/`io.exit`/`fs.read_text` sync).
- [x] **Round 8 (Adversarial Pass-2 Hardening):** Added **zero-lifetime call-scoped borrowing** for affine resources (`self` borrows vs `move self` consumes) + copyable `Socket.poll_token() -> PollToken` (fixing the §4.2 `Fiber`/`Socket` example); enforced **`move`/`copy` heap isolation on `Fiber.yield`** (eliminating the `Fiber.yield(shared)` + `move fiber` cross-thread RC data race and preserving true $O(1)$ fiber work-stealing); forbade affine captures in regular `fn(...)` closures (preventing repeatable-closure UAF with zero `Fn`/`FnOnce` split); fixed the **first-visit-only linear $O(V+E)$ worklist rule** for DAG `assert_unique`; eliminated the Go-style deadlock detector wakeup race (waker transitions `BLOCKED → RUNNABLE` before releasing lock, ignores `Poller`/OS/FFI waits, disables global abort under `--staticlib`/active FFI threads); hardened `extern "C"` ABI (`Bool` normalization, no raw `Char`, `i128` MSVC note, no dangling `BfStr` returns on `pub extern "C" fn`); documented super-interface bounds, checked `ConstExpr` (`E_CONST_EVAL`, `[T; 0]`, `.rodata` const composites), `Ident`/`PascalIdent` lexical rules, `ConstDecl` uppercase names, `BaseType` parenthesized `(fn(...) -> ...)?`, mandatory `,` after `..Expr` in `RecordLit`, and `spawn`/`try_spawn` keywords.
