# Blowfish Language Specification

> **Status:** Draft — Round 1 Revised (Signature Effects + Move/Copy Concurrency)
> **Implementation Language:** Rust
> **Backend:** Custom Perceus RC IR → Cranelift

---

## 1. Design Philosophy & Goals

Blowfish is a statically typed, compiled systems-to-application language inspired by **Rust** and **Koka**, engineered for **high ergonomics**, **memory safety without a borrow checker or tracing GC**, and **first-class LLM code generation**.

Core pillars:
1. **Perceus Reference Counting (No Borrow Checker, No Tracing GC):** Deterministic memory management via compile-time Perceus RC insertion and Functional-But-In-Place (FBIP) reuse analysis. All normal RC operations are **non-atomic**.
2. **Pure by Default, Signature-Marked Inferred Effects:** Every function without `effect` in its signature is guaranteed pure. Functions marked `effect fn` automatically infer their exact effect row from the body and inherit effects from callees.
3. **LLM-Friendly Minimal Grammar:** Flat, non-ambiguous operators, brace-delimited newline-separated statements, and a small orthogonal set of primitives.
4. **Expressive Static Typing:** Hindley-Milner type inference, static row polymorphism for both records and algebraic sum types (polymorphic variants), and encapsulation via static Interfaces (with opt-in `dyn`).
5. **Immutable by Default with Value-Semantic `mut`:** Safe opt-in mutation backed by Copy-on-Write (CoW) and Perceus uniqueness checks—making reference cycles impossible in safe code.
6. **Move-or-Copy Concurrency:** Tasks/threads never share mutable or non-atomic RC heaps; cross-thread data transfer happens strictly by **move** (zero-copy when uniquely owned) or **copy** (deep clone when shared).
7. **Practical Systems Interop & Fast Builds:** Compiles via a custom Perceus IR to **Cranelift**, with full Rust FFI compatibility over `extern "C"` and automated Rust bridge generation.

---

## 2. Lexical Structure & Core Syntax

### 2.1 Comments & Identifiers
- Line comments: `// ...`
- Block comments (nestable): `/* ... */`
- Identifiers: `snake_case` for values, functions, modules, and record fields; `PascalCase` for types, interfaces, and variant tags.

### 2.2 Blocks, Statements, and Line Continuation
Blowfish uses **curly braces `{ ... }`** for blocks and **newlines** to separate statements (no mandatory semicolons). Semicolons `;` are optional and only needed to place multiple statements on one line.

Every block is an expression whose value is its final expression (or `Unit` `()` if the last item is a statement like `let` or assignment).

**Line continuation rules** (a newline does **not** end a statement when):
1. Inside grouping delimiters: `(...)`, `[...]`, or `{...}` (when parsing record/list literals or call arguments).
2. Immediately after a trailing binary operator (`+`, `-`, `*`, `/`, `%`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `and`, `or`), `,`, `=`, or `->`.
3. Immediately before a leading `.` on the next line (enabling clean fluent method chains).
4. Explicitly escaped with a trailing `\` at the end of a line.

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
To eliminate precedence traps for humans and LLMs, Blowfish keeps a **small, flat 5-level precedence hierarchy** and removes exotic infix operators:

| Precedence (High → Low) | Category | Operators | Associativity |
| :--- | :--- | :--- | :--- |
| 1 | Unary | `-`, `not` | Right (prefix) |
| 2 | Multiplicative | `*`, `/`, `%` | Left |
| 3 | Additive | `+`, `-` | Left |
| 4 | Comparison | `==`, `!=`, `<`, `<=`, `>`, `>=` | **Non-associative** (`a < b < c` is an error) |
| 5 | Logical | `and`, `or` | Left (**mixing `and` & `or` requires parentheses**) |

**Deliberate exclusions:**
- **No infix bitwise operators** (`&`, `|`, `^`, `<<`, `>>`) — use explicit functions/methods (`bit_and`, `bit_or`, `bit_xor`, `bit_not`, `shl`, `shr`) to avoid C/Rust bitwise-vs-comparison precedence bugs.
- **No assignment-as-expression** — `x = 10` is a statement yielding `Unit`, never a value.
- **No `++` / `--`** and **no ternary `?:`** — `if cond { a } else { b }` is already an expression.

```blowfish
let area = width * height + margin       // OK: (width * height) + margin
let valid = (a > 0 and b > 0) or force   // OK: explicit parens when mixing and/or
let mask = bit_and(flags, 0xFF)          // OK: explicit bitwise function
```

### 2.4 Bindings, Functions, and Control Flow
```blowfish
// Immutable by default; opt-in mut
let pi = 3.14159
let mut counter = 0
counter = counter + 1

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

