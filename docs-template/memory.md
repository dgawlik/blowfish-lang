# Local values, heap storage and Perceus

A local binding tells you where a name is visible. It does not tell you where every byte lives. For example, a local vector has a small handle and a separate buffer holding the elements.

## What is copied?

| Value | Typical representation in this compiler |
| --- | --- |
| `Int`, `Bool`, `Char` | Scalar held in a register or a local slot |
| Small records, tuples and fixed arrays | Inline data when the layout fits the 32-byte threshold |
| Large composites and recursive values | A handle to a heap allocation |
| `Str`, `Vec[T]`, `Map[K, V]` | Handles to reference-counted storage |
| `Bytes` | A buffer handle, byte offset and length |
| `RawVal[T]` | Explicit heap box for one value |

These are implementation details for reasoning about costs. An inline record can contain a handle to heap data. Taking a reference-counted value out of a function is safe even after that function’s local slots are gone.

## Trace a copy-on-write update

```blowfish snapshot.bf
use std::io
use std::collections::Vec

effect fn main() {
    let mut current = Vec.new[Int]()
    current.push(10)
    let previous = current
    current[0] = 15
    io.println(previous[0])
    io.println(current[0])
}
```

```text output
10
15
```

1. `current` initially owns the vector buffer.
2. `previous` must keep the original value. The two handles can share a buffer while they only read it.
3. At the write, the old contents are still needed. Copy-on-write (CoW) gives the changed vector separate storage.
4. When a buffer has no remaining strong owners, the runtime can release it.

The same code can update a unique buffer directly. Reserving extra capacity can avoid growth, but a live snapshot may still force a copy.

## What Perceus does

Reference counting (RC) tracks how many strong references keep an allocation alive. The compiler’s Perceus pass uses the last use of a value to place ownership operations. It can borrow a value for a read, transfer a final use to a callee, or insert `dup` and `drop` operations when two independent owners are needed.

The last use can occur before the closing brace. Static literals may live for the entire program. Most thread-local reference counts use ordinary updates. Values published to other threads use synchronized counting where sharing requires it. You do not manually balance `dup` and `drop` in Blowfish source.

**Try it.** Move the last read of `previous` before the write. Both observations are still valid, but the compiler now has a chance to avoid a copy. [Measure reuse](reuse.md) before relying on an optimization.
