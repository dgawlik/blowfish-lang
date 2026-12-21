# Blowfish Standard Library Reference

> **Companion to:** [LANGUAGE.md](./LANGUAGE.md)
> **Implementation:** Compiler built-ins (`crates/bf-types`, `crates/bf-rt`) + embedded pure/OS Blowfish modules (`stdlib/*.bf` via `crates/bf-stdlib`)

---

## 1. Architecture & Module Overview

Blowfish's standard library is split into three layers:

1. **Built-in Prelude (always in scope, no `use` required):**
   - Primitive & built-in types (`Int`/`i8..u128`, `Float`/`f32`/`f64`, `Bool`, `Char`, `Str`, `Bytes`, `Unit`, `Never`, `[T; N]`, `T?`, ranges, `Vec[T]`, `Map[K, V]`, `RawVal[T]`, `Weak[T]`, `RawPtr[T]`, `Meta`, `RcStats`, OS handles `File`/`TcpStream`/`TcpListener`/`UdpSocket`/`ChildProcess`, concurrency handles `Thread[Msg, Ret]`/`Inbox[Msg]`/`Reply[R]`, and built-in iterators).
   - Prelude interfaces: `From[S]`, `Eq`, `Ord`, `Display`, `Hashable`, `Index[Idx]`, `IndexMut[Idx]`.
   - Built-in free functions: `panic`, `to_str`, `hash`, `bit_and`, `bit_or`, `bit_xor`, `bit_not`, `shl`, `shr`.
   - Pre-imported namespaces: `io` (`std::io`) and `testing` (`std::testing`) are pre-imported into every module automatically (explicit `use std::io` / `use std::testing` is still idiomatic and recommended).
2. **Compiler-Intrinsic `std::*` Modules:**
   - `std::io`, `std::collections`, `std::mem`, `std::ffi`, `std::meta`, `std::testing`, `std::proc`.
3. **Embedded Blowfish-Written Modules (`stdlib/*.bf`):**
   - Compiled from real `.bf` source files embedded into `bf` and `bf-analyzer` via `crates/bf-stdlib` (override locally during development with `BF_STDLIB_DIR`):
   - **Pure:** `std::math`, `std::ascii`, `std::str`, `std::path`, `std::iter`, `std::json`.
   - **Effectful:** `std::fs`, `std::net`, `std::http`, `std::time`, `std::rand`.

> **Internal Namespace (`std::__os`):** Low-level OS intrinsics live under `std::__os` and are strictly private to `std::*` modules. Importing or calling `std::__os::*` from user code is a compile-time error (`E_PRIVATE_ITEM`).

### Effect Tags Used Across `std`

| Tag | Modules / Operations |
| :--- | :--- |
| `io` | `std::io` (`println`, `eprintln`, `print`, `eprint`, `read_line`, `env_get`, `exit`) |
| `fs` | `std::fs`, `File` handle methods |
| `net` | `std::net`, `std::http` I/O functions, `TcpStream` / `TcpListener` / `UdpSocket` methods |
| `proc` | `std::proc::spawn`, `ChildProcess` handle methods |
| `time` | `std::time` (`now`, `monotonic`, `sleep`) |
| `rand` | `std::rand` |
| `conc` | `spawn`, `try_spawn`, `Thread`, `Inbox`, `Reply` methods |
| `ffi` | Calls to imported `extern "C"` / `extern "rust"` functions |

---

## 2. Prelude: Interfaces, Free Functions & Primitive APIs

### 2.1 Prelude Interfaces

Always in scope without importing:

```blowfish
interface From[S] {
    fn from(src: S) -> Self
}

interface Eq {
    fn eq(self, other: Self) -> Bool
}

interface Ord {
    fn cmp(self, other: Self) -> [#Less | #Equal | #Greater]
}

interface Display {
    fn to_str(self) -> Str
}

interface Hashable {
    fn hash(self) -> u64
}

interface Index[Idx] {
    type Output
    fn index(self, idx: Idx) -> Self::Output
}

interface IndexMut[Idx]: Index[Idx] {
    fn index_set(mut self, idx: Idx, val: Self::Output)
    effect fn index_modify[R, e](mut self, idx: Idx, f: effect<e> fn(mut Self::Output) -> R) -> R
}
```

- **Built-in bound satisfaction:**
  - `Display`: satisfied by every type.
  - `Eq`, `Hashable`: satisfied by every type not containing a function type or a foreign `opaque type`.
  - `Ord`: satisfied by all integers, all floats, `Char`, and `Str`.
  - `Index` / `IndexMut`: built-in for `Vec[T]`, `[T; N]`, `Bytes` (`Idx = usize`), and `Map[K, V]` (`Idx = K`).
  - `From[S]`: also enables `.to[Target]()` syntax (including built-in `Str.to[Bytes]()` and `[u8; N].to[Bytes]()`).

### 2.2 Built-in Free Functions & Universal Methods

All built-in free functions are **pure**:

| Signature | Semantics |
| :--- | :--- |
| `panic(message: Str) -> Never` | Print diagnostic and abort the process immediately (exit `101`). |
| `to_str(value: T) -> Str` | Format any value (uses `Display.to_str` if implemented, else compiler-intrinsic formatting). |
| `hash(value: T) -> u64` | Intra-process keyed SipHash-1-3 (uses `Hashable.hash` if implemented; rejects fn types & foreign opaques). |
| `bit_and(a: I, b: I) -> I` | Bitwise AND on the widened integer join of `a` and `b`. |
| `bit_or(a: I, b: I) -> I` | Bitwise OR on the widened integer join of `a` and `b`. |
| `bit_xor(a: I, b: I) -> I` | Bitwise XOR on the widened integer join of `a` and `b`. |
| `bit_not(a: I) -> I` | Bitwise NOT on any integer type. |
| `shl(a: I, b: I) -> I` | Left shift (`b` coerces to `a`'s integer type; returns `a`'s type). |
| `shr(a: I, b: I) -> I` | Arithmetic (signed) / logical (unsigned) right shift. |

Universal value methods:
- `x.to_str() -> Str`
- `x.hash() -> u64`
- `x.inner() -> Inner` — unwraps non-opaque nominal newtypes and nominal ADTs (not nominal records; private outside the defining module for `opaque type`).
- `x.to[Target]() -> Target` — invokes `Target.from(x)` (or built-in `Bytes` conversions).

