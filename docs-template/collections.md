# Arrays, Vectors, Maps and Iteration

Blowfish keeps **arrays** (`[T; N]` and `Array[T]`) as the **sole built-in collection primitives** — with explicit Perceus **FBIP reuse tokens** on element writes — and builds resizable `Vec[T]`, `Map[K, V]`, and `Buffer` cleanly in pure Blowfish (auto-imported in the prelude and re-exported from `std::collections`).

## Built-in Arrays (`[T; N]` & `Array[T]`) and `Vec[T]`

- **Fixed-size arrays (`[T; N]`):** Length `N` is part of the type (`[0; 4]` repeats `0` four times). Arrays up to **32 bytes** live inline on the stack; larger arrays are Perceus-boxed on the heap with O(1) passing and FBIP CoW element writes.
- **Runtime-sized arrays (`Array[T]`):** Fixed-length-at-creation Perceus-RC heap array (`Array.empty[T]()`, `Array.new[T](len, fill)`, `Array.from(fixed)`, `b"..." -> Array[u8]`). Element assignment `arr[i] = v` lowers in Perceus IR to an explicit linear reuse token (`drop_reuse` → `alloc_reuse_array`), updating in place when uniquely owned (`header == 1`) and CoW-cloning when aliased.
- **Vectors (`Vec[T]`):** Pure-Blowfish resizable vector (`std::vec::Vec`, auto-imported in the prelude) built on `Array[Slot[T]]` with geometric growth (`0 -> 4 -> 8 -> ...`) and Rust-`Vec` parity (`push`, `pop`, `try_pop`, `insert`, `remove`, `swap_remove`, `reserve`, `retain`, `dedup`, `sort`, `binary_search`, `to_array`). Preallocate with `Vec.with_capacity[T](n)` when the size is known.
- **Safe access:** `items[i]` traps out of bounds, `.get(i)` returns `T?`, and `.try_get(i)` returns `[#Ok(T) | #OutOfBounds]` (unambiguous for `Vec[T?]`). `pop()` returns `T?`, `try_pop()` returns `[#Ok(T) | #Empty]`, and `swap_remove(i)` removes in O(1) without preserving order.
- **CoW snapshot iteration:** `for item in v` snapshots `v`'s backing array, so mutating `v` inside the loop safely CoW-clones `v` while the loop finishes over the original snapshot.

```blowfish sequences.bf
use std::{io, iter, math}

effect fn main() {
    let offsets: [Int; 3] = [-1, 0, 1]
    let mut fixed_heap = Array.from(offsets.map(fn(x) { x * 10 }))
    fixed_heap[1] = 5   // FBIP in-place update when uniquely owned

    let mut readings = Vec.with_capacity[Int](4)
    for d in fixed_heap { readings.push(20 + d) }
    readings.push(math.clamp(99, 0, 50))

    let last = readings.try_pop()?
    io.println("sum={iter.sum(readings)} popped={last} first={readings.try_get(0)?}")
    io.println("missing={readings.get(9) ?? -1} rev0={iter.reverse(readings)[0]}")
    #Ok(())
}
```

```text output
sum=65 popped=50 first=10
missing=-1 rev0=30
```

## Hash Maps (`Map[K, V]`) and Deterministic Ordering

`Map[K, V]` (`std::map::Map`, auto-imported in the prelude) is a pure-Blowfish open-addressed hash table over `Array[Bucket[K, V]]` using Blowfish's intra-process SipHash-1-3 (`hash`) and structural `==` (`Eq`). Although `Map` supports `keys()`, `values()`, `entries()`, and `for (k, v) in m`, bucket order depends on the per-process random hash seed — track keys in a companion `Vec[K]` (or sort keys) whenever you need deterministic iteration order.

| Operation | `Vec[T]` out of bounds | `Map[K, V]` missing key |
| --- | --- | --- |
| `c[key]` | Trap (exit `101`) | Trap (exit `101`) |
| `c.get(key)` | `null` | `null` |
| `c.try_get(key)` | `#OutOfBounds` | `#Missing` |

```blowfish maps.bf
use std::io

effect fn main() {
    let mut counts = Map.new[Str, Int]()
    let mut order = Vec.new[Str]()

    for city in ["Oslo", "Riga", "Oslo", "Lima", "Riga"] {
        if not counts.contains_key(city) {
            order.push(city)
        }
        let prev = counts.get(city) ?? 0
        let _ = counts.insert(city, prev + 1)
    }

    for city in order {
        io.println("{city}: {counts[city]}")
    }
    let removed = counts.remove("Lima")?
    io.println("removed Lima={removed} remaining={counts.len()}")
    #Ok(())
}
```

```text output
Oslo: 2
Riga: 2
Lima: 1
removed Lima=1 remaining=2
```

## Ranges, Combinators and Custom UFCS Iterators

Bounded ranges (`a..b`, `a..=b`), `[T; N]`, `Array[T]`, `Vec[T]`, `Buffer`, and iterators all support `.map(f)`, `.filter(f)`, and `.fold(init, f)`. To make any custom type iterable in `for` loops (and eligible for `.map`/`.filter`/`.fold`), define `iter(self)` and `next(mut self) -> [#Next(T) | #Done]` — no special interface is needed.

```blowfish custom_iter.bf
use std::io

type Countdown = { current: Int }

fn iter(c: Countdown) -> Countdown { c }

fn next(mut c: Countdown) -> [#Next(Int) | #Done] {
    if c.current <= 0 {
        #Done
    } else {
        let out = c.current
        c.current = c.current - 1
        #Next(out)
    }
}

effect fn main() {
    let mut parts = Vec.new[Int]()
    let countdown = Countdown { current: 4 }
    for n in countdown {
        parts.push(n)
    }
    let sum_sq = (1..=4).filter(fn(n) { n % 2 == 0 }).fold(0, fn(acc, n) { acc + n * n })
    io.println("countdown={parts} even_squares={sum_sq}")
}
```

```text output
countdown=[4, 3, 2, 1] even_squares=20
```
