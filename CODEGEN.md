# Coding in Blowfish

These are the rules and conventions for generating Blowfish (`.bf`) code directly, grounded in the Blowfish Programmer's Manual (`docs-template/`) and standard library (`stdlib/`). All rules in `AGENTS.md` apply alongside this guide.

# Overriding rules

1. Prefer UFCS over plain methods.
2. Implement with Nominal Types + Interfaces.
3. Assume single threaded if not stated explicitly.

---

## 1. Syntax and Grammar Essentials

- **Keyword boolean operators only:** Use `and`, `or`, and `not`. Never emit `&&`, `||`, or `!`.
- **No chained comparisons:** Write `low <= x and x < high`, never `low <= x < high`.
- **Explicit logical grouping:** Parenthesize mixed `and` / `or` expressions, e.g. `(online and ready) or retry`. Both operators short-circuit.
- **Newlines terminate statements (ASI):** Do not put `(` on a new line after an expression, and do not split `return` or `break` from their value across a newline. Omit trailing semicolons in multi-line code.
- **No numeric literal suffixes:** Never write `0u8`, `1i32`, or `3.0f32`. Let context infer the type or annotate the binding (`let b: u8 = 0`, `let x: f32 = 3.0`).
- **String interpolation and byte literals:**
  - Double-quoted strings `"..."` always interpolate `{expr}`. Escape a literal opening brace as `\{` (`"\{ \"ok\": true }"`), and leave `}` unescaped.
  - Byte literals `b"..."` do **not** interpolate `{` and support `\xNN` escapes. Prefer `b"..."` for binary headers, ASCII tables, and raw protocol/JSON test payloads.
- **Closures use `fn`:** Write `fn(x) { x + 1 }` for pure closures and `effect fn(x) { ... }` for effectful closures. Never emit Rust-style `|x| ...` lambdas.
- **Square brackets for generics, angle brackets for effects:** Type arguments use `[T]`, `[K, V]`, `[const N: usize]`, `[u8; 3]`. Angle brackets appear only in explicit effect capability lists (`effect<io>`).
- **Expression-oriented control flow:** `if`/`else`, `match`, and `loop { ... break value }` return values. Prefer `match` over long `if / else if` chains for readability, flat ASTs, and exhaustiveness checking.
- **Module paths vs member access:** Use `::` in imports and qualified paths (`use std::math::{TAU, gcd}`, `std::math::gcd(12, 8)`). Use `.` on an imported module (`math.gcd(12, 8)`) or value (`items.push(4)`).

---

## 2. Types, Numbers, and Conversions

- **Default numeric types:** Unannotated integer literals default to `Int` (`i64`). Collection lengths, capacities, and indexes are `usize`.
- **Lossless widening only:** Blowfish implicitly widens only when no information can be lost (`u16 + i16 -> i32`, `f32 -> f64`, `i32 -> f64`). `Int` (`i64`) does **not** implicitly widen to `f64`.
- **Explicit narrowing and lossy casts:**
  - Prefer checked conversions (`.try_to_u8()`, `.try_to_i32()`, `.try_to_usize()`, etc., returning `[#Ok(T) | #Overflow]`) at API and input boundaries.
  - Use truncating/lossy conversions (`.trunc_to_u8()`, `.trunc_to_f64()`, etc.) only when wrap/truncation or precision loss is intentional.
- **`Str` vs `Bytes`:**
  - Use `Str` when data must be valid UTF-8. Remember `s.len()` is the UTF-8 **byte** length, not the character count (`Char` is one Unicode scalar).
  - Use `Bytes` for files, sockets, and arbitrary binary/protocol payloads. Decode explicitly via `Str.from_utf8(bytes)?` and view a string's UTF-8 bytes via `Bytes.from(text)`.
  - Convert a `Bytes` view to a fixed array with `view.try_to_array[N]()?` (`#LengthMismatch` on mismatch), and convert back with `arr.to[Bytes]()` or `Bytes.from(arr)`.