### 2.3 Numeric Parsing & Explicit Conversions

- `Int.parse(text: Str) -> [#Ok(Int) | #InvalidInt(Str)]`
- `Float.parse(text: Str) -> [#Ok(Float) | #InvalidFloat(Str)]`
- **Checked integer casts** (callable on any integer or float; integer targets only):
  - `x.try_to_i8()`, `try_to_i16()`, `try_to_i32()`, `try_to_i64()`, `try_to_int()`, `try_to_i128()`, `try_to_isize()`
  - `x.try_to_u8()`, `try_to_u16()`, `try_to_u32()`, `try_to_u64()`, `try_to_u128()`, `try_to_usize()`
  - Return type: `[#Ok(Target) | #Overflow]`.
- **Truncating / lossy casts** (callable on any integer or float):
  - `x.trunc_to_i8()`, `trunc_to_i16()`, `trunc_to_i32()`, `trunc_to_i64()`, `trunc_to_int()`, `trunc_to_i128()`, `trunc_to_isize()`
  - `x.trunc_to_u8()`, `trunc_to_u16()`, `trunc_to_u32()`, `trunc_to_u64()`, `trunc_to_u128()`, `trunc_to_usize()`
  - `x.trunc_to_f32()`, `trunc_to_f64()`, `trunc_to_float()`

### 2.4 `Char`

| Method | Signature | Description |
| :--- | :--- | :--- |
| `is_whitespace` | `c.is_whitespace() -> Bool` | Tests the Unicode `White_Space` property. |

### 2.5 `Str` (Immutable UTF-8 String)

Character positions and indexing operate on **Unicode scalar values** (`Char`). Use `byte_len()` or `Bytes.from(s)` for UTF-8 byte offsets.

| Operation | Signature | Description |
| :--- | :--- | :--- |
| `Str.from_utf8` | `Str.from_utf8(bytes: Bytes) -> [#Ok(Str) \| #InvalidUtf8(usize)]` | Validate UTF-8; error carries failing byte index. |
| Indexing | `s[index: usize] -> Char` | Zero-based scalar lookup (traps out of bounds). |
| `for` loop | `for c in s { ... }` | Iterates `Char` scalars linearly. |
| `len` / `char_count` | `s.len() -> usize` / `s.char_count() -> usize` | Unicode scalar count (O(N) UTF-8 scan). |
| `byte_len` | `s.byte_len() -> usize` | UTF-8 byte length (O(1)). |
| `is_empty` | `s.is_empty() -> Bool` | `true` iff `byte_len() == 0` (O(1)). |
| `is_char_boundary` | `s.is_char_boundary(byte_offset: usize) -> Bool` | Tests whether `byte_offset` (including `byte_len()`) lies on a UTF-8 scalar boundary (O(1)). |
| `get` | `s.get(index: usize) -> Char?` | Safe zero-based scalar lookup. |
| `slice` | `s.slice(range) -> [#Ok(Str) \| #OutOfBounds]` | Scalar-indexed slice (`lo..hi`, `lo..=hi`, `lo..`, `..hi`, `..=hi`, `..`). |
| `to_lowercase` | `s.to_lowercase() -> Str` | Full Unicode lowercase mapping. |
| `to_uppercase` | `s.to_uppercase() -> Str` | Full Unicode uppercase mapping. |
| `parse` | `s.parse[Int]() -> [#Ok(Int) \| #InvalidInt(Str)]` | Equivalent to `Int.parse(s)`. |
| `parse` | `s.parse[Float]() -> [#Ok(Float) \| #InvalidFloat(Str)]` | Equivalent to `Float.parse(s)`. |
| `to[Bytes]` | `s.to[Bytes]() -> Bytes` | View/convert UTF-8 bytes of `s`. |
| `iter` / `chars` | `s.iter() -> StrIter` / `s.chars() -> StrIter` | Iterator yielding `Char`. |
| `char_indices` | `s.char_indices() -> CharIndices` | Iterator yielding `(usize, Char)` (byte offset, scalar). |
| `bytes` | `s.bytes() -> BytesIter` | Iterator yielding raw UTF-8 `u8` bytes. |