// Explicit type annotations when desired (e.g., public APIs)
fn clamp_i64(x: i64, lo: i64, hi: i64) -> i64 {
    if x < lo { lo } else if x > hi { hi } else { x }
}

// Loops
for item in items {
    counter = counter + item
}

while counter > 0 {
    counter = counter - 1
}
```

---

## 3. Type System (Foundations)

Blowfish uses **Hindley-Milner (HM) type inference** extended with **static row polymorphism** (for records, algebraic variants, and effects) and **static Interfaces** (typeclasses/traits).

### 3.1 Algebraic Data Types via Row-Polymorphic Records & Variants
Blowfish intentionally omits Rust-style nominal `enum` definitions in favor of unified **structural records** and **structural algebraic sum types (polymorphic variants)** with static row polymorphism.

#### Row-Polymorphic Records (Product Types)
Records are structurally typed collections of named fields. Functions can accept any record containing *at least* the required fields using a row variable `..r`:

```blowfish
// Inferred type: fn({ name: Str, ..r }) -> Str
fn greet(entity) {
    "Hello, " + entity.name
}

let user = { name: "Ada", role: "admin", active: true }
let pet  = { name: "Nemo", species: "fish" }

greet(user)   // OK
greet(pet)    // OK

// Functional record update (reuses allocation in-place via Perceus when rc == 1)
let updated = { ..user, active: false }
```

#### Row-Polymorphic Variants (Sum Types / ADTs)
Variant tags are `PascalCase` constructors that compose structurally without boilerplate wrapper enums:

```blowfish
// Type aliases give readable names to structural ADTs
type Option[T] = [Some(T) | None]
type Result[T, E] = [Ok(T) | Err(E)]

// Inferred return type: fn(Str) -> [Ok(i64) | Empty | InvalidInt(Str)]
fn parse_port(raw) {
    if raw == "" {
        Empty
    } else {
        match i64.parse(raw) {
            Some(n) => Ok(n)
            None    => InvalidInt(raw)
        }
    }
}

// Exhaustive pattern matching (open rows can be forwarded via `other`)
fn describe(res) {
    match res {
        Ok(port)      => "Port: " + port.to_str()
        Empty         => "No port specified"
        InvalidInt(s) => "Bad port: " + s
    }
}
```

**Compilation Strategy:** Row-polymorphic functions are **monomorphized** per concrete record/variant layout (zero runtime dictionary lookup overhead in generated Cranelift code).

### 3.2 Encapsulation via Interfaces
Interfaces provide both **static polymorphism** (like Rust traits / Haskell typeclasses, monomorphized at compile time) and **encapsulation** (hiding concrete record internals behind an opaque type or `dyn Interface`).

```blowfish
interface Hashable {
    fn hash(self) -> u64
}

interface Store {
    fn get(self, key: Str) -> [Some(Str) | None]
    fn set(mut self, key: Str, val: Str) -> Self
}

type User = { id: u64, name: Str }

impl Hashable for User {
    fn hash(self) -> u64 {
        self.id
    }
}

// Static dispatch (monomorphized, zero-cost)
fn bucket[T: Hashable](item: T, size: u64) -> u64 {
    item.hash() % size
}

// Opt-in dynamic dispatch (vtable + Perceus RC pointer)
effect fn log_all(items: List[dyn Hashable]) {
    for item in items {
        io.println(item.hash().to_str())
    }
}
```

---

## 4. Memory Model & Mutability (Perceus RC)

Blowfish replaces Rust's borrow checker and lifetimes with **Perceus Reference Counting**:

1. **Precise Compile-Time RC:** The compiler inserts `dup` (increment) and `drop` (decrement/free) operations in the custom Perceus IR so objects are freed immediately after their last use (garbage-free, deterministic destruction).
2. **FBIP (Functional But In-Place) Reuse:** When a value is destructured or updated and its runtime reference count is `1` (uniquely owned), Perceus reuses the existing heap allocation in-place with zero new allocation.
3. **Immutable by Default, Opt-in Value-Semantic `mut` (CoW):**
   - Bindings and parameters are immutable by default.
   - Marking a binding `mut` allows rebinding and mutating fields/collections.
   - **Copy-on-Write (CoW) Semantics:** Mutating a `mut` value checks uniqueness (`rc == 1`). If unique, it mutates in-place in $O(1)$; if shared (`rc > 1`), Perceus clones the node/buffer first and mutates the unique copy.

```blowfish
fn add_tag(mut tags: List[Str], tag: Str) -> List[Str] {
    tags.push(tag)   // Mutates in-place if rc == 1; CoW-clones if shared
    tags
}