---

## 3. Immutability, `mut`, Perceus RC, and FBIP Performance

- **Immutable by default:** Use `let` everywhere unless mutation is required. Opt into local state with `let mut x = ...`.
- **Explicit in-out `mut` parameters:** Both the signature and call site must mark mutable parameters (`fn add(mut total: Int, v: Int)` called as `add(mut total, 4)`). Never pass overlapping mutable locations to the same call. Method receivers (`items.push(4)`) do not repeat `mut` at the call site.
- **Value vs heap representation (32-byte threshold):** Records, tuples, and fixed arrays `<= 32` bytes are stored inline by value. Larger aggregates (`> 32` bytes) and recursive ADTs are Perceus-boxed on the heap.
- **Write FBIP-friendly code (Functional But In-Place):**
  - Heap collections and boxed records use Copy-on-Write (CoW). Mutation updates in place when `rc == 1`, and copies only when another alias/snapshot is still alive.
  - Drop or finish reading snapshots before mutating a collection or record in hot paths so Perceus can drop last uses and reuse memory in place.
- **Preallocate buffers and collections:** Use `Vec.with_capacity[T](n)` and `Bytes.with_capacity(n)` when the size is known or estimable.
- **Build large strings with `Bytes`:** Avoid `O(N^2)` string concatenation loops (`s = s + chunk`). Accumulate bytes in `let mut out = Bytes.with_capacity(n)` via `push`/`append`, then decode once with `Str.from_utf8(out)`.
- **Compact retained slices:** `Bytes.slice(...)` shares the backing buffer. Call `.compact()` before storing a small slice in a long-lived map, vector, or record so it does not pin a large parent buffer.
- **Weak references (`std::mem::Weak`):** Always upgrade once and check the result:
  ```blowfish
  let strong = weak_ref.upgrade()
  if strong != null {
      // use narrowed strong
  }
  ```
  Never call `is_alive()` to guard a subsequent `upgrade()`.
- **Hot-loop performance patterns:** Prefer exact integer arithmetic over floats when parsing/aggregating decimal values (e.g., tenths of a degree), isolate mutable state per worker thread, and verify zero unexpected copies with `testing.rc_stats` or `bf dump perceus`.

---

## 4. Data Modeling: Records, Rows, Variants, and Nullability

### Choosing the right type construct

| Need | Construct | Notes |
| --- | --- | --- |
| Readable synonym or shared structural error set | `alias Tenths = Int` | Transparent; does not prevent mixing units. Can carry its own `///` doc comment. |
| Distinct domain type or wrapper | `type StationId = Int` / `type Reading = { ... }` | Nominal. Construct with `StationId(7)` / `Reading { ... }`; unwrap scalar with `.inner()`. |
| Module-enforced invariant / hidden layout | `pub opaque type Station = { ... }` | External callers can name/pass it, but cannot construct it or read fields directly. |
| Structural read over any record with fields | `fn caption(x: { name: Str, ..r }) -> Str` | Row polymorphism; monomorphized per concrete layout. Use lacks constraints (`r \ {field}`) when extending rows. |
| Closed or recursive sum type (ADT) | `pub type Json = [#Null \| #Bool(Bool) \| ...]` | Construct and match via the nominal wrapper `Json(#Null)`. |
| Recoverable errors / composable results | `[#Ok(T) \| #Empty \| #OutOfRange(Int)]` | Open structural variant rows compose cleanly with postfix `?`. |

- **Non-destructive record updates:** Use `{ ..original, field: new_val }` to derive a modified copy while keeping `original` intact. Use `let mut` + field assignment for in-place local updates.
- **Variant matching and narrowing:**
  - List all tags explicitly on domain variants; avoid catch-all `_` arms when future variants should force a compiler check.
  - Use variant narrowing when delegating remaining error tags:
    ```blowfish
    match result {
        #Ok(n) => "value {n}"
        other => handle_error(other)
    }
    ```
  - Use `if let #Ok(n) = result { ... }` when handling only one tag.