See also [`std::str`](#48-stdstr) for search, split, replace, trim, and padding helpers.

### 2.6 `Bytes` (Zero-Copy Sliceable CoW Byte Buffer)

**Constructors:**
- `Bytes.new() -> Bytes` — empty buffer backed by an immortal sentinel (`header == 0`, zero heap allocation).
- `Bytes.with_capacity(capacity: usize) -> Bytes` — empty buffer with preallocated unique capacity (`header == 1`).
- `Bytes.from(value: Str | Vec[u8] | [u8; N]) -> Bytes` — convert string bytes, byte vector, or byte array.

**Read & Slice Methods:**
- `b[index: usize] -> u8` (traps out of bounds) / `b.get(index: usize) -> u8?`
- `b.len() -> usize`, `b.is_empty() -> Bool`
- `b.slice(range) -> [#Ok(Bytes) | #OutOfBounds]` — O(1) zero-copy view over any range form (`lo..hi`, `lo..=hi`, `lo..`, `..hi`, `..=hi`, `..`).
- `b.compact() -> Bytes` — copies only the visible view into a fresh exact-size buffer so retained small slices do not pin large parent buffers.
- `b.try_to_array[const N: usize]() -> [#Ok([u8; N]) | #LengthMismatch]` — copies into a fixed `[u8; N]` iff `b.len() == N`.
- `b.iter() -> BytesIter` (and `for byte in b { ... }`).
- Endian decoders (all return `[#Ok(T) | #OutOfBounds]`):
  - `b.read_u16_be(off: usize)`, `b.read_u16_le(off: usize)`
  - `b.read_u32_be(off: usize)`, `b.read_u32_le(off: usize)`
  - `b.read_u64_be(off: usize)`, `b.read_u64_le(off: usize)`
  - `b.read_f32_be(off: usize)`, `b.read_f32_le(off: usize)`
  - `b.read_f64_be(off: usize)`, `b.read_f64_le(off: usize)`

**Mutation Methods (`mut self`, in-place when unique whole buffer, CoW otherwise):**
- `b[index] = byte`
- `b.push(mut self, byte: u8) -> Unit`
- `b.append(mut self, other: Bytes) -> Unit`
- `b.clear(mut self) -> Unit`
- `b.truncate(mut self, length: usize) -> Unit`
- Endian appenders (all return `Unit`):
  - `b.write_u16_be(mut self, v: u16)`, `b.write_u16_le(mut self, v: u16)`
  - `b.write_u32_be(mut self, v: u32)`, `b.write_u32_le(mut self, v: u32)`
  - `b.write_u64_be(mut self, v: u64)`, `b.write_u64_le(mut self, v: u64)`

**Effect-Polymorphic Combinators:**
- `b.map(f: effect<e> fn(u8) -> U) -> Vec[U]`
- `b.filter(f: effect<e> fn(u8) -> Bool) -> Vec[u8]`
- `b.fold(init: A, f: effect<e> fn(A, u8) -> A) -> A`

### 2.7 Fixed-Size Arrays `[T; N]`

- Indexing: `a[i: usize] -> T`, `a[i] = v` (on `mut a`); `for x in a { ... }`
- `a.len() -> usize` (compile-time `N`), `a.is_empty() -> Bool`
- `a.get(index: usize) -> T?`
- `a.try_get(index: usize) -> [#Ok(T) | #OutOfBounds]`
- `a.iter() -> ArrayIter[T, N]`
- `a.to[Bytes]() -> Bytes` (when `T == u8`)
- Effect-polymorphic combinators:
  - `a.map(f: effect<e> fn(T) -> U) -> [U; N]` (preserves fixed length `N`)
  - `a.filter(f: effect<e> fn(T) -> Bool) -> Vec[T]`
  - `a.fold(init: A, f: effect<e> fn(A, T) -> A) -> A`

### 2.8 Ranges & Built-in Iterators

- **Range types:** `Range[T]` (`a..b`), `RangeInclusive[T]` (`a..=b`), `RangeFrom[T]` (`a..`), `RangeTo[T]` (`..b`), `RangeToInclusive[T]` (`..=b`), `RangeFull` (`..`).
- Bounded ranges (`Range[T]`, `RangeInclusive[T]`) support `for x in r`, `r.map(f) -> Vec[U]`, `r.filter(f) -> Vec[T]`, and `r.fold(init, f) -> A`.
- **Built-in iterators** (`VecIter[T]`, `ArrayIter[T, N]`, `BytesIter`, `StrIter`, `CharIndices`) expose:
  - `it.next(mut self) -> [#Next(Elem) | #Done]`
  - `it.map(f) -> Vec[U]`, `it.filter(f) -> Vec[Elem]`, `it.fold(init, f) -> A`
- **User-defined iterators:** Any type providing UFCS `fn iter(self) -> It` and/or `fn next(mut self) -> [#Next(T) | #Done]` works directly in `for` loops and gains `.map`, `.filter`, and `.fold`.

---

## 3. Compiler-Intrinsic `std::*` Modules & Concurrency

### 3.1 `std::io`

Pre-imported as `io`. Every function requires `effect fn` (effect tag `io`).

| Function | Signature | Notes |
| :--- | :--- | :--- |
| `println` | `effect fn println[T](value: T) -> Unit` | Formats any value via `Display`/universal `to_str` + newline to stdout. |
| `eprintln` | `effect fn eprintln[T](value: T) -> Unit` | Same, to stderr. |
| `print` / `stdout` | `effect fn print(text: Str) -> [#Ok(()) \| #IoError(Str)]` | Writes raw UTF-8 string to stdout without newline. |
| `eprint` / `stderr` | `effect fn eprint(text: Str) -> [#Ok(()) \| #IoError(Str)]` | Writes raw UTF-8 string to stderr without newline. |
| `read_line` / `stdin` | `effect fn read_line() -> [#Ok(Str) \| #IoError(Str)]` | Reads one line from stdin. |
| `env_get` | `effect fn env_get(name: Str) -> [#Ok(Str) \| #IoError(Str) \| #NotFound]` | Reads environment variable `name`. |
| `exit` | `effect fn exit(code: Int) -> Never` | Terminates process immediately (user exit codes `0..=99`). |

### 3.2 `std::collections`

Import via `use std::collections::{Vec, Map}` (also available directly in prelude).

#### `Vec[T]`
- **Constructors:** `Vec.new[T]() -> Vec[T]`, `Vec.with_capacity[T](capacity: usize) -> Vec[T]` (type argument optional when inferable).
- **Indexing & iteration:** `v[i: usize] -> T`, `v[i] = val` (on `mut v`), `for item in v { ... }` (CoW snapshot iteration).
- **Read methods:**
  - `v.len() -> usize`, `v.cap() -> usize`, `v.is_empty() -> Bool`
  - `v.get(index: usize) -> T?`
  - `v.try_get(index: usize) -> [#Ok(T) | #OutOfBounds]` (unambiguous for `Vec[U?]`)
  - `v.iter() -> VecIter[T]`
- **Mutation methods (`mut self`, in-place when `rc == 1`, CoW otherwise):**
  - `v.push(mut self, value: T) -> Unit`
  - `v.pop(mut self) -> [#Ok(T) | #Empty]`
  - `v.swap_remove(mut self, index: usize) -> [#Ok(T) | #OutOfBounds]`
  - `v.clear(mut self) -> Unit`
  - `v.shrink_to_fit(mut self) -> Unit`
- **Effect-polymorphic combinators:**
  - `v.map(f: effect<e> fn(T) -> U) -> Vec[U]`
  - `v.filter(f: effect<e> fn(T) -> Bool) -> Vec[T]`
  - `v.fold(init: A, f: effect<e> fn(A, T) -> A) -> A`

#### `Map[K, V]`
Requires `K` to support `Hashable` and `Eq`. Uses a per-process random SipHash seed (no `.iter()` — track keys in a `Vec` or store `Vec[(K, V)]` for deterministic iteration).
- **Constructor:** `Map.new[K, V]() -> Map[K, V]`
- **Indexing:** `m[k: K] -> V` (traps if absent), `m[k] = v` (on `mut m`)
- **Read methods:**
  - `m.len() -> usize`, `m.is_empty() -> Bool`
  - `m.contains_key(key: K) -> Bool`
  - `m.get(key: K) -> V?`
  - `m.try_get(key: K) -> [#Ok(V) | #Missing]`
- **Mutation methods (`mut self`):**
  - `m.insert(mut self, key: K, value: V) -> Unit`
  - `m.remove(mut self, key: K) -> [#Ok(V) | #Missing]`
  - `m.clear(mut self) -> Unit`

### 3.3 `std::mem`

Import via `use std::mem::{RawVal, Weak}`.

#### `RawVal[T]` (Single-Value Perceus Heap Box)
- `RawVal.alloc[T](value: T) -> RawVal[T]`
- `r.read() -> T`
- `r.write(mut self, value: T) -> Unit` (mutates in-place when thread-local `strong_rc == 1`, even with single-thread `Weak` observers; CoW-clones when aliased or shared across threads)
- `r.into_inner() -> T`
- `r.clone() -> RawVal[T]`

#### `Weak[T]` (Non-Owning Sidecar Weak Reference)
Allowed non-null targets `T`: `Str`, `Bytes`, `Vec[U]`, `Map[K, V]`, `RawVal[U]`, `Thread[Msg, Ret]`, and `dyn Interface`.
- `Weak.new[T](target: T) -> Weak[T]`
- `w.upgrade() -> T?` (bind once and check `!= null`)
- `w.is_alive() -> Bool` (advisory only; do not guard `upgrade()` with `is_alive()`)

### 3.4 `std::ffi`

Import via `use std::ffi::RawPtr`.

- `RawPtr[T]` — opaque non-RC machine pointer for `extern "C"` / `extern "rust"` handles. Valid `T` targets are any named nominal type (`type` / `opaque type`) or primitive scalar (`Unit`, `Bool`, `Char`, integers, floats).
- `RawPtr[T]?` uses the `0x0` null-pointer niche and represents nullable C pointers (`T*`).
- Safe Blowfish code cannot dereference or perform arithmetic on `RawPtr[T]`; it can only pass/return it across FFI boundaries (and format/hash/compare it).

### 3.5 `std::meta` (Metadata Introspection & Compile-Time Structural Reflection)

Import via `use std::meta`. All functions are **pure** and expanded at compile time / `.rodata`.

#### `Meta` Record
```blowfish
Meta = {
    name: Str,          // short name: "User", "parse", "value"
    module: Str,        // defining module: "app::models"
    type_name: Str,     // canonical type spelling
    kind: [#Alias | #Field | #Fn | #Interface | #Module | #OpaqueType | #Type],
    doc: Str?,          // `///` or `//!` doc text; null if undocumented or built with --strip-docs
}
```

#### Metadata Queries
- `meta.info[T]()` / `meta.info(expr)` → `Meta` (accepts type/alias/interface in `[T]`, or value/function/`Interface.method` in `(expr)`; resolves concrete runtime type through `dyn Interface`).
- `meta.name[T]()` / `meta.name(expr)` → `Str`
- `meta.type_name[T]()` / `meta.type_name(expr)` → `Str`
- `meta.doc[T]()` / `meta.doc(expr)` → `Str?`
- `meta.module_info()` → `Meta` (current module's `#Module` info and `//!` docs).
- `meta.field_info[T](field: Str)` → `Meta?` (`#Field` info for transparent records and same-module opaques; `null` for foreign opaques or missing fields).

