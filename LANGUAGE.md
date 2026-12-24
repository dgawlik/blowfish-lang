# Blowfish Language Specification

> **Status:** Implementation Reference (synced with repository)
> **Companion Documents:** [STDLIB.md](./STDLIB.md) (Standard Library API) · [Blowfish.ebnf](./Blowfish.ebnf) (Standalone Grammar) · [RUNTIME.md](./RUNTIME.md) (Runtime & Audit Spec)
> **Implementation Language:** Rust
> **Backend:** Custom Perceus RC IR → Cranelift (JIT & Cargo-free AOT / Staticlib)

---

## 1. Design Philosophy & Goals

Blowfish is a statically typed, compiled systems-to-application language inspired by **Rust** and **Koka**, engineered for **high ergonomics**, **memory safety without a borrow checker or tracing GC**, and **first-class LLM code generation**.

Core pillars:
1. **Biased Perceus Reference Counting (No Borrow Checker, No Tracing GC):** Deterministic memory management via compile-time Perceus RC insertion and Functional-But-In-Place (FBIP) reuse analysis. Single-threaded values (`header > 0`) are **100% non-atomic**; shared values crossing a thread boundary promote transparently to **shared-immutable atomic RC** (`header < 0`, Lean 4 / Koka style) for zero-copy cross-thread CoW.
2. **Pure by Default, Signature-Marked Inferred Effects:** Every function without `effect` in its signature is guaranteed pure. Functions marked `effect fn` automatically infer their exact effect row from the body and inherit effects from callees.
3. **LLM-Friendly Minimal Grammar:** Flat, non-ambiguous operators, brace-delimited newline-separated statements, and a small orthogonal set of primitives.
4. **Expressive Static Typing & Compile-Time Reflection:** Hindley-Milner type inference, **nominal `type` declarations with explicit conversions** (`From` / `.to[T]()`), transparent `alias`es, static row polymorphism for record fields and sigil-prefixed open variants (`#Tag`), const generics for fixed-size arrays, encapsulation via `opaque type` + static Interfaces (with opt-in `dyn`), and monomorphized compile-time structural reflection (`std::meta`) for zero-overhead codecs.
5. **Immutable by Default with Value-Semantic `mut` & Deterministic Perceus Handles:** Safe opt-in mutation backed by Copy-on-Write (CoW) and Perceus uniqueness checks (`header == 1`)—making reference cycles impossible in safe Blowfish—while OS handles (`File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`) and thread handles (`Thread[Msg, Ret]`) are standard Perceus-refcounted resources with deterministic cleanup.
6. **CoW Message-Passing OS-Thread Concurrency (`spawn` + `Thread[Msg, Ret]` + `ask`):** Typed OS-thread mailboxes (`spawn(inbox) { ... }` and fork-join shorthand `spawn { ... }`) infer accepted `#Tag` message variants automatically with **zero `move`/`copy` ceremony**. Sending pure values is **true lazy CoW**, with bounded mailboxes, one-shot `ask` / `Reply[R]` request-reply, and unique-only transfer for OS handles.
7. **Practical Systems Interop & Fast Standalone Builds:** Compiles via a custom Perceus IR to **Cranelift**, with **direct native C ABI lowering** (`extern "C"` + `repr(C)`) and Cargo-free standalone linking, plus automated Rust bridge generation (`extern "rust"`) when calling Rust crates.

---

## 2. Lexical Structure & Core Syntax