- **Nullability (`T?`) vs Tagged Variants:**
  - Use `T?` when every absence has the same meaning (e.g. an optional nickname). Use tagged variants when callers must distinguish reasons for failure or when `null` is itself a valid element (`Vec[Int?]`).
  - Distinguish `field: Str?` (required field whose value may be `null`) from `field?: Str` (field that may be omitted when constructing a record).
  - Narrow `T?` with `??` (fallback), `?.` (optional chaining), `if x != null { ... }`, or `if x == null { return ... }`.
  - **Smart-cast invalidation:** Reassigning a `mut` variable or passing it to a `mut` call invalidates flow-sensitive null narrowing. Bind an immutable local (`let v = x`) before mutating.
  - **Postfix `?` is ONLY for `#Ok(...)` variants, never `T?`:**
    ```blowfish
    // Valid: propagates non-#Ok tags on a variant result
    let value = Int.parse(raw)?
    // Valid: handles nullable Str?
    let name = station.nickname ?? station.name
    ```

---

## 5. Functions, Effects, Closures, Generics, and Interfaces

- **Pure by default:** Write `fn` for all pure logic (local `let mut` counters and buffers are still pure). Use `effect fn` only when performing I/O, filesystem, network, process, time, randomness, concurrency, FFI, or calling effectful callbacks.
- **Separate pure logic from effectful boundaries:** Keep parsers, formatters, math, and state transitions in pure `fn` functions and confine `effect fn` to thin entrypoints and I/O wrappers. This keeps code deterministic, easily testable, and reported as pure by `bf audit`.
- **Explicit capability sets when constraining APIs:** Use `effect<io> fn report(...)` when a function should be restricted to specific effect categories.
- **Type annotations and Hindley–Milner inference:**
  - Always write full parameter and return types on `pub` functions and non-trivial module boundaries.
  - Annotate empty collections (`Vec.with_capacity[Int](4)`, `Map.new[Str, Int]()`) and bare `null` bindings that lack surrounding constraints.
  - Omit redundant parameter/return types on closures passed to `.map`, `.filter`, `.fold` — bidirectional inference is fully statically type-safe. Annotate only when unconstrained or pinning a specific width (e.g. `let zero: Int = 0` when folding `Bytes`).
- **Closure captures are immutable snapshots:** Closures capture outer variables by value / CoW snapshot at creation time. Mutating an outer `mut` binding inside a closure is a compile error (`E_MUT_CLOSURE_CAPTURE`). Use `for`/`while` loops or pass and return updated state instead.
- **Generics and const generics:** Monomorphized per concrete `[T]` and `[const N: usize]` (`[Int; N]`). Avoid polymorphic recursion that constructs ever-larger type arguments.
- **Methods, UFCS, and Interfaces:**
  - Write associated constructors as `fn Reading.zero() -> Reading`.
  - Use free functions with UFCS (`r.shifted(3)` calls `shifted(r, 3)`) when one concrete type or operation is involved.
  - Use `interface` + `impl Interface for Type` when multiple types share behavior.
  - Prefer static dispatch (`fn describe[T: Label](x: T)`) by default; use `dyn Label` only when storing heterogeneous implementations in one container or crossing a runtime dispatch boundary (keep `dyn` method signatures fixed and object-safe).
  - Reserve panics/traps for broken internal invariants; return tagged variants for recoverable errors. Returning an unhandled error tag from `effect fn main()` prints it to stderr and exits with status 1.

---

## 6. Collections and Standard Library

- **Pick the right container:**
  - `[T; N]` for compile-time fixed sizes (`[0; 3]`).
  - `Vec[T]` for dynamic ordered sequences.
  - `Map[K, V]` for key-value lookup.