#### Compile-Time Structural Reflection (Monomorphized; Unaffected by `--strip-docs`)
Visitors must name pure, non-closure, non-associated functions declared in the same module (with non-`mut` parameters). Fallible `try_*` forms require the enclosing function to return a closed `[#Ok(V) | #Err...]` variant and propagate errors like `?`.

**Shape Queries & Static Field Read:**
- `meta.kind[T]() -> Str` — `"record"`, `"variant"`, `"newtype"`, `"opaque"`, `"tuple"`, `"array"`, `"vec"`, `"map"`, `"weak"`, `"nullable"`, `"bytes"`, `"str"`, `"unit"`, `"bool"`, `"char"`, integer/float width name (`"i8"`..`"usize"`, `"f32"`, `"f64"`), or `"other"`.
- `meta.arity[T]() -> usize` — field count (transparent record), element count (tuple / `[T; N]`), or arm count (transparent variant).
- `meta.field_count[T]() -> usize` — field count of a transparent record.
- `meta.field_names[T]() -> Vec[Str]` — canonical field names of a transparent record.
- `meta.tag_names[T]() -> Vec[Str]` — canonical tag names (without `#`) of a transparent variant.
- `meta.field[F](record, "literal_field_name") -> F` — statically reads a named field of type `F` from a transparent record.

**Type-Shape Dispatch:**
- `meta.dispatch[T](input, { key: handler, ... }) -> CallerRet`
- `meta.dispatch[T, R](input, { key: handler, ... }) -> R` (explicit return type; required inside closures)
- Dispatch table keys:
  - Interface overrides (mutually exclusive; must name a local interface with one pure conversion method):
    - `via`: calls the matching interface impl and returns its value directly.
    - `lift`: calls the matching interface impl and wraps the result in `#Ok(...)`.
  - Fallback: `otherwise`.
  - Shape cases: `record`, `variant`, `newtype`, `opaque`, `tuple`, `array` (handler takes `[E, const N: usize]`), `empty_array` (matches `[T; 0]` before `array`), `vec`, `nullable`, `map`, `weak`, `bool`, `char`, `str`, `bytes`, `unit`, `f32`, `f64`, `i8`, `i16`, `i32`, `i64`, `i128`, `isize`, `u8`, `u16`, `u32`, `u64`, `u128`, `usize`, `other`.

**Structural Traversal & Construction:**