### 2.1 Source Encoding, Literals, Comments, Keywords & Identifiers
- **UTF-8 Source Files:** All `.bf` source files are encoded as **UTF-8** (invalid UTF-8 sequences are a compile-time error; an optional leading UTF-8 BOM is stripped). Full UTF-8 characters are permitted in comments, `Str`/`Char` literals, and identifiers (Unicode XID per UAX #31).
- **Numeric Literals:**
  - Integers support decimal (`42`, `1_000_000`), hexadecimal (`0xFF_00`), octal (`0o755`), and binary (`0b1010_0101`), defaulting to `Int` (`i64`) when unconstrained.
  - Floats support fractional (`3.14`) and scientific (`1.5e-3`, `1E6`) notation with optional `_` separators, defaulting to `Float` (`f64`).
  - **No type suffixes:** Numeric literals do not take suffixes such as `0u8` or `1.0f32`; annotate the binding or let context infer the width.
- **Character, String & Byte-Array Literals:**
  - **`'...'` (`Char`):** Single Unicode scalar value (e.g., `'a'`, `'ą'`, `'\n'`, `'\u{2764}'`).
  - **`"..."` (`Str`):** UTF-8 string literals supporting **multiline content directly** (source CRLF `\r\n` line endings are normalized to `\n`) and **inline string interpolation (`{expr}`)**—any expression can be interpolated because every type is printable (Section 3.1). Escape a literal `{` with `\{`; bare `}` is a literal character outside interpolation. The lexer operates with an explicit **mode stack** inside interpolation, so nested `{ ... }` expressions may freely contain record literals and nested `"..."` literals. `Str.len()` counts **Unicode scalar values**; use `Str.byte_len()` for the O(1) UTF-8 byte length.
  - **`b"..."` (`Array[u8]`):** Raw ASCII/byte array literal (no interpolation), stored as an immortal `.rodata` `Array[u8]` buffer (`header == 0`).
  - **Escape sequences:**
    - Standard escapes: `\n`, `\r`, `\t`, `\\`, `\"`, `\'`, `\{`, `\0`
    - Hex escape: `\xHH` (`0x00`–`0x7F` in `Str`/`Char`; `0x00`–`0xFF` in `b"..."`)
    - **Unicode scalar escape:** `\u{H...}` (1 to 6 hex digits; must be a valid Unicode scalar value `U+0000..=U+D7FF` or `U+E000..=U+10FFFF`—surrogates are a compile-time error).
- **Comments & Doc Comments:**
  - Regular comments: line comments `// ...` (including `//// ...`) and nestable block comments `/* ... */` (discarded by lexer; a multiline block comment contributes one newline).
  - **Doc comments (`/// ...`):** Consecutive `///` lines immediately preceding a `fn`, `type`, `opaque type`, `alias`, `interface`, interface method, or record field are parsed into the AST and **retained in static runtime metadata** (Section 3.8). Module-level doc comments use `//! ...` at the top of a file.
- **Reserved Keywords (34):**
  `fn`, `effect`, `let`, `mut`, `if`, `else`, `while`, `for`, `in`, `loop`, `break`, `continue`, `return`, `match`, `and`, `or`, `not`, `true`, `false`, `null`, `pub`, `use`, `as`, `type`, `opaque`, `alias`, `interface`, `impl`, `const`, `extern`, `ref`, `dyn`, `spawn`, `try_spawn`.
  - **Contextual words (not reserved):** `repr`, `C`, `from`, `cap`.
  - **Member-access exception:** `spawn` immediately after `.` or `::` is lexed as an identifier (e.g., `proc.spawn`, `std::proc::spawn`).
  - `_` is a wildcard in patterns and an ordinary identifier elsewhere.
- **Identifiers:** Lexed by leading case: `Ident` starts with a non-uppercase Unicode XID letter or `_` (`snake_case` for values, functions, modules, record fields, and row/effect variables); `PascalIdent` starts with an uppercase Unicode XID letter (`PascalCase` for types/interfaces and `SCREAMING_SNAKE_CASE` for `const` items); `#PascalCase` for structural variant tags. After `.` or `?.`, only decimal integers are scanned so chained tuple indexing (`pair.0.1`) never lexes as a float.

```blowfish
/// Computes a player's display greeting with UTF-8 and interpolation.
fn greet_player(name: Str, level: Int) -> Str {
    "Cześć {name} \u{1F421}!
Level: {level}"
}

let heart: Char = '\u{2764}'           // '❤'
let brace: Str = "literal \{brace}"    // "literal {brace}"
let raw: Array[u8] = b"\xDE\xAD\xBE\xEF"
let mask: u32 = 0xFF_00
```

### 2.2 Blocks, Statements, and Line Continuation
Blowfish uses **curly braces `{ ... }`** for blocks and **newlines** to separate statements (no mandatory semicolons). Semicolons `;` are optional and only needed to place multiple statements on one line.

Every block is an expression whose value is its final expression (without a trailing `;`), `Never` if any statement diverges (`return`, `break`, `continue`, `panic`, `io.exit`), or `Unit` `()` if the last item is a non-diverging statement like `let` or assignment. An empty `{}` in expression position always parses as an empty block evaluating to `Unit` `()`. All operands, call arguments, record fields, and array elements evaluate strictly **left-to-right**.

**Line continuation rules** (a newline is suppressed when):
1. Inside grouping delimiters `(...)`, `[...]`, or `{expr}` string interpolation holes (nested `{ ... }` blocks restore newline significance).
2. Immediately after a trailing continuation token: `+`, `-`, `*`, `/`, `%`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `and`, `or`, `??`, `..=`, `,`, `=`, `->`, `=>`, `:`, `|`, `\`, `(`, `[`, `{`.
3. Immediately before a leading `.` or `?.` on the next line (fluent method chains).
4. Around entries in record literals/types, row-lacks constraints, and grouped imports, after `repr(C)`, or between `}` and `else`.
5. Explicitly escaped with a trailing `\` before the newline.

**Statement-termination rule before `(` and `[`:** Outside grouping delimiters, a newline **terminates** the previous statement before a leading `(` or `[` on the next line (so `let x = foo()\n(a + b)` parses as two statements). Likewise, a newline before a leading `|` or `+` terminates the prior pattern/expression—place continuation tokens at the **end** of the previous line. For 1-element tuples, a trailing comma is required (`(x,)`); `(x)` is always grouping.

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
To eliminate precedence traps for humans and LLMs, Blowfish keeps a **flat 7-level precedence hierarchy**:

| Precedence (High → Low) | Category | Operators | Associativity |
| :--- | :--- | :--- | :--- |
| 1 | Unary / Postfix | `-`, `not`, `?` (error propagation), `.` / `?.` (field, tuple index, method) | Prefix / Postfix |
| 2 | Multiplicative | `*`, `/`, `%` | Left |
| 3 | Additive | `+`, `-` | Left |
| 4 | Comparison | `==`, `!=`, `<`, `<=`, `>`, `>=` | **Non-associative** (`a < b < c` is an error) |
| 5 | Logical | `and`, `or` | Left (**mixing `and` & `or` requires parentheses**) |
| 6 | Null-Coalescing | `??` | Right (`a ?? b ?? c` = `a ?? (b ?? c)`) |
| 7 | Range | `..`, `..=` | Non-associative (also prefix `..hi`, `..=hi`, postfix `lo..`, bare `..`) |

**Operator semantics & deliberate exclusions:**
- **Built-in Structural `==`/`!=` (`Eq`) & Ordering (`Ord`):** `==` and `!=` work structurally out of the box on all non-opaque, non-function types (overridable via `impl Eq`; `opaque type` requires explicit `impl Eq` for external equality). `<`, `<=`, `>`, `>=` work on numerics, `Char`, `Str`, and types implementing `Ord`.
- **No arbitrary arithmetic operator overloading:** `+`, `-`, `*`, `/`, `%` apply only to built-in numerics (plus `+` for `Str` concatenation).
- **No infix bitwise operators** (`&`, `|`, `^`, `<<`, `>>`) — use built-in functions `bit_and`, `bit_or`, `bit_xor`, `bit_not`, `shl`, `shr`.
- **No assignment-as-expression**, **no `++` / `--`**, and **no ternary `?:`** (`if cond { a } else { b }` is already an expression).

### 2.4 Bindings, Shadowing, Functions, and Control Flow
- **Shadowing & Pattern Mutability (`let`):** Local `let` bindings may shadow earlier bindings in the same or inner blocks, including changing type or mutability. Destructuring patterns support per-binding mutability (`let (mut count, total) = pair`; `let mut x = ...` is shorthand for a single mutable binding). Because shadowed bindings become unreachable immediately, Perceus RC drops (or FBIP-reuses) the previous value right away.
  - **Guardrails:** The compiler warns if an inner block shadows an outer `mut` variable that remains live afterward. Top-level `type`, `alias`, and `interface` items and duplicate bindings within a single pattern (`{ a, a }`) cannot shadow each other. Top-level `fn` items may overload on distinct receiver (first-parameter) nominal/row signatures (Section 3.6); duplicate identical receiver signatures are a compile-time error. `return`, `break`, and `continue` are diverging expressions of type `Never`. `fn` declarations are module-level (use closures `fn(...) { ... }` for local helpers).
- **Iteration (`for` loops):** `for pat in expr { ... }` lowers directly to zero-overhead counter/cursor loops for bounded integer ranges (`a..b`, `a..=b`, `Range[T]`, `RangeInclusive[T]`), fixed arrays `[T; N]`, runtime-sized arrays `Array[T]`, `Str` (yielding `Char`), and built-in iterators (`ArrayIter`, `DynArrayIter`, `StrIter`, `CharIndices`). Standard library collections (`Vec[T]`, `Map[K, V]`, `Buffer`) and user-defined types participate in `for` loops (and gain `.map`/`.filter`/`.fold`) through a **structural UFCS iterator protocol**—no special interface is required:
  - Provide `fn iter(self) -> IterState` and/or `fn next(mut self) -> [#Next(T) | #Done]`.
  - Because `T?` flattens (`T?? == T?`), `next` returns `[#Next(T) | #Done]` so iterating containers of nullable values (e.g. `Vec[Int?]`) never confuses a `null` element with end-of-iteration.

```blowfish
let mut counter = 0
counter = counter + 1

// Shadowing in immutable pipelines
let port = "8080"
let port = Int.parse(port)?   // Now Int

// `if let`, `loop` with value `break`, `while`, `while let`, and `for`
let parsed = if let #Ok(n) = Int.parse(raw) { n } else { 8080 }
let found = loop {
    if counter == 10 { break counter }
    counter = counter + 1
}
for i in 0..10 { counter = counter + i }
for i in 1..=5 { counter = counter + i }
for ch in "Zürich" { /* visits each Unicode scalar Char */ }
```

---

## 3. Type System

Blowfish uses **Hindley-Milner (HM) type inference** extended with **static row polymorphism** (for records, algebraic variants, and effects), **const generics**, **compile-time structural reflection**, and **static Interfaces** (with opt-in `dyn`).

### 3.1 Primitive & Built-in Types

Blowfish keeps its primitive set minimal, orthogonal, and 1:1 compatible with Rust's scalar layout (see [STDLIB.md](./STDLIB.md) for complete method catalogs):

| Category | Types | Notes |
| :--- | :--- | :--- |
| **Default Numerics** | `Int` (alias of `i64`), `Float` (alias of `f64`) | Default inferred types for integer (`42`) and float (`3.14`) literals |
| **Signed Integers** | `i8`, `i16`, `i32`, `i64`, `i128`, `isize` | Full Rust signed integer set |
| **Unsigned Integers** | `u8`, `u16`, `u32`, `u64`, `u128`, `usize` | Full Rust unsigned integer set |
| **Floating Point** | `f32`, `f64` | IEEE-754 single and double precision |
| **Core Scalars** | `Bool`, `Char`, `Unit` (`()`), `Null` (`null`), `Never` | `Char` is a 4-byte Unicode scalar value; `Null` forms `T?`; `Never` is the bottom diverging type |
| **Strings** | `Str` | Immutable UTF-8 string (`Str`, scalar-indexed, Perceus RC, `.as_bytes() -> Array[u8]`) |
| **Built-in Arrays** | `[T; N]`, `Array[T]` | The sole built-in collection primitives. Fixed-size `[T; N]` (`const N: usize`, repeat `[val; N]`, inline `<= 32`B / Perceus-boxed `> 32`B) and runtime-sized fixed-length Perceus-RC heap `Array[T]` (`Array.empty`, `Array.new`, `Array.from`, `b"..." -> Array[u8]`). Element assignment `a[i] = v` lowers to explicit linear FBIP reuse tokens (`drop_reuse` → `alloc_reuse_array`) |
| **Tuples & Ranges** | `(A, B, ...)`, `Range[T]`, `RangeInclusive[T]`, `RangeFrom[T]`, `RangeTo[T]`, `RangeToInclusive[T]`, `RangeFull` | Positional product tuples supporting `.0`, `.1`, `?.0`, and `t.0 = v`; first-class ranges for `for` loops, `.slice(...)`, and bounded `.map`/`.filter`/`.fold` |
| **Stdlib Collections, Box & Weak** | `Vec[T]`, `Map[K, V]`, `Buffer`, `RawVal[T]`, `Weak[T]` | Pure-Blowfish resizable collections auto-imported in the prelude (`std::vec`, `std::map`, `std::buffer` built on `Array[T]`), plus explicit Perceus heap box and Swift-style sidecar weak references (`std::mem`) |
| **Handles & FFI** | `File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`, `Thread[Msg, Ret]`, `Inbox[Msg]`, `Reply[R]`, `RawPtr[T]` | Perceus-refcounted OS/concurrency handles and non-RC opaque C pointers (`std::ffi::RawPtr`) |

#### Numeric Conversions (Automatic Widening & Explicit Downcasting)
- **Automatic Lossless Widening (Site-Local Coercion & Deterministic Join):** Smaller numeric types automatically widen at expression/argument/branch sites when precision and sign are preserved:
  - Signed: `i8` → `i16` → `i32` → `i64` (`Int`) → `i128`, plus `i8`/`i16`/`i32` → `isize`
  - Unsigned: `u8` → `u16` → `u32` → `u64` → `u128`, plus `u8`/`u16`/`u32` → `usize`
  - Unsigned-to-larger-Signed: `u8` → `i16`, `u16` → `i32`, `u32` → `i64`, `u64` → `i128`
  - Float: `f32` → `f64` (`Float`)
  - Exact integer-to-float: `i8`/`u8`/`i16`/`u16` → `f32`/`f64`, `i32`/`u32` → `f64`
  - **Invariance in Type Constructors:** Numeric widening (and `T -> T?`) is strictly a **site-local implicit coercion**, never structural variance inside containers, arrays, records, or function types (`Vec[i16]` does not coerce to `Vec[Int]`).
  - **Deterministic Join Priority:** When unifying two distinct numeric types in a branch or array literal, **integer widening takes precedence over integer-to-float** (e.g., `join(u16, i16) = i32`, `join(u32, i32) = i64`, `join(u64, i64) = i128`). Pairs with no lossless join (`i32` + `f32`, `i64` + `f64`, `u128` + `i128`) are a compile-time error requiring an explicit cast.
- **Explicit Downcasting / Lossy Conversions:**
  - **Checked integer casts:** `x.try_to_<int_ty>()` (available on any integer or float, for integer targets `i8..i128`, `isize`, `u8..u128`, `usize`, `int`) → `[#Ok(Target) | #Overflow]`.
  - **Truncating / lossy casts:** `x.trunc_to_<num_ty>()` (for any integer or float target `i8..u128`, `isize`, `usize`, `int`, `f32`, `f64`, `float`).

#### Built-in `hash`, Structural `==` (`Eq`), Ordering (`Ord`), and Universal `to_str`
Blowfish provides compiler-intrinsic structural operations on every non-opaque type (overridable via the prelude interfaces documented in [STDLIB.md §2.1](./STDLIB.md#21-prelude-interfaces)):
1. **`hash(value) -> u64` (`Hashable`):** Intra-process pure SipHash-1-3 keyed with a per-process random seed (do not persist across runs). Float `-0.0` canonicalizes to `+0.0` and all `NaN`s canonicalize to one quiet-`NaN` pattern so `a == b => hash(a) == hash(b)`. Derived structurally for records, variants, tuples, and arrays; rejected on function types and foreign `opaque type`s without `impl Hashable`.
2. **Structural `==` / `!=` (`Eq`) & Ordering (`Ord`):** Structural equality works out of the box on all non-opaque, non-function types; overridable via `impl Eq`. `<`, `<=`, `>`, `>=` work on numerics, `Char`, `Str`, and types implementing `Ord`.
3. **`to_str(value) -> Str` (`Display`):** Every value of every type is printable via `to_str(x)`, `x.to_str()`, `io.println(x)`, and `"{x}"` interpolation. Overridable via `impl Display`; foreign `opaque type`s without `Display` format as `"<module::TypeName>"`.

#### Built-in `Array[T]`, Stdlib Collections (`Vec`, `Map`, `Buffer`), `RawVal[T]` & `Weak[T]` Semantics
- **`Array[T]` (Built-in Runtime-Sized Array):** Fixed-length-at-creation Perceus-RC contiguous heap array (`[ header: i64 | cap: usize | len: usize | <pad> | data: T[len] ]`, sharing the immortal empty sentinel `header == 0` when empty and `0x0` null niche for `Array[T]?`). Element writes `a[i] = v` emit explicit linear FBIP reuse tokens (`drop_reuse` → `alloc_reuse_array`): in-place O(1) mutation when uniquely owned (`header == 1`), transparent CoW clone when aliased or cross-thread shared. `b"..."` byte literals evaluate to immortal `.rodata` `Array[u8]`.
- **`Vec[T]`, `Map[K, V]` & `Buffer` (Pure-Blowfish Stdlib, Auto-Imported in Prelude):**
  - `Vec[T]` (`std::vec`): Resizable vector backed by `Array[Slot[T]]` (`type Slot[T] = [#Empty | #Some(T)]`), providing full Rust-`Vec` parity (`push`, `pop`, `insert`, `remove`, `reserve`, `retain`, `dedup`, `sort`, `binary_search`, etc.) with O(1) FBIP in-place updates when uniquely owned and lossless support for `Vec[T?]`.
  - `Map[K, V]` (`std::map`): Open-addressed hash map backed by `Array[Bucket[K, V]]` with cached `u64` hashes, tombstone reclamation, automatic 70% load-factor rehashing, and snapshot iteration (`keys`, `values`, `entries`, `iter`).
  - `Buffer` (`std::buffer`): Growable byte buffer wrapping `Vec[u8]`, with slicing, searching, big-/little-endian integer readers and writers, and UTF-8 / `Array[u8]` conversion.
  - Because `Vec`, `Map`, and `Buffer` are standard `opaque type` records over `Array[T]`, they inherit CoW value semantics, zero-copy cross-thread sharing, snapshot iteration, and `Index`/`IndexMut` automatically.
- **`RawVal[T]` (`std::mem`):** Explicit single-value Perceus heap box (`0x0` null niche). `write` mutates in-place when thread-local strong-unique (`header == 1` or sidecar-attached with thread-local `strong_rc == +1`, so single-thread `Weak[RawVal[T]]` observers see updated values) and CoW-clones when aliased or shared across threads.
- **`Weak[T]` (`std::mem`):** Non-owning weak reference backed by a lazily allocated 24-byte `SideTableEntry` (zero overhead on objects without weak refs). Valid non-null targets `T`: `RawVal[U]`, `Str`, `Array[U]`, `Thread[Msg, Ret]`, and `dyn Interface` (unboxed structs such as `Vec`/`Map`/`Buffer`, OS handles, and `RawPtr` are excluded—wrap an unboxed value in `RawVal[T]` to observe it weakly). Because Perceus drops an object right after its last strong use, keep the strong owner live across `upgrade()` if the upgrade must succeed; bind `let s = w.upgrade()` once rather than guarding with `is_alive()`.

See [STDLIB.md](./STDLIB.md) for the complete method reference of `Str`, `Char`, `Array[T]`, `[T; N]`, `Vec`, `Map`, `Buffer`, `RawVal`, and `Weak`.

### 3.2 Nullability (`T?` & `null`) and Perceus RC
- **Non-Null by Default:** Every type `T` is non-null.
- **Flat Nullable Supertype `T?` (`T?? == T?`):** `T <: T?`, `Null <: T?`, and repeated `?` flattens (`(T?)? == T?`). Bare `null` infers an unconstrained `?T?`.
- **Perceus RC Semantics:** Assigning `x = null` decrements `x`'s old reference count (freeing immediately if `rc == 0`) and stores the `0x0` null sentinel.
- **Zero-Overhead Niche:** Heap-boxed types (`Str?`, `Array[T]?`, `RawVal[T]?`, `Weak[T]?`, `RawPtr[T]?`, `dyn Interface?`, `Fn?`, boxed records/arrays/tuples/variants) use the `0x0` null-pointer niche; stack-unboxed scalars/aggregates (including `Vec[T]?`, `Map[K, V]?`, `Buffer?`) use `{ tag: u8, value: T }`.
- **Flow-Sensitive Narrowing & Invalidation:** Narrow `T?` with `??`, `?.` (short-circuiting optional field/tuple-index/method chaining), `if x != null { ... }`, `if x == null { return ... }`, or `match`. Any subsequent write or `mut` call on a narrowed `mut` place immediately invalidates its smart-cast back to `T?`.

### 3.3 Nominal Types, Explicit Conversions & Row-Polymorphic Records/Variants

#### Three Orthogonal Type Declarations (`type`, `opaque type`, `alias`)
1. **`type Name = ...` (Nominal Type — Public Representation):** Always creates a distinct nominal type (nominal record `type User = { ... }`, nominal newtype `type UserId = u64`, or closed nominal ADT `type Shape = [#Circle(Float) | #Rect(Float, Float)]`). Two nominal types are never implicitly interchangeable. Construct with `Name { ... }` or `Name(val)`; update nominal records with `Name { ..old, field: val }` (FBIP in-place when `header == 1`); unwrap non-opaque newtypes/ADTs via `.inner()`.
2. **`opaque type Name = ...` (Encapsulated Nominal Type):** Fields, constructor, and `.inner()` are private to the defining module (Section 3.4).
3. **`alias Name = ...` (Transparent Type Alias):** Pure synonym 100% interchangeable with its target (e.g., `alias Int = i64`, `alias Result[T, E] = [#Ok(T) | #Err(E)]`), while retaining its own `Meta` doc descriptor when queried as `meta.info[Alias]()`.

#### Explicit Conversions (`From[S]` & `.to[T]()`)
Conversions between distinct nominal types are explicit via the prelude `From[S]` interface (`Target.from(x)` or `x.to[Target]()`).

#### Records, Optional Fields & Row Polymorphism
- **Optional fields (`field?: T`):** Has value type `T?` and may be omitted in record literals (equivalent to `field: null`). Required nullable fields (`field: T?`) have the same value type `T?` but cannot be omitted. Syntactic `field?: T?` is a redundancy error (generic instantiation `Node[Int?]` silently flattens).
- **Row-Lacks Constraints (`r \ {f, g}`):** Row unification enforces lacks constraints, preventing duplicate field names when extending or unifying rows. Passing a record omitting `port` into `fn f(cfg: { host: Str, port?: Int, ..r })` lowers `cfg.port` to constant `null`; passing a conflicting type for `port` is a compile-time error.
- **Row-Polymorphic Access on Non-Opaque Nominal Records:** Row-polymorphic functions and `impl[r] Interface for { host: Str, ..r }` can read (and mutate via `mut`) public fields of any non-opaque nominal record as well as anonymous records. Inside a `Self`-returning row `impl`, `{ ..self, ... }` preserves the concrete `Self` nominal type; in free functions, `{ ..x, ... }` yields an anonymous structural record.

#### Nominal ADTs & Sigil-Prefixed Open Variants (`#Tag`)
- **Open Structural Variants (`[#Tag(...) | ..r]`):** Used for composable, zero-boilerplate error propagation (`?`) and anonymous sum types. The compiler emits a warning if a structural variant tag is constructed in a module and never matched anywhere.
- **Closed Nominal ADTs (`type Shape = [#Circle(Float) | #Rect(Float, Float)]`):** Create a distinct nominal sum type constructed/matched with `Shape(#Circle(3.0))`.
- Row-polymorphic functions are **monomorphized** per concrete record/variant layout (zero runtime dictionary overhead).

### 3.4 Encapsulation via `opaque type` + `interface`
- Inside its defining module, an `opaque type` behaves like a regular nominal type; outside, its layout is completely hidden (cannot be constructed, unwrapped, or matched by row-polymorphic `{ field: T, ..r }` parameters or row `impl`s).
- **Coherence (Ordered Orphan Rule) & Global Interface Names:**
  - An `impl Interface[A, ...] for SelfType` is coherent iff the current bundle defines `Interface`, or a local nominal type appears in `(SelfType, A, ...)` strictly before any uncovered generic parameter. Impls accessing private fields of an `opaque type` must live in its defining module.
  - Row-polymorphic impls (`impl[r] Interface for { ... }`) must live in the bundle defining `Interface` and never match `opaque type`s (even inside their own defining module).
  - Overlapping specialized impls cannot override associated types (`type Output`) to a different type than a more-general impl.
  - Interface short names must be unique across loaded modules and the prelude (`E_DUPLICATE_TYPE`).
- **Indexing (`Index` & `IndexMut`):** `x[idx]` and `x[idx] = val` lower directly for `[T; N]` and `Array[T]` (emitting FBIP `drop_reuse` + `alloc_reuse_array` tokens on heap arrays) and desugar via the **prelude** interfaces `Index[Idx]` and `IndexMut[Idx]` (always in scope; no import needed) for collections such as `Vec[T]`, `Map[K, V]`, `Buffer`, and user types. `IndexMut::index_modify` moves the slot out in-place (`rc == 1`) so nested mutations like `grid[i][j].push(5)` or `update(mut grid[i], 5)` avoid CoW clones.
- **Super-Interfaces, Default Methods & Effects:** Interfaces support super-interface bounds (`pub interface IndexMut[Idx]: Index[Idx]`) and default method bodies. Pure `fn` interface methods require strictly pure `impl`s; `effect fn` interface methods are effect-polymorphic per concrete `impl` under static dispatch.
- **Opt-In Dynamic Dispatch (`dyn Interface` & Multi-Bound `dyn (A + B)`):**
  - Fat pointer `{ data_ptr, vtable_ptr }` (`data_ptr == 0x0` null niche).
  - **Object-safety rules:** Every interface in `dyn Interface` / `dyn (A + B)` must:
    1. Supply all interface type arguments and have **no associated types** (including super-interfaces).
    2. Have no colliding method names across bounds/super-interfaces.
    3. Have every method take `self` or `mut self`, with **no other `mut` parameters**, **no method-level type parameters**, and **no `Self`** in non-receiver parameter types or return type.
    4. Declare a **closed effect ceiling** (concrete effect tags only, e.g. `effect<io> fn`, no effect variables) on any effectful method.
    5. Expose at least one object-safe method.

### 3.5 Pattern Matching (`match`) & Row Narrowing
`match` is an exhaustive expression supporting:
- **Literals & `null`:** integers (`-1`, `0`), floats, booleans, chars, strings, `null` (not `b"..."` byte-array literals)
- **Bindings, Mutability & Wildcard:** `x`, `mut x`, `_`
- **Constants:** module-qualified or in-scope `const` paths
- **Sigil Variants:** `#Ok(v)`, `#InvalidInt(s)`, `#Empty`
- **Nominal Records, Newtypes & ADTs:** `ServerConfig { host, port: p, .. }`, `UserId(raw)`, `Shape(#Circle(r))`
- **Structural Records:** `{ host, port: p, .. }`
- **Tuples & Fixed-Size Arrays:** `(a, b)`, `[first, second, ..rest]`
- **Or-Patterns:** `#Empty | #Timeout => ...` (keep alternatives on one line or wrap after `|`)
- **Guards:** `#Ok(n) if n > 0 => ...` (guarded arms do not contribute to exhaustiveness alone)
- **Open-Variant Row Narrowing:** A catch-all binding `other => ...` narrows `other`'s static type to only the remaining unmatched variant tags.

### 3.6 Method Calls, Associated Functions, In-Out `mut`, UFCS & Most-Specific Dispatch
1. **Associated Functions (`fn Type.name`):** Type-scoped static functions/constructors are declared flat in the defining module (`pub fn Vec.new[T]() -> Vec[T]`). Static interface methods (`Admin.from(u)`) use the same `Type.method(...)` syntax.
2. **In-Out `mut` & Disjoint-Place Aliasing:**
   - `mut self` methods require a `mut` receiver place (`v.push(1)`); non-`self` `mut` parameters require explicit call-site `mut` (`translate(mut p, 3.0, 4.0)`).
   - **Root-`LocalId` Disjoint-Place Check (`E_MUT_ALIAS`):** Within a single call or assignment, passing two `mut` arguments rooted at the same local variable (including distinct subfields such as `f(mut a.x, mut a.y)` or `swap(mut v, mut v)`), or mutating that root local inside a sibling argument/index/RHS, is a compile-time error. Passing the same binding once as `mut` and once as read-only (`append(mut b, b)`) is allowed (the read argument is `dup`'d first).
   - Nested `Place` mutations (`state.grid[i].push(5)`, `a.b.c = 10`, `pair.0 = 42`) lower to root-to-leaf CoW path updates.
3. **UFCS & Tier Order (`x.foo(a, b)`):**
   1. Callable record field `x.foo` (on non-opaque records).
   2. Applicable in-scope `interface` method `foo` (dispatched **most-specific to least-specific** in Stage 3 monomorphization).
   3. In-scope free function `foo(x, a, b)` via UFCS (resolved **most-specific to least-specific** in Stage 2 lexical scope; cross-module imports with distinct receiver signatures merge, identical signatures collide).
4. **Strict Subsumption Specificity Order:** Exact nominal type > closed structural record > more-specific open row (more required fields, required over optional, concrete over generic) > less-specific open row > unconstrained generic `[T]`. Incomparable ties are always a compile-time ambiguity error (`E_AMBIGUOUS_CALL`).

### 3.7 Closures & Capture Semantics
Closures use `fn(x) { ... }` (pure) and `effect fn(x) { ... }` (effectful):
- **Immutable Value-Capture:** Closures capture outer bindings by Perceus RC value (`dup` on capture, `drop` on free). There is one uniform repeatable `fn` type (no `Fn`/`FnOnce` split).
- **No Mutable Outer Captures:** Capturing an outer `mut` binding takes an immutable CoW snapshot at creation time; mutating an outer `mut` variable inside a closure is a compile-time error (`E_MUT_CLOSURE_CAPTURE`). *(Compiler-recognized `testing.rc_stats` and `testing.assert_no_leaks` measurement blocks are explicit exceptions.)*
- **Cycle Freedom:** Forbidding shared mutable capture cells ensures closures can never form Perceus reference cycles.

### 3.8 Runtime Metadata & Compile-Time Structural Reflection (`std::meta`)
`std::meta` provides two complementary, zero-runtime-overhead capabilities (complete API in [STDLIB.md §3.5](./STDLIB.md#35-stdmeta-metadata-introspection--compile-time-structural-reflection)):

1. **Static Runtime Metadata (`.rodata`):**
   - `///` item/field/method docs and `//!` module docs, names, modules, canonical type spellings, and kinds (`#Fn`, `#Type`, `#OpaqueType`, `#Alias`, `#Interface`, `#Field`, `#Module`) are emitted lazily as immortal `.rodata` `Meta` descriptors (`header == 0`).
   - Query via `meta.info`, `meta.name`, `meta.type_name`, `meta.doc`, `meta.module_info()`, and `meta.field_info[T]("field")` (resolving concrete types through `dyn Interface`, preserving `#Alias` before transparent expansion, and returning `null` for foreign `opaque type` fields).
   - `--strip-docs` strips only `doc: Str?` strings while preserving `name`, `type_name`, and all structural reflection.
2. **Compile-Time Structural Reflection (Monomorphized Codecs & Traversals):**
   - Expanded during Stage 3 monomorphization into ordinary typed HIR—zero runtime RTTI, full Perceus RC/effect/type safety, and unaffected by `--strip-docs`.
   - **Shape queries:** `meta.kind[T]()`, `meta.arity[T]()`, `meta.field_count[T]()`, `meta.field_names[T]()`, `meta.tag_names[T]()`, `meta.field[F](rec, "name")`.
   - **Type-shape dispatch:** `meta.dispatch[T](input, { ... })` (or `meta.dispatch[T, R](...)` inside closures) dispatches statically by concrete shape (`record`, `variant`, `newtype`, `opaque`, `tuple`, `array`, `empty_array`, `dyn_array`, `nullable`, `weak`, primitives, `other`, `otherwise`) with optional local single-method interface overrides via `via` (direct return) or `lift` (wrap in `#Ok`).
   - **Typed traversals & builders:** `meta.map_fields`, `meta.fold_fields`, `meta.build_fields`, `meta.map_tuple`, `meta.build_tuple`, `meta.visit_variant`, `meta.build_variant`, `meta.visit_inner`, `meta.build_inner`, plus fallible `try_*` variants that propagate errors in closed `[#Ok(V) | #Err...]` functions (`field_names`, `tag_names`, `map_fields`, `map_tuple` return `Array`). Visitors are pure local module functions named directly.
   - `std::json` builds its typed `to_value` / `from_value` / `encode` / `decode` codecs directly on these primitives (honoring `ToJson` / `FromJson` overrides, including built-in impls for `Vec[T]` and `Buffer`).

```blowfish
use std::meta

alias FlagResult[T] = [#Ok(T) | #FlagError(Str)]

fn to_wire[T](v: T) -> FlagResult[Array[u8]] {
    meta.dispatch[T](v, { bool: encode_bool, otherwise: unsupported })
}
fn encode_bool(b: Bool) -> FlagResult[Array[u8]] {
    if b { #Ok(b"Y") } else { #Ok(b"N") }
}
fn unsupported[T](_: T) -> FlagResult[Array[u8]] { #FlagError("unsupported type") }
```

### 3.9 Generics & Polymorphism
Square-bracket `[...]` generic lists unify type parameters, interface bounds (`T: Hashable + Display`), row variables with optional lacks constraints (`r \ {host, port}`), and const generics (`const N: usize`):
- **Checked Const Evaluation (`E_CONST_EVAL`):** Constant expressions in `[T; N + 1]` and top-level `const` declarations evaluate with checked arithmetic (overflow, underflow, and division by zero fail compilation). Top-level `const` items store scalars, `Str`/`Array[u8]`, and composite values in immortal `.rodata` (`header == 0`).
- **Monomorphization:** Generics, const lengths, row-polymorphic functions, and `meta.*` reflection are monomorphized per concrete call site. Polymorphic recursion with unbounded type growth is rejected (`E_POLY_RECURSION`). `extern "C"` functions must be concrete (non-generic).

---

## 4. Memory Model, Mutability & Concurrency (Biased Perceus RC)

1. **Biased Signed RC with Lazy Sidecar Table (`header: i64`):**
   - **`header > 0` (`1, 2, 3, ...`):** Thread-local inline non-atomic RC (`+1`/`-1`, `is_unique` is `header == 1`).
   - **`header == 0`:** Immortal static `.rodata` constant (skipped by `dup`, `drop`, and `mark_shared`).
   - **`header < 0 && (header & 1) == 0` (`-2, -4, ...`):** Cross-thread shared-immutable inline atomic RC (`atomic_fetch_sub(2, Relaxed)` on `dup`, `atomic_fetch_add(2, AcqRel)` on `drop`, freeing on `-2 -> 0`).
   - **`header < 0 && (header & 1) == 1`:** Tagged pointer to a lazily allocated 24-byte `SideTableEntry { obj_ptr, strong_rc, weak_rc }` installed on the first `Weak.new(x)`. When `strong_rc` hits `0`, the object payload frees immediately (`obj_ptr = 0x0`); the sidecar frees when `weak_rc` hits `0`.
2. **FBIP (Functional But In-Place) Reuse & CoW Mutation:** When `header == 1`, record updates and `mut` collection/buffer mutations reuse storage in-place; when `header != 1`, Perceus CoW-clones into a fresh thread-local `header == 1` allocation. (`RawVal.write` also updates in-place when sidecar-attached with thread-local `strong_rc == +1`.)
3. **Cycle Freedom & Deterministic OS Handles:** Value-semantic `mut` and immutable closure captures make reference cycles impossible in safe Blowfish. OS handles (`File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`) are Perceus-refcounted objects that deterministically close on last drop (or early via `.close()`, after which aliases cleanly return `#Closed`).

### 4.1 CoW Message-Passing OS-Thread Concurrency
Blowfish provides OS threads with bounded typed mailboxes and lazy CoW transfer—no locks, channels, fibers, or `move`/`copy` keywords (full method reference in [STDLIB.md §3.8](./STDLIB.md#38-concurrency-spawn-try_spawn-thread-inbox-reply)):

- **Spawning:**
  - `spawn(inbox) { ... }` / `spawn(inbox, cap: N) { ... } -> Thread[Msg, Ret]` (default capacity `64`; `cap: 0` traps with `spawn` and returns `#SpawnFailed` with `try_spawn`; `Msg` inferred via HM row polymorphism, defaulting to `Never` if unconstrained; unconstrained reply payload defaults to `Unit`).
  - Fork-join shorthand: `spawn { ... } -> Thread[Never, Ret]` (zero mailbox allocation).
  - Fallible form: `try_spawn ... -> [#Ok(Thread[Msg, Ret]) | #SpawnFailed(Str)]`.
- **Handles:**
  - `Thread[Msg, Ret]` (shareable): `send`, `try_send`, `ask`, `ask_timeout(ms, fn(reply) { ... })`, `close`, `join`, `try_join`. Always `close()` before `join()` for workers looping until `#Closed`. Double `join()` traps (`AlreadyJoinedError`, exit `101`); self-join/self-`ask` traps (`DeadlockError`, exit `101`).
  - `Inbox[Msg]` (strictly thread-confined; cannot be captured by closures or nested workers): `recv`, `try_recv`, `recv_timeout(ms)`.
  - `Reply[R]` (one-shot, shareable): `send(val) -> [#Ok(()) | #AlreadyReplied | #CallerGone]`; dropping unused wakes caller with `#NoReply`.
- **Cross-Thread Transfer (`mark_shared`):**
  - **Pure data:** Unique graphs (`header == 1`) transfer zero-copy staying thread-local non-atomic; aliased graphs promote once to shared-immutable (`header < 0`) so broadcasts copy 0 bytes and mutate lazily via CoW.
  - **OS handles (`File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`) & `RawPtr[T]`:** Require exclusive unique ownership on transfer (`internal_hits == rc`), transferring zero-copy or trapping fail-fast with `AliasedHandleError` (exit `101`).

---

## 5. Effect System & Error Handling

### 5.1 Purity by Default & Signature-Level `effect fn`
- Functions declared with `fn` are **strictly pure** (`<>`). Calling an `effect fn` from a pure `fn` is a compile-time error (`E_EFFECT_IN_PURE_FN`).
- Functions declared with `effect fn` automatically infer their exact effect row from the body and callees.
- Explicit capability ceilings (`pub effect<io, fs> fn load(...)`) restrict the inferred row to at most the listed tags.

### 5.2 Built-in Side-Effect Catalog (8 Tags)

| Effect Tag | Covers |
| :--- | :--- |
| `io` | Standard I/O (`stdin`/`stdout`/`stderr`), `io.exit`, environment variables |
| `fs` | Filesystem operations and `File` handles |
| `net` | TCP/UDP/TLS sockets, DNS, and `std::http` network operations |
| `proc` | Spawning and managing `ChildProcess` OS processes |
| `time` | Wall-clock time, monotonic clocks, `sleep` |
| `rand` | OS entropy and non-deterministic randomness |
| `conc` | `spawn` / `try_spawn` OS threads and `Thread` / `Inbox` / `Reply` mailboxes |
| `ffi` | Calling imported `extern "C"` / `extern "rust"` functions |

### 5.3 Higher-Order Effect Polymorphism
Higher-order operations (`.map`, `.filter`, `.fold`, `Thread.ask`, user callbacks) parameterize their effect row by an effect variable from the callback: passing a pure `fn(...)` keeps the call pure; passing an `effect fn(...)` propagates its effects into the caller.

### 5.4 Recoverable Errors (`?`) & `main` Entry Point
- Postfix `?` operates strictly on `[#Ok(T) | ..r]` variants (never on `T?`, which uses `?.`/`??`): it unwraps `#Ok(val)` and forwards all other tags into the enclosing function's return row. Two `?` sites forwarding the same tag name must unify their payload types. `return`, `break`, `continue`, and `?` never jump across closure or `spawn` boundaries.
- **Entry Point (`main`):** May be pure (`fn main`) or effectful (`effect fn main`), optionally taking `(args: Array[Str])`, and returning `Unit`, `Never`, `i32`/`Int` (exit code `0..=99`; out-of-range traps with `InvalidExitCode`, exit `101`), or `[#Ok(()) | ..]` (unmatched error variant prints to `stderr` and exits `1`).

---

## 6. Modules, Standard Library, Testing, Packages & CLI

### 6.1 Modules & Visibility (File = Module)
- Every `.bf` file under `src/` defines a module matching its path (`src/net/http.bf` → `net::http`).
- Declarations are module-private unless marked `pub`. Library roots (`src/lib.bf`) re-export public surfaces with `pub use module::{Item1, Item2}`.
- Imports use `::` (`use std::io`, `use std::{io, fs}`, `use net::http::{Client, get}`, `use math::vector as vec`). Imported module namespaces access members via `.` (`io.println(...)`) or `::` (`std::io::println(...)`).
- **`io` (`std::io`) and `testing` (`std::testing`) are pre-imported automatically** in every module.

### 6.2 Standard Library Overview
See **[STDLIB.md](./STDLIB.md)** for the complete API specification:
- **Compiler-intrinsic modules:** `std::io`, `std::mem` (`RawVal`, `Weak`), `std::ffi` (`RawPtr`), `std::meta`, `std::testing`, `std::proc`.
- **Embedded Blowfish modules (`stdlib/*.bf` via `bf-stdlib`, overridable via `BF_STDLIB_DIR`):** `std::vec` (`Vec`), `std::map` (`Map`), `std::buffer` (`Buffer`), `std::collections` (re-exporting `Vec`, `Map`, `Buffer` — all three also auto-imported in the prelude), `std::fs`, `std::net` (TCP/UDP/TLS), `std::http` (HTTP/1.1 + HTTPS client/server), `std::time`, `std::rand`, `std::math`, `std::ascii`, `std::str`, `std::path`, `std::iter`, `std::json` (RFC 8259 parser/serializer + typed structural codecs).
- **Internal namespace:** `std::__os` is strictly private to `std::*` modules (`E_PRIVATE_ITEM` outside `std::*`).

### 6.3 Built-in Testing (`std::testing` & `bf test`)
- Discovers zero-argument top-level `test_*` functions (pure or `effect fn`, returning `[#Ok(()) | #Fail(Str)]` or `Unit`) in `*_test.bf` files (or a bundle's `test.dir`, defaulting to `tests/`).
- Each test runs in an isolated subprocess, supports `--check-leaks` (verifying runtime allocation & weak sidecar accounting), `--filter <pat>`, `--nocapture`, and `--json` reporting.
- `testing.rc_stats` and `testing.assert_no_leaks` measure Perceus allocations/FBIP reuses; `testing.expect_exit(code, effect fn() { ... })` runs a lifted thunk in an isolated child process to verify deliberate traps (exit `101`).

### 6.4 Bundles (`bundle.json`), Lockfiles (`bundle.lock`), Archives (`.bfz`) & Registries
- **`bundle.json`** (strict schema, unknown fields rejected):
  - Required: `schema_version` (`1`), `name` (`"owner/project"`, each segment 2–64 chars `[a-z][a-z0-9-]*`), `version` (SemVer), `kind` (`"app"` or `"lib"`).
  - Entry point: `main` (required for `"app"`, e.g. `"src/main.bf"`) or `root` (optional for `"lib"`, defaults to `"src/lib.bf"`).
  - Dependencies: `dependencies` mapping `"owner/pkg"` → `{ "alias"?, "source": { "path": "..." } | { "zip": "...", "sha256"? } | { "registry": "<name>", "version": "<semver-req>" } }`.
  - Registries: optional `registries` map (`"<name>": "<https-url-or-local-path>"`, overriding `~/.blowfish/config.json`). Sparse index entries live at `<index>/<owner>/<pkg>.json` with versioned `.bfz` archive URLs, SHA-256 digests, and optional `"yanked": true`.
  - Testing: optional `test: { "dir"?, "dev_dependencies"? }`.
  - FFI: optional `ffi: { "rust_bridge"?, "rust_crates"?, "c_libs"? }`.
- **`bundle.lock` (`lock_version: 1`):** Pins resolved dependency graphs (`root`, `bundles`, `dev_bundles`, `dev_imports`), source hashes, inferred effects, and Cargo lockfiles (`ffi_lock`) for reproducible `--locked` builds and `bf audit`.
- **`.bfz` Source Archives (`bf pack`):** Packs a bundle into a deterministic ZIP archive (stripping `test` / dev-only metadata) and prints its SHA-256 digest.

### 6.5 Toolchain CLI (`bf` & `bf-analyzer`)
Global flag (before `--`): `--strip-docs`. Version/help: `-V` / `--version`, `-h` / `--help`.

| Command | Synopsis |
| :--- | :--- |
| `bf run` | `bf run [file.bf\|path\|archive.bfz] [--locked] [--emit=ast,hir,perceus,clif,asm] [--checked-overflow \| --no-checked-overflow] [-- <args...>]` |
| `bf build` | `bf build [file.bf\|path\|archive.bfz] [--locked] [--release] [--staticlib] [--checked-overflow \| --no-checked-overflow] [--emit=...,obj,o] [-o <out>]` |
| `bf test` | `bf test [path] [--filter <pat>] [--check-leaks] [--json] [--nocapture] [--locked]` |
| `bf dump` | `bf dump <ast\|hir\|perceus\|clif\|asm> [path] [--locked] [--fn <glob>] [--pass <pre-rc\|post-borrow\|post-rc\|post-fbip\|pre-opt\|post-opt>] [--json] [-o <out>] [--checked-overflow \| --no-checked-overflow]` |
| `bf lock` | `bf lock [path] [--locked]` |
| `bf pack` | `bf pack [path] [--locked] [-o <archive.bfz>]` |
| `bf audit` | `bf audit [path] [--check <baseline.json>] [--locked] [-o <report.json>]` |

`bf-analyzer` provides IDE diagnostics, hover, go-to-definition, and completions (used by the VS Code / Antigravity extension). Cache and stdlib paths can be overridden with `BF_CACHE_DIR` and `BF_STDLIB_DIR`.

---

## 7. Native Interop: Direct C ABI (`extern "C"`) & Rust Bridge (`extern "rust"`)

### 7.1 Direct `extern "C"` & `repr(C)` Layer (Cargo-Free Native Lowering)
Blowfish lowers `extern "C"` imports and `pub extern "C" fn` exports **directly in Cranelift (`bf-codegen::foreign`)** to the host platform's native C ABI (`SystemV` x86_64, `WindowsFastcall`, `AAPCS64` / `AppleAarch64`) with **zero generated Rust/Cargo shims**:

- **C-ABI Types:** All numeric scalars (`i8..i128`, `u8..u128`, `isize`, `usize`, `f32`, `f64`), `Bool` (`0`/`1`, normalizing non-zero C returns to `1`), `RawPtr[T]`, `RawPtr[T]?`, non-empty fixed arrays `[T; N]` (`N > 0`) of C-ABI types, and concrete `repr(C)` nominal records. `Unit` is allowed only as a return type (`void`). Raw `Char` is disallowed in `extern "C"` (pass/return `u32`). Returning `NULL` from C for a non-nullable `RawPtr[T]` traps immediately (exit `101`).
- **`repr(C)` Rules:** Requires a **concrete (non-generic), non-empty, non-recursive nominal record with non-optional fields** whose field types are all C-ABI compatible (no Perceus-managed heap pointers such as `Str`, `Array[T]`, `Vec`, `Map`, `Buffer`, `RawVal`, `Weak`, closures, or `dyn`). Nested `[T; N]` fields inside a `repr(C)` record remain inline in the C struct payload even when `> 32` bytes, while an outer `> 32`-byte `repr(C)` record is Perceus-boxed as `[ header: i64 | payload ]`. Both `pub repr(C) type` and `repr(C) pub type` are accepted.
- **Passing `repr(C)` Structs:**
  1. **By Value (`a: Point` → C `Point`):** Lowered directly by Cranelift according to platform ABI rules (register splitting, HFA, `StructArgument`, `StructReturn`), stripping the 8-byte Perceus header for boxed `> 32`-byte structs.
  2. **By Read-Only Pointer (`ref m: Matrix4` → C `const Matrix4*`):** Zero-copy call-scoped pointer directly to the struct payload (`ptr + 8` if boxed, or stack slot if unboxed).
  3. **By Mutable In-Out Pointer (`mut p: Point` → C `Point*`):** Prepares an exclusive CoW payload copy for C and writes the updated value back through normal in-out `mut` return handling.
- **Declaration Rules:**
  - Inside `extern "C" { ... }` blocks, declarations cannot be `pub`, cannot be generic, cannot have untyped parameters, cannot combine `ref` and `mut` on the same parameter, and are automatically marked effectful (`<ffi>`) even if the `effect` keyword is omitted.
  - Exported `pub extern "C" fn` functions require `pub`, must be concrete (non-generic), accept only C-ABI parameters/returns (including `ref` and `mut`), and carry `<ffi>` only if their body performs foreign calls.
- **Cargo-Free Standalone Linking:** Standalone distributions bundle prebuilt runtime archives (`libbf_standalone.a`, `bf_staticlib.lib` / `libbf_staticlib.a`) and a native linker (`rust-lld.exe` on Windows, `zig` on Linux/macOS), so executables, `--staticlib` exports, and `extern "C"` programs linking `ffi.c_libs` build with **zero Cargo/Rust dependency**. In `--staticlib` builds, exported `pub extern "C" fn` entry points auto-initialize the runtime (`bf_rt_init()` is also exported and idempotent).

```blowfish
use std::ffi::RawPtr

repr(C) type Point   = { x: f64, y: f64 }
repr(C) type Matrix4 = { m: [f64; 16] }
opaque type DbHandle = Unit

extern "C" {
    effect fn midpoint(a: Point, b: Point) -> Point
    effect fn draw_mesh(ref m: Matrix4)
    effect fn translate(mut p: Point, dx: f64, dy: f64)
    effect fn db_open(port: u16) -> RawPtr[DbHandle]?
}

pub extern "C" fn distance_squared(a: Point, b: Point) -> f64 {
    let dx = a.x - b.x
    let dy = a.y - b.y
    dx * dx + dy * dy
}
```

### 7.2 Automated `extern "rust"` Bridge
For interop with Rust crates and managed types (`Str`, `Array[u8]`, `Char`, `Unit`, `T?` ↔ `Option<T>`, `[#Ok(T) | #Err(E)]` ↔ `Result<T, E>`), Blowfish supports `extern "rust" from "<source>" { ... }` blocks (where `<source>` is `"bridge"` for `ffi.rust_bridge`, `"std"` / `"core"`, or a crate declared in `ffi.rust_crates`; ASCII `[A-Za-z0-9_-]`):

```blowfish
extern "rust" from "flate2" {
    effect fn decompress(data: Array[u8]) -> [#Ok(Array[u8]) | #Err(Str)]
}
```

1. Generates a thin Cargo shim crate compiling `ffi.rust_bridge` into an isolated per-bundle module (`mod bf_bridge_<hash>`) and wrapping every foreign call in `std::panic::catch_unwind` (routing Rust panics into `bf_rt_panic`, exit `101`).
2. Marshals `Str` and `Array[u8]` via Blowfish C-ABI descriptors (`BfStr`, `BfBytes`, `BfResult`) and allocates returned strings/`Array[u8]` buffers through `bf_alloc_str` / `bf_alloc_bytes` (with fresh `header == 1` Perceus headers; supplied via `BfRtVtable` in JIT `cdylib` mode).
3. Every call to an imported `extern "C"` or `extern "rust"` function carries the `ffi` effect (reported by `bf audit`).

---

## 8. Custom Perceus IR, Memory Layout & Cranelift Backend

### 8.1 Compiler Pipeline Overview

```text
Source (.bf) + Embedded Stdlib (bf-stdlib)
   │
   ▼
[1. Lexer & Parser]            (Minimal grammar, flat operators, `#Tag`, `///`/`//!` docs → AST)
   │
   ▼
[2. HM Type & Effect Checker]  (Type & effect-row inference, record/variant row unification,
   │                            widening, null smart-casts, interface coherence, `effect fn`)
   ▼
[3. Monomorphizer & Reflect]   (Specialize generics, const `[T; N]`, rows, `meta.*` structural
   │                            reflection, most-specific interface dispatch → Typed HIR)
   ▼
[4. Custom Perceus IR]         (SSA block-parameter IR, borrow inference, biased signed
   │                            `dup`/`drop`, FBIP reuse tokens, CoW lowering, `mark_shared`)
   ▼
[5. Cranelift Backend]         (CLIF IR → native C ABI & Fast ABI via `cranelift-object` AOT
   │                            or `cranelift-jit` in-memory execution)
   ▼
Native Binary / Staticlib (.a / .lib)
```

### 8.2 Value & Heap Memory Layout

Blowfish uses a **hybrid unboxed / Perceus-boxed representation** with a **32-byte inline threshold**:

| Type Category | Representation | RC Header? | Nullable `T?` Layout |
| :--- | :--- | :--- | :--- |
| Scalars (`Int`, `Float`, `Bool`, `Char`, `Unit`, `Never`) | Unboxed register / stack | No | `{ tag: u8, val: T }` |
| Small flat records, tuples, non-recursive variants (`<= 32`B; variant payload aligned to `max_align.max(8)`) | Unboxed stack/register struct | No | `{ tag: u8, val: T }` |
| Small fixed arrays `[T; N]` (`sizeof(T) * N <= 32`B) | Inline stack/register array | No | `{ tag: u8, val: T }` |
| Large records, tuples, variants, `[T; N]` (`> 32`B), recursive ADTs/records | Perceus heap pointer (`mimalloc`, `[ header: i64 \| payload ]`) | Yes | **`0x0` null-pointer niche** |
| `Str`, `Array[T]`, `RawVal[T]`, OS/Thread handles | Perceus heap pointer (`mimalloc`; `Str`/`Array[T]` share 24B `BfBufHeader` `[ header \| cap \| len ]`) | Yes | **`0x0` null-pointer niche** |
| `Vec[T]`, `Map[K, V]`, `Buffer` (pure Blowfish) | Standard unboxed nominal records (`16`B / `32`B / `16`B) holding `Array[...]` | Via inner `Array` | `{ tag: u8, val: T }` |
| `Weak[T]` | 8B `side_ptr` (`Weak[dyn I]`: 16B) | Sidecar `SideTableEntry` (bit 0 = `1` for immortal `.rodata`) | **`side_ptr == 0x0` niche** |
| `RawPtr[T]` | Unboxed machine pointer | No | **`0x0` null-pointer niche** |
| `dyn Interface` / `dyn (A + B)` | Fat pointer `{ data_ptr, vtable_ptr }` (vtable includes methods, `drop`, `mark_shared`, and `Meta` ptr) | Yes (on `data_ptr`) | **`data_ptr == 0x0` niche** |
| Functions / closures (`HirType::Fn`) | 16-byte fat value `{ fn_ptr, env_ptr }` | Yes (on `env_ptr` when non-null) | **`fn_ptr == 0` niche** |
| `RcStats` | Unboxed 48-byte struct (`6 * usize`) | No | `{ tag: u8, val: RcStats }` |

Default allocator: `mimalloc` (thread-local size-class slabs with safe cross-thread frees).

### 8.3 Custom Perceus IR (SSA Block-Parameter IR)

Before RC insertion, **borrow inference** marks read-only parameters `borrowed` (eliminating caller `dup`/`drop`) and escaping/mutated parameters `owned`. Core Perceus IR instructions:

| Instruction | Semantics |
| :--- | :--- |
| `dup %x` | Biased strong RC increment (`header > 0` non-atomic `+1`; inline shared `< 0` `atomic_fetch_sub(2, Relaxed)`; sidecar `bf_rt_side_dup`; immortal `0` no-op) |
| `drop %x, TypeId` | Biased strong RC decrement (frees on `0` via `drop_fields` + `mi_free`, or `bf_rt_side_drop` for sidecar; immortal `0` no-op) |
| `is_unique %x -> %b` | `(%x != 0) && (%x->header == 1)` (`RawVal.write` also accepts sidecar with thread-local `strong_rc == +1`) |
| `drop_reuse %x -> %tok` | For records/variants: if `header == 1`, drops child fields and returns `%x` as reuse token, else drops `%x` and returns `null`. For `Array[T]` / boxed `[T; N]`: prepares a uniquely writable `header == 1` buffer (reusing `%x` in-place when `header == 1`, or CoW-cloning and dropping `%x` otherwise) |
| `alloc_reuse %tok, Size -> %p` | Reuses `%tok` in-place (`header = 1`) or allocates via `mi_malloc` |
| `alloc_reuse_array %tok, %idx, %val -> %arr` | Consumes a linear array reuse token `%tok`, bounds-checks `%idx < len`, drops the overwritten element, stores `%val` in-place, and returns the updated array |
| `weak_new` / `weak_dup` / `weak_drop` / `weak_upgrade` | Separate sidecar weak RC ops (bit-0 immortal tag for `.rodata`; race-free CAS upgrade when shared) |
| `mark_shared %x, TypeId` | Monomorphized cross-thread transfer: unique pure graphs stay thread-local; aliased graphs promote to atomic negative counts; sidecars/weaks flip both counts negative; paths containing OS handles (`File`, `TcpStream`, `TcpListener`, `UdpSocket`, `ChildProcess`) or `RawPtr` verify `internal_hits == rc` or trap with `AliasedHandleError` (exit `101`) |
| `br_if`, `jump`, `switch_tag`, `call`, `call_indirect`, `return` | Cranelift-aligned SSA CFG control flow |

Every Stage 4 function passes the built-in **Perceus IR Verifier** (dominance, block-parameter types, RC balance, reuse token pairing) before Cranelift verification. Inspect any pass with `bf dump perceus --pass=pre-rc|post-borrow|post-rc|post-fbip` and `bf dump clif --pass=pre-opt|post-opt`.

### 8.4 Cranelift Codegen, ABI & Runtime Safety
- **Targets:** AOT (`cranelift-object` → standalone binaries & staticlibs) and JIT (`cranelift-jit` for `bf run` / `bf test`).
- **Calling Conventions:** Internal functions use Cranelift `Fast` (native multi-value returns for in-out `mut` writeback); `extern "C"` uses the native platform C ABI directly.
- **Overflow & Safety:**
  - Integer arithmetic is **checked by default** in `bf run` and debug `bf build`, and **wrapping by default** in `bf build --release` (explicitly toggleable via `--checked-overflow` / `--no-checked-overflow`).
  - Array (`[T; N]`, `Array[T]`), `Vec`, `Buffer`, and `Str` indexing are bounds-checked at runtime.
  - Unrecoverable faults (`AliasedHandleError`, `AlreadyJoinedError`, `DeadlockError`, `InvalidExitCode`, null `RawPtr` from C, bounds/division traps, explicit `panic(msg)`) print a diagnostic and abort the process fail-fast with exit status `101` (no unwinding).

---

## 9. Formal Core Grammar (EBNF Summary)

Mirrors [Blowfish.ebnf](./Blowfish.ebnf) and `crates/bf-syntax/src/{lexer,token,parser}.rs`. See [Blowfish.ebnf](./Blowfish.ebnf) for full lexical and layout rules.

```ebnf
Program         := Separators ModuleDoc* ( DocComment* Item Separators )*
Item            := "pub"? ( UseDecl | ConstDecl | AliasDecl | FnDecl | InterfaceDecl | ReprC? TypeDecl )
                 | ReprC "pub" TypeDecl
                 | ImplDecl | ExternDecl
ReprC           := "repr" "(" "C" ")"
UseDecl         := "use" Path ( "as" Name | "::" "{" ImportItem ( "," ImportItem )* ","? "}" )?
ImportItem      := Name ( "as" Name )?
ConstDecl       := "const" Name ":" TypeExpr "=" Expr
AliasDecl       := "alias" PascalIdent TypeParams? "=" TypeExpr
TypeDecl        := "opaque"? "type" PascalIdent TypeParams? "=" TypeExpr

Name            := Ident | PascalIdent
Path            := Name ( "::" Name )*
Qualified       := Name "::" Path

FnDecl          := FnSig Block
FnSig           := EffectPrefix? "fn" ( Path "." )? Ident TypeParams?
                   "(" ( Param ( "," Param )* ","? )? ")" ( "->" TypeExpr )?
Param           := "ref"? "mut"? Ident ( ":" TypeExpr )?
EffectPrefix    := "effect" ( "<" ( Ident ( "," Ident )* ","? )? ">" )?

InterfaceDecl   := "interface" PascalIdent TypeParams? Bounds? "{" Separators
                   ( DocComment* ( "type" PascalIdent Bounds? | FnSig Block? ) Separators )* "}"
ImplDecl        := "impl" TypeParams? BaseType "for" TypeExpr "{" Separators
                   ( DocComment* ( "type" PascalIdent "=" TypeExpr | FnDecl ) Separators )* "}"
ExternDecl      := "extern" ( "\"C\"" | "\"rust\"" "from" StrLit ) "{" Separators
                   ( DocComment* FnSig Separators )* "}"
                 | "pub" "extern" "\"C\"" FnDecl

TypeParams      := "[" ( TypeParam ( "," TypeParam )* ","? )? "]"
TypeParam       := "const" PascalIdent ":" TypeExpr
                 | PascalIdent Bounds?
                 | Ident ( "\\" "{" ( Ident ( "," Ident )* ","? )? "}" )?
Bounds          := ":" BaseType ( "+" BaseType )*
TypeArgs        := "[" ( TypeArg ( "," TypeArg )* ","? )? "]"
TypeArg         := TypeExpr | "<" ( Ident ( "," Ident )* ","? )? ">" | ConstExpr
ConstExpr       := ConstProd ( ( "+" | "-" ) ConstProd )*
ConstProd       := ConstAtom ( ( "*" | "/" | "%" ) ConstAtom )*
ConstAtom       := IntLit | Path | "(" ConstExpr ")" | "-" ConstAtom

TypeExpr        := BaseType ( "?" | "??" )*
BaseType        := NamedType | DynType | FnType | RecordType | VariantType
                 | "(" TypeList? ")" | "[" TypeExpr ";" ConstExpr "]"
NamedType       := Path TypeArgs?
DynType         := "dyn" ( NamedType | "(" NamedType ( "+" NamedType )* ")" )
FnType          := EffectPrefix? "fn" "(" ( "mut"? TypeList )? ")" ( "->" TypeExpr )?
RecordType      := "{" ( FieldType "," )* ( FieldType | ".." Ident ","? )? "}"
FieldType       := DocComment* Ident "?"? ":" TypeExpr
VariantType     := "[" ( ".." Ident | VariantArm ( "|" VariantArm )* ( "|" ".." Ident )? ) "]"
VariantArm      := "#" PascalIdent ( "(" TypeList? ")" )?

Block           := "{" Separators ( Stmt Separators )* "}"
Stmt            := "let" "mut"? Pattern ( ":" TypeExpr )? "=" Expr
                 | "while" Condition Block
                 | "for" Pattern "in" HeaderExpr Block
                 | Place "=" Expr
                 | Expr
Place           := Ident ( "." ( Name | IntLit ) | "[" Expr "]" )*
Condition       := ( "let" Pattern "=" )? HeaderExpr

Expr            := CoalesceExpr RangeTail? | RangeTail
RangeTail       := ".." CoalesceExpr? | "..=" CoalesceExpr
CoalesceExpr    := LogicExpr ( "??" CoalesceExpr )?
LogicExpr       := CmpExpr ( ( "and" CmpExpr )+ | ( "or" CmpExpr )+ )?
CmpExpr         := AddExpr ( ( "==" | "!=" | "<" | "<=" | ">" | ">=" ) AddExpr )?
AddExpr         := MulExpr ( ( "+" | "-" ) MulExpr )*
MulExpr         := UnaryExpr ( ( "*" | "/" | "%" ) UnaryExpr )*
UnaryExpr       := ( "-" | "not" ) UnaryExpr | PostfixExpr
PostfixExpr     := Primary ( ( "." | "?." ) ( Name | IntLit )
                           | TypeArgs? "(" ArgList? ")"
                           | "[" Expr "]"
                           | "?" )*
ArgList         := Arg ( "," Arg )* ","?
Arg             := "mut"? Expr

Primary         := Literal | BytesLit | InterpStr | Path
                 | TypePath TypeArgs "." Name
                 | TypePath TypeArgs? RecordBody
                 | "#" PascalIdent ( "(" ExprList? ")" )?
                 | "(" ExprList? ")" | ArrayLit | AnonRecord
                 | Block | IfExpr | MatchExpr | "loop" Block
                 | "break" Expr? | "continue" | "return" Expr?
                 | ClosureExpr | SpawnExpr
RecordBody      := "{" ( ".." Expr ","? )? Fields? "}"
AnonRecord      := "{" ( Fields | ".." Expr "," Fields? ) "}"
Fields          := Ident ":" Expr ( "," Ident ":" Expr )* ","?
ArrayLit        := "[" ( Expr ";" ConstExpr | ExprList )? "]"
IfExpr          := "if" Condition Block ( "else" ( IfExpr | Block ) )?
MatchExpr       := "match" HeaderExpr "{" Separators ( MatchArm Separators )* "}"
MatchArm        := Pattern ( "if" Expr )? "=>" Expr ","?
ClosureExpr     := EffectPrefix? "fn" "(" ( Binding ( "," Binding )* ","? )? ")" ( "->" TypeExpr )? Block
SpawnExpr       := ( "spawn" | "try_spawn" ) ( "(" Ident ( "," "cap" ":" Expr )? ")" )? Block

Pattern         := AtomPattern ( "|" AtomPattern )*
AtomPattern     := "_" | "mut"? Ident | Literal | "-" ( IntLit | FloatLit )
                 | "(" PatternList? ")" | RecordPattern | ArrayPattern
                 | "#" PascalIdent ( "(" PatternList? ")" )?
                 | ( PascalIdent | Qualified ) ( "(" PatternList? ")" | RecordPattern )?
RecordPattern   := "{" ( FieldPat "," )* ( FieldPat | ".." ","? )? "}"
FieldPat        := "mut"? Ident ( ":" Pattern )?
ArrayPattern    := "[" ( Pattern "," )* ( Pattern | ".." Ident? ","? )? "]"
```

---

## 10. End-to-End Reference Example

```blowfish
use std::{io, json}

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

alias BonusReport = { jobs: Int, total: Int }

// Effectful: signature marked `effect fn`, infers <io, conc> from body
effect fn main() {
    let raw_bonuses: [Str; 2] = ["25", "-5"]

    // Typed bounded-mailbox worker: Msg inferred automatically from `inbox.recv()`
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

    let mut total = 0
    if let #Ok(computed) = worker.ask(fn(reply) { #Process(raw_bonuses, reply) }) {
        for res in computed {
            match res {
                #Ok(b) => {
                    total = total + b
                    io.println("Bonus: {b} hash={hash(b)}")
                }
                #InvalidInt(s) => io.println("Not an int: {s}")
            }
        }
    }
    let _ = worker.send(#Stop)
    let jobs = worker.join()
    io.println(json.encode({ jobs: jobs, total: total }))
}
```

---

## Spec Revision History

- [x] **Rounds 1–12:** Core syntax, flat operators, signature-marked inferred `effect fn`, HM + row polymorphism, nominal `type`/`opaque type`/`alias`, biased signed Perceus RC (`header: i64`), lazy sidecar `Weak[T]`, CoW bounded-mailbox OS-thread concurrency (`spawn`/`Thread`/`Inbox`/`Reply`), `Meta` `.rodata` descriptors, custom Perceus IR + Cranelift backend, and `bf audit` capability reporting.
- [x] **Collections Refactor & Array FBIP:**
  - Removed built-in `Vec`, `Bytes`, and `Map` from the compiler, IR, codegen, and runtime; made `[T; N]` and runtime-sized heap `Array[T]` the sole built-in collections with explicit linear FBIP reuse tokens (`drop_reuse` → `alloc_reuse_array`) on element assignment.
  - Added pure-Blowfish `std::vec::Vec[T]`, `std::map::Map[K, V]`, and `std::buffer::Buffer` (on `Vec[u8]`), auto-imported in the prelude and re-exported by `std::collections`.
  - Standardized `b"..."` literals, `Str.as_bytes()`, `Str.from_utf8`, `std::__os`, `std::meta`, `main(args: Array[Str])`, and `extern "rust"` byte boundaries on `Array[u8]` and `Array[Str]`.
- [x] **Repository Sync (v0.4.0):**
  - Split the complete standard library reference into [STDLIB.md](./STDLIB.md) covering all prelude interfaces/primitives, intrinsic modules, and all 11 embedded Blowfish stdlib modules (`fs`, `net` with TLS, `http`, `time`, `rand`, `math`, `ascii`, `str` with `Pattern`, `path`, `iter`, `json`).
  - Documented compile-time structural reflection (`std::meta`: `kind`, `arity`, `field_count`, `field_names`, `tag_names`, `field`, `dispatch` with `via`/`lift`, `map_fields`/`fold_fields`/`build_fields`, `map_tuple`/`build_tuple`, `visit_variant`/`build_variant`, `visit_inner`/`build_inner` + `try_*`).
  - Updated FFI and linking to reflect **direct Cranelift native C ABI lowering** (`bf-codegen::foreign`) and **Cargo-free standalone builds**, keeping Cargo shim generation strictly for `extern "rust"`.
  - Documented the complete `bf` CLI (`run`, `build`, `test`, `dump`, `lock`, `pack`, `audit`), `bf-analyzer`, `bundle.json`/`bundle.lock`, `.bfz` archives, sparse registries, and `std::testing`.
  - Corrected all specification discrepancies against the compiler: UFCS iterator protocol (no `Iterable`/`Iterator` interfaces), prelude `Index`/`IndexMut` (no `std::ops`), exact OS handle names (`TcpStream`/`TcpListener`/`UdpSocket`), `Bytes.new()` immortal sentinel, full numeric widening (`isize`/`usize`) & `try_to_*` vs `trunc_to_*` targets, multi-bound `dyn (A + B)` & object-safety rules, root-`LocalId` disjoint-place aliasing, tuple indexing, `main` returning `Never`, pre-imported `io`/`testing`, and exact grammar sync with [Blowfish.ebnf](./Blowfish.ebnf).