- **Safe element access:**
  - `items[i]` traps out of bounds or on a missing key.
  - `.get(i)` returns `T?` (`null` if missing).
  - `.try_get(i)` returns `[#Ok(T) | #OutOfBounds]` (for `Vec`) or `[#Ok(T) | #Missing]` (for `Map`) — required to distinguish missing entries from present `null` values in `Vec[T?]` / `Map[K, V?]`.
  - `vec.pop()` returns `#Empty` on an empty vector. Use `swap_remove(i)` only when order does not matter.
- **Deterministic ordering with maps:** `Map[K, V]` uses a per-process randomized hash seed and does not expose `.iter()`. When ordered or deterministic iteration is needed (e.g. JSON objects or reports), store entries in `Vec[(K, V)]` or maintain a companion key `Vec[K]`.
- **Custom iterables:** Provide `iter` to construct an iterator state and `next(mut self)` returning `#Next(value)` or `#Done`.
- **Standard library modules:**
  - Core/runtime modules: `std::io`, `std::proc`, `std::collections::{Vec, Map}`, `std::mem::{RawVal, Weak}`, `std::ffi::RawPtr`, `std::meta`, `std::testing`.
  - Blowfish-written stdlib (`stdlib/*.bf`): `std::fs`, `std::net`, `std::time`, `std::rand`, `std::math`, `std::str`, `std::path`, `std::iter`, `std::json`.
- **Rules when writing `stdlib/*.bf`:**
  - `std::__os::*` is strictly internal to `std::*` modules — never expose `__os` types or helpers in public APIs or call them from user code.
  - Keep pure stdlib modules (`math`, `str`, `path`, `iter`, `json`) strictly pure (`fn`, no effects).
  - Document every stdlib module (`//!`) and every `pub` function, type, field, and interface method (`///`).

---

## 7. Modules, Documentation Metadata, and Packages

- **File = Module:** `src/weather/station.bf` defines module `weather::station`.
- **Clean public surface:** Mark only intended exports `pub`. Re-export a library's public API from `src/lib.bf` using `pub use module::{...}`.
- **Documentation comments (`//!` and `///`):**
  - Use `//!` at the top of a file for module docs and `///` immediately before declarations, record fields, and interface methods. These are preserved in compiler metadata (`std::meta`) and IDE hover.
  - Use `//` or `/* ... */` for implementation-only comments (explain major decisions/algorithms; omit comments for obvious lines).
  - Never depend on doc strings for program logic or validation — builds with `--strip-docs` remove them.
- **Packages (`bundle.json` / `bundle.lock`):** Commit `bundle.json` and `bundle.lock` together, run builds/tests with `--locked`, and review dependency capability diffs with `bf audit <pkg> --locked --check baseline.json`.

---

## 8. Concurrency (Threads and Mailboxes)

- **Prefer message passing over shared mutable state:** Start workers with `spawn(inbox, cap: N) { ... }` (bounded mailbox) or `spawn { ... }`. Use `try_spawn { ... }` when OS thread creation failure should be recoverable.
- **Always bound mailboxes:** Choose an explicit `cap: N` to enforce backpressure. Use `send` (blocks when full) or `try_send` (`#Full`).
- **Close before joining:** For workers looping on `inbox.recv()` until `#Closed`, **always call `worker.close()` before `worker.join()`**. Joining first deadlocks. Join at most once (`try_join` returns `#AlreadyJoined`; a second `join()` traps).
- **Clean up before propagating errors:** When using `ask` / `ask_timeout(ms, fn(r) { #Req(val, r) })`, store the result, close and join the worker, and only then propagate `result?`:
  ```blowfish
  let res = server.ask_timeout(5000, fn(r) { #Double(21, r) })
  server.close()
  server.join()
  let value = res?
  ```