| Operation | Signature | Visitor Signature |
| :--- | :--- | :--- |
| `map_fields` / `try_map_fields` | `meta.map_fields[R](record, visitor) -> Vec[R]` | `fn[F](name: Str, index: usize, value: F) -> R` (or `Result[R]`) |
| `fold_fields` / `try_fold_fields` | `meta.fold_fields[Acc](record, seed: Acc, visitor) -> Acc` | `fn[F](acc: Acc, name: Str, index: usize, value: F) -> Acc` (or `Result[Acc]`) |
| `build_fields` / `try_build_fields` | `meta.build_fields[T](source, visitor) -> T` | `fn[F](source: In, name: Str, index: usize, optional: Bool) -> F` (or `Result[F]`) |
| `map_tuple` / `try_map_tuple` | `meta.map_tuple[R](tuple, visitor) -> Vec[R]` | `fn[E](index: usize, value: E) -> R` (or `Result[R]`) |
| `build_tuple` / `try_build_tuple` | `meta.build_tuple[T](source, visitor) -> T` | `fn[E](source: In, index: usize) -> E` (or `Result[E]`); also constructs `[U; 0]` |
| `visit_variant` | `meta.visit_variant[R](val, visitor) -> R` | `fn[P](tag: Str, payload: P) -> R` (`()` for 0-arg, `U` for 1-arg, tuple for 2+) |
| `build_variant` / `try_build_variant` | `meta.build_variant[T](source, tag: Str, visitor, unknown) -> T` | `visitor: fn[P](source: In) -> P`, `unknown: fn(source: In) -> T` (or `Result[...]`) |
| `visit_inner` | `meta.visit_inner[R](newtype_val, visitor) -> R` | `fn[Inner](inner: Inner) -> R` |
| `build_inner` / `try_build_inner` | `meta.build_inner[T](source, visitor) -> T` | `fn[Inner](source: In) -> Inner` (or `Result[Inner]`) |

### 3.6 `std::testing`

Pre-imported as `testing`. Used inside `*_test.bf` files with zero-argument `test_*` functions.

**`RcStats` fields (all `usize`):** `allocs`, `frees`, `live_bytes`, `fbip_reuses`, `sidecars_alloc`, `sidecars_freed`.

| Function | Signature | Description |
| :--- | :--- | :--- |
| `assert` | `testing.assert(cond: Bool) -> [#Ok(()) \| #Fail(Str)]` | Fails with default message if `cond` is `false`. |
| `assert` | `testing.assert(cond: Bool, msg: Str) -> [#Ok(()) \| #Fail(Str)]` | Fails with `msg` if `cond` is `false`. |
| `assert_eq` | `testing.assert_eq(actual: T, expected: T) -> [#Ok(()) \| #Fail(Str)]` | Fails with formatted actual/expected if `actual != expected`. |
| `assert_ne` | `testing.assert_ne(actual: T, expected: T) -> [#Ok(()) \| #Fail(Str)]` | Fails if `actual == expected`. |
| `fail` | `testing.fail(msg: Str) -> [#Ok(()) \| #Fail(Str)]` | Returns `#Fail(msg)`. |
| `rc_stats` | `testing.rc_stats(fn() { ... }) -> RcStats` | Measures heap allocations, frees, FBIP reuses, and sidecars inside the block (compiler-recognized; may mutate outer locals; accepts `effect fn()` inside an `effect fn`). |
| `assert_no_leaks` | `testing.assert_no_leaks(fn() { ... }) -> [#Ok(()) \| #Fail(Str)]` | Fails if allocations inside the block leak live bytes or sidecars. |
| `expect_exit` | `testing.expect_exit(code: i32, effect fn() { ... }) -> [#Ok(()) \| #Fail(Str)]` | Runs the thunk in an isolated subprocess and asserts it exits with `code` (e.g. `101` for traps). |

### 3.7 `std::proc`

Import via `use std::proc`. All operations carry effect `proc`.

- `proc.spawn(cmd: Str) -> [#Ok(ChildProcess) | #IoError(Str) | #NotFound]`
- `proc.spawn(cmd: Str, args: Vec[Str]) -> [#Ok(ChildProcess) | #IoError(Str) | #NotFound]`

**`ChildProcess` handle methods (effect `proc`):**
- `child.wait() -> [#Ok(Int) | #IoError(Str) | #Closed]` (returns exit status as `Int`)
- `child.kill() -> [#Ok(()) | #IoError(Str) | #Closed]`
- `child.close() -> [#Ok(()) | #IoError(Str) | #Closed]`

### 3.8 Concurrency (`spawn`, `try_spawn`, `Thread`, `Inbox`, `Reply`)

All concurrency expressions and handle methods require `effect fn` (effect tag `conc`).

**Spawning:**
- `spawn { body } -> Thread[Never, Ret]` — fork-join worker without a mailbox.
- `spawn(inbox) { body } -> Thread[Msg, Ret]` — bounded mailbox worker (default capacity `64`).
- `spawn(inbox, cap: n) { body } -> Thread[Msg, Ret]` — bounded mailbox worker with capacity `n: usize` (`cap == 0` traps).
- `try_spawn ... -> [#Ok(Thread[Msg, Ret]) | #SpawnFailed(Str)]` — fallible form (`cap == 0` returns `#SpawnFailed`).

**`Thread[Msg, Ret]` methods:**
(`send`, `try_send`, `ask`, `ask_timeout` are compile errors `E_NO_MAILBOX` when `Msg == Never`.)
- `t.send(msg: Msg) -> [#Ok(()) | #Closed]`
- `t.try_send(msg: Msg) -> [#Ok(()) | #Closed | #Full]`
- `t.ask(make_msg: effect<e> fn(Reply[R]) -> Msg) -> [#Ok(R) | #Closed | #NoReply]`
- `t.ask_timeout(timeout_ms: u64, make_msg: effect<e> fn(Reply[R]) -> Msg) -> [#Ok(R) | #Closed | #NoReply | #Timeout]`
- `t.close() -> Unit` (call before `join()` for workers looping until `#Closed`)
- `t.join() -> Ret` (traps with `AlreadyJoinedError` if joined twice, or `DeadlockError` on self-join)
- `t.try_join() -> [#Ok(Ret) | #AlreadyJoined]`

**`Inbox[Msg]` methods (thread-confined; cannot be captured by closures or nested workers):**
- `inbox.recv() -> [#Msg(Msg) | #Closed]`
- `inbox.try_recv() -> [#Msg(Msg) | #Closed | #Empty]`
- `inbox.recv_timeout(timeout_ms: u64) -> [#Msg(Msg) | #Closed | #Timeout]`

**`Reply[R]` methods (one-shot, shareable across threads):**
- `reply.send(value: R) -> [#Ok(()) | #AlreadyReplied | #CallerGone]`

---

## 4. Embedded Blowfish Standard Library Modules (`stdlib/*.bf`)

### 4.1 `std::fs`

Source: [stdlib/fs.bf](./stdlib/fs.bf). All functions and `File` methods carry effect `fs`.

