# Memory Model, Perceus RC, FBIP and Weak References

Blowfish manages memory deterministically without a tracing garbage collector or lifetime annotations. The compiler inserts **biased signed Perceus reference counting** (`dup`/`drop`), infers borrowed parameters to skip redundant counts, and reuses unique allocations in place (**FBIP**).

## Hybrid Layout and Biased Signed RC (`header: i64`)

- **32-byte inline threshold:** Scalars, small records, small tuples, small non-recursive variants, and fixed arrays up to **32 bytes** live inline in registers or on the stack (including the pure-Blowfish structs `Vec[T]`, `Map[K, V]`, and `Buffer`, whose backing storage lives in an `Array`). Larger aggregates (`> 32` bytes), recursive ADTs/records, `Str`, `Array[T]`, `RawVal[T]`, and OS/thread handles are Perceus-boxed on the heap (`mimalloc`).
- **Zero-overhead `0x0` null niche:** Every heap-boxed type (`Str`, `Array[T]`, `RawVal[T]`, `Weak[T]`, `RawPtr[T]`, `dyn Interface`, `Fn`, boxed records/arrays) represents `T?` with zero extra tag bytes.
- **Biased signed header:**
  - `header > 0`: thread-local inline non-atomic RC (`+1`/`-1`, `is_unique` is `header == 1`).
  - `header == 0`: immortal `.rodata` constant (string/`b"..."` literals, `const` composites, metadata).
  - `header < 0 && (header & 1) == 0`: cross-thread shared-immutable atomic RC (`-2, -4, ...`).
  - `header < 0 && (header & 1) == 1`: lazily attached 24-byte `SideTableEntry` for `Weak[T]` observers.

## Copy-on-Write (CoW) and FBIP Reuse

When you mutate a `mut` `Array[T]`, boxed `[T; N]`, record, or `RawVal` whose `header == 1`, Perceus emits explicit linear reuse tokens (`drop_reuse` → `alloc_reuse` / `alloc_reuse_array`) and updates storage **in place** with zero heap allocation — which is how pure-Blowfish `Vec`, `Map`, and `Buffer` achieve O(1) in-place updates on top of `Array`. If another snapshot/alias still exists (`header != 1`), Blowfish automatically CoW-clones only the mutated buffer or node so the snapshot stays intact. Because safe Blowfish has value-semantic `mut` and immutable closure captures, **reference cycles are impossible**.

```blowfish memory_cow.bf
use std::io

effect fn main() {
    let mut items = Vec.with_capacity[Int](4)
    items.push(10)
    items.push(20)

    let snapshot = items         // O(1) dup (no copy)
    items.push(30)               // CoW-clones `items`; `snapshot` stays [10, 20]

    io.println("snapshot={snapshot} items={items}")
}
```

```text output
snapshot=[10, 20] items=[10, 20, 30]
```

## Explicit Heap Boxes (`RawVal[T]`), `Weak[T]` and `testing.rc_stats`

- `std::mem::RawVal[T]` allocates an explicit single-value Perceus heap cell (`RawVal.alloc`, `read`, `write`, `into_inner`, `clone`). On a single thread, `write` mutates in place even when `Weak[RawVal[T]]` observers are attached (`strong_rc == +1`), while CoW-cloning if aliased or shared across threads.
- `std::mem::Weak[T]` creates a non-owning weak reference to any non-null heap-boxed type (`RawVal`, `Str`, `Array`, `Thread`, `dyn`). Always bind `let s = w.upgrade()` once and check `if s != null` — Perceus drops an object right after its last strong use, so keep the strong owner live across `upgrade()` whenever it must succeed.

```blowfish fbip_weak_test.bf
use std::mem::{RawVal, Weak}
use std::testing

fn test_fbip_and_weak_lifecycle() {
    let mut cell = RawVal.alloc(0)
    let stats = testing.rc_stats(fn() {
        for n in 1..=4 {
            cell.write(cell.read() + n)
        }
    })
    testing.assert_eq(cell.read(), 10)?
    testing.assert_eq(stats.allocs, 0)?
    testing.assert(stats.fbip_reuses >= 4)?

    // Weak observer expires immediately after the strong owner's last use.
    let expired = {
        let tmp = RawVal.alloc(99)
        Weak.new(tmp)
    }
    testing.assert(expired.upgrade() == null)?
    #Ok(())
}
```