- **Handle mailbox failure tags explicitly:** Account for `#Closed`, `#Full`, `#Empty`, `#Timeout`, `#NoReply`, and `#CallerGone` where applicable.
- **Unique ownership for OS handles:** File/socket handles cannot be aliased across thread transfer (`E_ALIASED_HANDLE`). Keep I/O handles owned by a single thread and send immutable `Bytes` blocks to workers.

---

## 9. Native Interop (C ABI vs Rust Bridge)

- **Prefer direct C ABI (`extern "C"` + `repr(C)`)** for standalone, cargo-free native libraries and system APIs:
  - `repr(C)` records may contain only concrete, non-recursive C-compatible fields (integers, floats, `Bool`, `repr(C)` records, fixed arrays, `RawPtr[T]` / `RawPtr[T]?`). Never include RC-managed types (`Str`, `Bytes`, `Vec`, `Map`, closures, `dyn`).
  - Use `ref` for `const T*`, `mut` for `T*`, and `RawPtr[T]` / `RawPtr[T]?` for raw or nullable pointers.
  - All `extern "C"` declarations must be `effect fn`.
- **Use `extern "rust"`** only when interoperating with Rust crates or passing managed Blowfish types across a Rust bridge.

---

## 10. Testing, Leak Checks, and Verification

- **Naming & structure:** Put tests in `*_test.bf` files as zero-argument `fn test_*()` or `effect fn test_*()` functions returning `[#Ok(()) | #Fail(Str)]`. Propagate assertions with `?` and end with `#Ok(())`:
  ```blowfish
  use std::testing

  fn test_limits() {
      testing.assert(allowed(1))?
      testing.assert_eq(allowed(65536), false)?
      #Ok(())
  }
  ```
- **Always check for leaks:** Run `bf test <path> --check-leaks` (use `--filter <name>` for focused runs, `--nocapture` for debug output, and `--json` in automation).
- **Test traps in isolation:** Verify intentional panics/bounds traps with `testing.expect_exit(101, effect fn() { ... })?`.
- **Verify FBIP and IR on hot paths:** Use `testing.rc_stats` to assert zero unexpected allocations/copies, and inspect lowering with `bf dump hir`, `bf dump perceus`, and `bf dump clif`.
- **Stress-test edge cases:** Always cover empty inputs, exact min/max boundaries, multibyte UTF-8 splits, trailing delimiters/missing final newlines, duplicate/missing keys, full mailboxes, timeouts, and shutdown ordering.

---

## 11. Common Pitfalls Checklist

| Avoid (Wrong / Rust-ism) | Write Instead (Idiomatic Blowfish) |
| --- | --- |
| `a && b`, `a \|\| b`, `!flag` | `a and b`, `a or b`, `not flag` |
| `0 <= x < 10` | `0 <= x and x < 10` |
| `0u8`, `42i32`, `1.0f32` | `let b: u8 = 0`, `let n: i32 = 42`, `let f: f32 = 1.0` |
| `items.map(\|x\| x + 1)` | `items.map(fn(x) { x + 1 })` |
| `Vec<Int>`, `Map<Str, Int>` | `Vec[Int]`, `Map[Str, Int]` |
| `"{ \"a\": 1 }"` (unescaped `{`) | `"\{ \"a\": 1 }"` or `b"{ \"a\": 1 }"` |
| `let v = maybe_str?` (`?` on `T?`) | `let v = maybe_str ?? "default"` or `if maybe_str != null { ... }` |
| Mutating outer `let mut` inside a closure | Use a `for`/`while` loop or pass/return updated state |
| `s = s + part` in a loop | `Bytes.with_capacity(n)` + `push`/`append` + `Str.from_utf8(buf)` |
| Storing `buf.slice(a..b)` directly in a long-lived `Map` | `buf.slice(a..b)?.compact()` |
| `worker.join(); worker.close()` | `worker.close(); worker.join()` |
| `if weak.is_alive() { weak.upgrade() }` | `let s = weak.upgrade(); if s != null { ... }` |
| Catch-all `_` on closed domain variants | Exhaustive `match` over every tag |