| Function | Signature |
| :--- | :--- |
| `open` | `pub effect fn open(path: Str) -> [#Ok(File) \| #IoError(Str) \| #NotFound]` |
| `create` | `pub effect fn create(path: Str) -> [#Ok(File) \| #IoError(Str)]` |
| `read_text` | `pub effect fn read_text(path: Str) -> [#Ok(Str) \| #IoError(Str) \| #NotFound]` |
| `read` / `read_bytes` | `pub effect fn read(path: Str) -> [#Ok(Bytes) \| #IoError(Str) \| #NotFound]` |
| `write_text` | `pub effect fn write_text(path: Str, text: Str) -> [#Ok(()) \| #IoError(Str)]` |
| `write` / `write_bytes` | `pub effect fn write(path: Str, bytes: Bytes) -> [#Ok(()) \| #IoError(Str)]` |
| `append` / `append_text` | `pub effect fn append(path: Str, text: Str) -> [#Ok(()) \| #IoError(Str)]` |
| `rename` | `pub effect fn rename(from: Str, to: Str) -> [#Ok(()) \| #IoError(Str) \| #NotFound]` |
| `delete` / `remove` | `pub effect fn delete(path: Str) -> [#Ok(()) \| #IoError(Str) \| #NotFound]` |
| `list` / `read_dir` | `pub effect fn list(path: Str) -> [#Ok(Vec[Str]) \| #IoError(Str) \| #NotFound]` |
| `mkdir` / `create_dir` | `pub effect fn mkdir(path: Str) -> [#Ok(()) \| #IoError(Str)]` |
| `stat` | `pub effect fn stat(path: Str) -> [#Ok(u64) \| #IoError(Str) \| #NotFound]` (file size in bytes) |
| `exists` | `pub effect fn exists(path: Str) -> Bool` |

**`File` handle methods (effect `fs`):**
- `f.read(count: usize) -> [#Ok(Bytes) | #IoError(Str) | #Timeout | #Closed]`
- `f.write(bytes: Bytes) -> [#Ok(()) | #IoError(Str) | #Timeout | #Closed]`
- `f.close() -> [#Ok(()) | #IoError(Str) | #Closed]`

### 4.2 `std::net`

Source: [stdlib/net.bf](./stdlib/net.bf). Effectful functions and socket methods carry effect `net`.

- **Pure helper:**
  - `pub fn is_ipv6(address: Str) -> Bool`
- **Functions (effect `net`):**
  - `pub effect fn dns(host: Str) -> [#Ok(Vec[Str]) | #IoError(Str)]` (alias: `resolve`)
  - `pub effect fn connect(addr: Str) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout]` (alias: `tcp_connect`)
  - `pub effect fn connect_tls(addr: Str, timeout_ms: u64, ca: Bytes) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout]` (empty `ca` uses default roots; PEM bundle replaces them; HTTP/1.1 ALPN)
  - `pub effect fn accept_tls(listener: TcpListener, chain: Bytes, key: Bytes) -> [#Ok(TcpStream) | #IoError(Str) | #Timeout | #Closed]` (leaf-first PEM certificate chain + unencrypted PEM private key; HTTP/1.1 ALPN; 5000 ms default I/O timeout)
  - `pub effect fn bind(addr: Str) -> [#Ok(TcpListener) | #IoError(Str)]` (alias: `tcp_bind`)
  - `pub effect fn udp_bind(addr: Str) -> [#Ok(UdpSocket) | #IoError(Str)]`
  - `pub effect fn send_to(sock: UdpSocket, addr: Str, data: Bytes) -> [#Ok(usize) | #IoError(Str) | #Timeout | #Closed]`
- **`TcpStream` methods (effect `net`):**
  - `s.read(count: usize) -> [#Ok(Bytes) | #IoError(Str) | #Timeout | #Closed]`
  - `s.write(bytes: Bytes) -> [#Ok(()) | #IoError(Str) | #Timeout | #Closed]`
  - `s.set_read_timeout(ms: u64) -> [#Ok(()) | #IoError(Str) | #Closed]`
  - `s.local_addr() -> [#Ok(Str) | #IoError(Str) | #Closed]`
  - `s.close() -> [#Ok(()) | #IoError(Str) | #Closed]`
- **`TcpListener` methods (effect `net`):**
  - `l.accept() -> [#Ok(TcpStream) | #IoError(Str) | #Timeout | #Closed]`
  - `l.local_addr() -> [#Ok(Str) | #IoError(Str) | #Closed]`
  - `l.close() -> [#Ok(()) | #IoError(Str) | #Closed]`
- **`UdpSocket` methods (effect `net`):**
  - `u.send_to(addr: Str, data: Bytes) -> [#Ok(usize) | #IoError(Str) | #Timeout | #Closed]`
  - `u.recv_from(count: usize) -> [#Ok(Bytes) | #IoError(Str) | #Timeout | #Closed]` (alias: `recv`)
  - `u.set_read_timeout(ms: u64) -> [#Ok(()) | #IoError(Str) | #Closed]`
  - `u.local_addr() -> [#Ok(Str) | #IoError(Str) | #Closed]`
  - `u.close() -> [#Ok(()) | #IoError(Str) | #Closed]`

### 4.3 `std::http`

Source: [stdlib/http.bf](./stdlib/http.bf). HTTP/1.1 client and server (plain TCP and TLS).

**Types & Aliases:**
```blowfish
pub alias Headers = Vec[(Str, Str)]
pub alias Result[T] = [#Ok(T) | #HttpError(Str) | #IoError(Str) | #Closed | #Timeout]
pub type Url = { secure: Bool, authority: Str, address: Str, target: Str }
pub type Request = { method: Str, target: Str, headers: Headers, body: Bytes }
pub type Response = { status: Int, headers: Headers, body: Bytes }
```

**Pure Functions:**
- `pub fn headers() -> Headers`
- `pub fn text(body: Bytes) -> [#Ok(Str) | #HttpError(Str)]`
- `pub fn header(fields: Headers, name: Str) -> Str?` (ASCII case-insensitive lookup)
- `pub fn parse_url(url: Str) -> [#Ok(Url) | #HttpError(Str)]`