let a = ["core"]
let b = a                 // rc(a) becomes 2 (O(1) pointer copy)
let c = add_tag(b, "v1")  // rc == 2 -> clones before push; `a` stays ["core"]
let d = add_tag(c, "v2")  // rc == 1 -> mutates in-place!
```

**Key Guarantee — Cycle Freedom:** Because safe Blowfish has value-semantic `mut` and no shared mutable heap references, **safe code cannot construct reference cycles**. Pure Perceus RC therefore guarantees zero memory leaks without needing a backup cycle collector or tracing GC.

### 4.1 Concurrency via Explicit `move` and `copy` Keywords (Non-Atomic Perceus RC)
Because Blowfish avoids cross-thread sharing of Perceus-managed objects, **all regular Perceus `dup`/`drop` operations are non-atomic** (avoiding atomic RC overhead on single-threaded execution and FBIP reuse).

Crossing a thread/task boundary (`spawn`, channels) is **explicitly directed** by two first-class keywords—**`move`** and **`copy`**—so transfer cost and ownership are always visible at the call site:

1. **`move <expr>` (Strict Zero-Copy Transfer — Fail Fast):**
   - **Compile-time consumption & alias rejection:** Consumes the binding in the sending scope; using it afterward is a compile-time error. Obvious same-scope aliases that remain live after `move` (e.g., `let b = a; tx.send(move a); use(b)`) are also rejected at compile time by Perceus liveness analysis.
   - **Runtime fail-fast uniqueness guarantee:** At the thread boundary, `move` guarantees **zero-copy $O(1)$ transfer** for unique values (`rc == 1` across the transferred heap graph). If any reachable Perceus allocation in the moved graph is still aliased (`rc > 1`), `move` **fails fast** (terminates the task with a `MoveAliasedError` rather than silently performing an unexpected deep copy). Callers that expect sharing must explicitly use `copy <expr>` (or check `is_unique(x)` first).
2. **`copy <expr>` (Explicit Isolated Deep Clone):**
   - **Non-consuming:** The original binding remains valid in the sending thread.
   - **Runtime transfer:** Explicitly deep-copies the value graph with fresh non-atomic RC headers (`rc == 1`) for the receiving thread, ensuring complete heap isolation.
3. **Thread-Boundary Enforcement & Zero Data Races:**
   - Every heap-allocated value captured by `spawn` or sent over a channel must specify `move` or `copy` (scalar value primitives like `Int`, `Float`, `Bool`, `Unit` are trivially copied by value).
   - Because no two threads ever hold pointers to the same Perceus RC header, data races on regular values are impossible by construction.

```blowfish
effect fn process_in_background(data: List[i64], config: { retries: i64 }) {
    // Explicit capture list directs strategy per variable:
    // - `move data`: consumed here; O(1) pointer transfer if rc == 1
    // - `copy config`: kept usable here; isolated clone sent to worker
    let task = spawn(move data, copy config) {
        run_with_retries(data, config)
    }

    // `config` is still valid here; using `data` here is a compile error.
    io.println("Dispatched with retries: " + config.retries.to_str())
    let total = task.join()
    io.println(total.to_str())
}

// Channel send also uses explicit `move` or `copy`:
effect fn send_example(tx, msg) {
    tx.send(copy msg)   // sender keeps `msg`, receiver gets isolated clone
    tx.send(move msg)   // sender relinquishes `msg`, O(1) move if unique
}
```

---

## 5. Effect System (Foundations)

Blowfish uses a lightweight, Koka-inspired **inferred effect-row system** built around a **single `effect` keyword in the function signature**:

### 5.1 Purity by Default
- A function declared as `fn name(...)` (**without** `effect` in its signature) is **strictly pure** (`<>` empty effect row).
- Calling an `effect fn` from a pure `fn` is a **compile-time error**.

### 5.2 Single `effect` Keyword in Signature & Effect Inheritance
- Declaring `effect fn name(...)` marks the function as effectful in its signature.
- The compiler **infers the exact set of effects** automatically from the function body (primitive effectful operations and all effectful callees).
- If function `f` calls an `effect fn` `g`, then `f` **must** also be declared `effect fn`, automatically inheriting `g`'s inferred effects and optionally introducing additional ones.

```blowfish
// Pure function — inferred: fn(i64, i64) -> i64
fn double(x) {
    x * 2
}