**Effectful Functions (effect `net`):**
- `pub effect fn read_request(sock: TcpStream) -> Result[Request]`
- `pub effect fn read_response(sock: TcpStream, method: Str) -> Result[Response]`
- `pub effect fn respond(sock: TcpStream, req: Request, status: Int, fields: Headers, body: Bytes) -> Result[()]`
- `pub effect fn accept_tls(listener: TcpListener, chain: Bytes, key: Bytes) -> Result[TcpStream]`
- `pub effect fn request_timeout(method: Str, url: Str, fields: Headers, body: Bytes, timeout_ms: u64) -> Result[Response]`
- `pub effect fn request_with_ca(method: Str, url: Str, fields: Headers, body: Bytes, ca: Bytes) -> Result[Response]`
- `pub effect fn request(method: Str, url: Str, fields: Headers, body: Bytes) -> Result[Response]` (5000 ms default per-read timeout)
- Convenience verbs:
  - `pub effect fn get(url: Str) -> Result[Response]`
  - `pub effect fn head(url: Str) -> Result[Response]`
  - `pub effect fn options(url: Str) -> Result[Response]`
  - `pub effect fn delete(url: Str) -> Result[Response]`
  - `pub effect fn post(url: Str, content_type: Str, body: Bytes) -> Result[Response]`
  - `pub effect fn put(url: Str, content_type: Str, body: Bytes) -> Result[Response]`
  - `pub effect fn patch(url: Str, content_type: Str, body: Bytes) -> Result[Response]`

### 4.4 `std::time`

Source: [stdlib/time.bf](./stdlib/time.bf).

- `pub effect fn now() -> u64` / `now_ms() -> u64` (`effect<time>`; milliseconds since Unix epoch)
- `pub effect fn monotonic() -> u64` / `monotonic_ms() -> u64` (`effect<time>`; monotonic milliseconds)
- `pub effect fn sleep(ms: u64) -> Unit` / `sleep_ms(ms: u64) -> Unit` (`effect<time>`)
- `pub fn elapsed_ms(start_ms: u64, end_ms: u64) -> u64` (**pure**; saturating `end_ms - start_ms`)

### 4.5 `std::rand`

Source: [stdlib/rand.bf](./stdlib/rand.bf). All functions carry effect `rand`.

- `pub effect fn u64() -> u64`
- `pub effect fn fill(count: usize) -> [#Ok(Bytes) | #IoError(Str)]` (alias: `bytes`)
- `pub effect fn bool() -> Bool`
- `pub effect fn range(lo: u64, hi: u64) -> u64` (uniform in `[lo, hi)`, or `lo` if `hi <= lo`)

### 4.6 `std::math`

Source: [stdlib/math.bf](./stdlib/math.bf). All items are **pure**.

- **Constants:**
  - `pub const PI: f64 = 3.141592653589793`
  - `pub const TAU: f64 = 6.283185307179586`
  - `pub const E: f64 = 2.718281828459045`
  - `pub const SQRT2: f64 = 1.4142135623730951`
  - `pub const LN2: f64 = 0.6931471805599453`
- **Functions:**
  - `pub fn abs(x: Int) -> Int`
  - `pub fn abs_f64(x: f64) -> f64`
  - `pub fn min(a: Int, b: Int) -> Int`
  - `pub fn max(a: Int, b: Int) -> Int`
  - `pub fn clamp(x: Int, lo: Int, hi: Int) -> Int`
  - `pub fn min_f64(a: f64, b: f64) -> f64`
  - `pub fn max_f64(a: f64, b: f64) -> f64`
  - `pub fn clamp_f64(x: f64, lo: f64, hi: f64) -> f64`
  - `pub fn sign(x: Int) -> Int` (`-1`, `0`, or `1`)
  - `pub fn gcd(a: Int, b: Int) -> Int`
  - `pub fn lcm(a: Int, b: Int) -> Int`
  - `pub fn pow(base: Int, exp: u32) -> Int`
  - `pub fn is_even(x: Int) -> Bool`
  - `pub fn is_odd(x: Int) -> Bool`

### 4.7 `std::ascii`

Source: [stdlib/ascii.bf](./stdlib/ascii.bf). All functions are **pure**.

- `pub fn lower(c: u8) -> u8`
- `pub fn is_digit(c: u8) -> Bool`
- `pub fn is_hex_digit(c: u8) -> Bool`
- `pub fn is_letter(c: u8) -> Bool`
- `pub fn equal_ignore_case(left: Str, right: Str) -> Bool`
- `pub fn find_byte(data: Bytes, start: usize, byte: u8) -> usize` (returns `data.len()` if absent)
- `pub fn parse_uint(data: Bytes, base: usize, limit: usize) -> usize?` (base `2..=36`; returns `null` on invalid digits or exceeding `limit`)

### 4.8 `std::str`

Source: [stdlib/str.bf](./stdlib/str.bf). All items are **pure**. Character indexes and widths count Unicode scalars (`Char`).

**Interface:**
```blowfish
pub interface Pattern {
    fn pattern_text(self) -> Str
}
// Built-in impls for `Str` and `Char`.
```

**Functions:**
- `pub fn repeat(text: Str, n: usize) -> Str`
- `pub fn join(parts: Vec[Str], sep: Str) -> Str`
- `pub fn starts_with(text: Str, prefix: Str) -> Bool`
- `pub fn ends_with(text: Str, suffix: Str) -> Bool`
- `pub fn find[P: Pattern](text: Str, pattern: P) -> usize?`
- `pub fn rfind[P: Pattern](text: Str, pattern: P) -> usize?`
- `pub fn contains(text: Str, needle: Str) -> Bool`
- `pub fn matches[P: Pattern](text: Str, pattern: P) -> Vec[Str]`
- `pub fn split[P: Pattern](text: Str, separator: P) -> Vec[Str]`
- `pub fn rsplit[P: Pattern](text: Str, separator: P) -> Vec[Str]`
- `pub fn split_once[P: Pattern](text: Str, separator: P) -> (Str, Str)?`
- `pub fn replacen[P: Pattern](text: Str, pattern: P, replacement: Str, limit: usize) -> Str`
- `pub fn replace[P: Pattern](text: Str, pattern: P, replacement: Str) -> Str`
- `pub fn strip_prefix[P: Pattern](text: Str, pattern: P) -> Str?`
- `pub fn strip_suffix[P: Pattern](text: Str, pattern: P) -> Str?`
- `pub fn substring(text: Str, start: usize, end: usize) -> [#Ok(Str) | #OutOfBounds]`
- `pub fn split_whitespace(text: Str) -> Vec[Str]`
- `pub fn trim_start(text: Str) -> Str`
- `pub fn trim_end(text: Str) -> Str`
- `pub fn trim(text: Str) -> Str`
- `pub fn is_blank(text: Str) -> Bool`
- `pub fn lines(text: Str) -> Vec[Str]`
- `pub fn pad_left(text: Str, width: usize, pad: Str) -> Str`
- `pub fn pad_right(text: Str, width: usize, pad: Str) -> Str`

### 4.9 `std::path`

Source: [stdlib/path.bf](./stdlib/path.bf). All functions are **pure** (handles both `/` and `\` separators).

- `pub fn is_absolute(path: Str) -> Bool`
- `pub fn join(base: Str, child: Str) -> Str`
- `pub fn file_name(path: Str) -> Str?`
- `pub fn parent(path: Str) -> Str?`
- `pub fn extension(path: Str) -> Str?`
- `pub fn stem(path: Str) -> Str?`
- `pub fn has_extension(path: Str, ext: Str) -> Bool`

### 4.10 `std::iter`

Source: [stdlib/iter.bf](./stdlib/iter.bf). All functions are **pure**.

- `pub fn sum(items: Vec[Int]) -> Int`
- `pub fn product(items: Vec[Int]) -> Int`
- `pub fn any[T](items: Vec[T], pred: fn(T) -> Bool) -> Bool`
- `pub fn all[T](items: Vec[T], pred: fn(T) -> Bool) -> Bool`
- `pub fn count[T](items: Vec[T], pred: fn(T) -> Bool) -> usize`
- `pub fn find[T](items: Vec[T], pred: fn(T) -> Bool) -> T?`
- `pub fn contains[T](items: Vec[T], target: T) -> Bool`
- `pub fn reverse[T](items: Vec[T]) -> Vec[T]`

### 4.11 `std::json`

Source: [stdlib/json.bf](./stdlib/json.bf). All items are **pure**. Implements RFC 8259 parsing (max nesting depth `128`), deterministic serialization (objects preserve ordered `Vec[(Str, Json)]` entries), value helpers, and compile-time structural codecs built on `std::meta`.

**Types, Aliases & Override Interfaces:**
```blowfish
pub type Json = [
    #Null
    | #Bool(Bool)
    | #Int(Int)
    | #Float(f64)
    | #Str(Str)
    | #Array(Vec[Json])
    | #Object(Vec[(Str, Json)])
]

pub alias CodecResult[T] = [#Ok(T) | #JsonError(Str)]
pub alias ParseResult = [#Ok(Json) | #JsonError(Str)]

pub interface ToJson {
    fn to_json(self) -> Json
}

pub interface FromJson {
    fn from_json(val: Json) -> [#Ok(Self) | #JsonError(Str)]
}
// Built-in impls of `ToJson` and `FromJson` exist for `Json`.
```

**Constructors:**
- `null_val() -> Json`, `bool_val(b: Bool) -> Json`, `int_val(n: Int) -> Json`, `float_val(x: f64) -> Json`, `str_val(s: Str) -> Json`
- `array_val(items: Vec[Json]) -> Json`, `object_val(entries: Vec[(Str, Json)]) -> Json`
- `empty_array() -> Json`, `empty_object() -> Json`

**Accessors & Mutators:**
- `is_null(val: Json) -> Bool`
- `as_bool(val: Json) -> Bool?`, `as_int(val: Json) -> Int?`, `as_float(val: Json) -> f64?` (also converts `#Int` via `trunc_to_f64`), `as_str(val: Json) -> Str?`, `as_array(val: Json) -> Vec[Json]?`, `as_object(val: Json) -> Vec[(Str, Json)]?`
- `get(val: Json, key: Str) -> Json?`, `get_index(val: Json, index: usize) -> Json?`
- `len(val: Json) -> usize`, `keys(val: Json) -> Vec[Str]`, `has_key(val: Json, key: Str) -> Bool`
- `set(mut obj: Json, key: Str, value: Json) -> Bool` (FBIP in-place when unique; returns `false` if not an object)
- `push(mut arr: Json, value: Json) -> Bool` (FBIP in-place when unique; returns `false` if not an array)

**Parsing & Serialization:**
- `parse(input: Str) -> ParseResult`
- `parse_bytes(src: Bytes) -> ParseResult`
- `stringify(val: Json) -> Str` (non-finite floats serialize as `null`)
- `stringify_pretty(val: Json, indent: usize) -> Str` (`indent == 0` matches `stringify`)

**Typed Structural Codecs:**
Automatically converts primitives, `Unit` (`null`), `Bytes` (`[u8]` array), `T?`, `Vec[T]`, `[T; N]`, tuples, structural & non-opaque nominal records (missing `T?` defaults to `null`; unknown keys ignored), newtypes, externally tagged variants/ADTs (`{"Tag": payload}`, `{"UnitTag": null}`), and `Json` itself. Honors `ToJson` / `FromJson` on nominal and `opaque` types.

| Function | Signature | Notes |
| :--- | :--- | :--- |
| `to_value` | `pub fn to_value[T](value: T) -> CodecResult[Json]` | Fallible conversion to `Json` (rejects non-finite floats and integer overflow beyond `i64`). |
| `from_value` | `pub fn from_value[T](value: Json) -> CodecResult[T]` | Fallible conversion from `Json` with field/index error paths. |
| `try_encode` | `pub fn try_encode[T](value: T) -> CodecResult[Str]` | Fallible compact JSON serialization. |
| `decode` | `pub fn decode[T](text: Str) -> CodecResult[T]` | Parse `Str` and decode into `T`. |
| `decode_bytes` | `pub fn decode_bytes[T](src: Bytes) -> CodecResult[T]` | Parse UTF-8 `Bytes` and decode into `T`. |
| `to_json` | `pub fn to_json[T](value: T) -> Json` | Panics on `#JsonError`; use `to_value` for recoverable errors. |
| `from_json` | `pub fn from_json[T](value: Json) -> CodecResult[T]` | Alias for `from_value[T]`. |
| `encode` | `pub fn encode[T](value: T) -> Str` | Compact serialization; panics on `#JsonError`. |
| `encode_pretty` | `pub fn encode_pretty[T](value: T, indent: usize) -> Str` | Indented serialization; panics on `#JsonError`. |