// Effectful function — inferred: effect<io> fn(Str) -> Unit
effect fn log_info(msg) {
    io.println("[INFO] " + msg)
}

// Calls effectful functions -> MUST have `effect` in signature
// Inherits <io> from log_info and adds <fs> from fs.read_text
// Inferred: effect<io, fs> fn(Str) -> [Ok(Str) | IoError(Str)]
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

*(Built-in effect catalog, optional explicit effect bounds on public signatures, higher-order effect polymorphism for callbacks/closures, and error handling will be finalized in Round 2–3.)*

---

## 6. Rust FFI Compatibility (High-Level Direction)

Because Rust does not guarantee a stable native ABI across compiler versions, Blowfish achieves full Rust interoperability via:
1. **`extern "C"` ABI Layer:** Blowfish supports `extern "C"` function declarations/exports and `repr(C)` flat record layouts directly lowered by Cranelift.
2. **Automated Rust Bridge Crate (`blowfish-ffi`):** The Blowfish toolchain generates a lightweight Rust shim crate (integrating with `cargo` / `build.rs`) that handles marshaling between Rust types (`String`, `Vec<T>`, `Result<T, E>`, slices) and Blowfish Perceus-managed values safely across the FFI boundary.
3. **Effect Safety:** All `extern` FFI calls carry an inferred `ffi` (or `unsafe`/`io`) effect so foreign calls can never silently break pure Blowfish functions.

---

## 7. Compiler Architecture Overview

```text
Source (.bf)
   │
   ▼
[1. Lexer & Parser]            (Minimal grammar, flat operators, AST)
   │
   ▼
[2. HM Type & Effect Checker]  (Type inference, row unification, interface resolution,
   │                            purity & `effect` keyword enforcement)
   ▼
[3. Monomorphizer & Lowering]  (Specialize generics, row-polymorphic records/variants,
   │                            static interface dispatch -> Typed HIR)
   ▼
[4. Custom Perceus IR]         (Explicit ownership transfer, borrow inference,
   │                            `dup`/`drop` insertion, FBIP reuse & CoW lowering)
   ▼
[5. Cranelift Backend]         (CLIF IR -> native object files / JIT via Cranelift)
   │
   ▼
Native Binary / Rust-Linkable Staticlib (.a / .lib)
```

---

## 8. End-to-End Preview Example

```blowfish
interface Formatter {
    fn format(self) -> Str
}

type User = { name: Str, score: i64 }

impl Formatter for User {
    fn format(self) -> Str {
        self.name + " (" + self.score.to_str() + ")"
    }
}

// Pure, row-polymorphic: works on any record with `score: i64`
fn add_bonus(mut record, bonus) {
    { ..record, score: record.score + bonus }
}

// Pure, polymorphic variant return: [Ok(i64) | NegativeBonus]
fn validate_bonus(bonus) {
    if bonus < 0 {
        NegativeBonus
    } else {
        Ok(bonus)
    }
}

// Effectful: signature marked `effect fn`, infers <io> from body
effect fn main() {
    let user = { name: "Ada", score: 100 }
    match validate_bonus(25) {
        Ok(b) => {
            let promoted = add_bonus(user, b)
            io.println(promoted.format())
        }
        NegativeBonus => {
            io.println("Invalid bonus")
        }
    }
}
```

---

## Spec Iteration Tracker

- [x] **Round 1:** Core syntax, flat operators, blocks, signature-marked `effect fn` inference, row-polymorphic records & variants, Perceus CoW `mut`, move-or-copy concurrency, Interfaces, Rust FFI direction.
- [ ] **Round 2:** Primitives & standard types, exact effect catalog & error handling (`?` + variants vs `fail`), polymorphic variant syntax/typo-safety, Interface encapsulation (`opaque type`), and move-or-copy concurrency nuances (`Shared[T]` / channels / async vs OS threads).
- [ ] **Round 3:** Modules/visibility/packages, closures & higher-order effect polymorphism, `match` & pattern language.
- [ ] **Round 4:** Perceus IR specification (instructions, borrow annotations, reuse tokens, CoW & move/copy lowering) & Cranelift ABI / Rust FFI marshaling details.
