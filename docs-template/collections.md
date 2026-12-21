# Arrays, Vectors, Maps and Iteration

Blowfish ships three core collection shapes — fixed-size arrays `[T; N]`, growable CoW vectors `Vec[T]`, and CoW hash maps `Map[K, V]` — alongside first-class ranges, effect-polymorphic combinators, and a lightweight UFCS iterator protocol.

## Fixed-Size Arrays `[T; N]` and `Vec[T]`

- **Arrays (`[T; N]`):** Length `N` is part of the type (`[0; 4]` repeats `0` four times). Arrays up to **32 bytes** live inline on the stack; larger arrays are Perceus-boxed on the heap with O(1) passing and CoW updates.
- **Vectors (`Vec[T]`):** Contiguous Perceus CoW buffer (`std::collections::Vec`, also in prelude) with 1.5x growth. Preallocate with `Vec.with_capacity[T](n)` when the size is known.
- **Safe access:** `items[i]` traps out of bounds, `.get(i)` returns `T?`, and `.try_get(i)` returns `[#Ok(T) | #OutOfBounds]`. `pop()` returns `[#Ok(T) | #Empty]`, and `swap_remove(i)` removes in O(1) without preserving order.
- **CoW snapshot iteration:** `for item in v` snapshots `v`'s handle, so mutating `v` inside the loop safely CoW-clones `v` while the loop finishes over the original snapshot.

```blowfish sequences.bf
use std::{io, iter, math}
use std::collections::Vec

effect fn main() {
    let offsets: [Int; 3] = [-1, 0, 1]
    let scaled = offsets.map(fn(x) { x * 10 })

    let mut readings = Vec.with_capacity[Int](4)
    for d in scaled { readings.push(20 + d) }
    readings.push(math.clamp(99, 0, 50))

    let last = readings.pop()?
    io.println("sum={iter.sum(readings)} popped={last} first={readings.try_get(0)?}")
    io.println("missing={readings.get(9) ?? -1} rev0={iter.reverse(readings)[0]}")
    #Ok(())
}
```

```text output
sum=60 popped=50 first=10
missing=-1 rev0=30
```

## Hash Maps (`Map[K, V]`) and Deterministic Ordering

`Map[K, V]` uses Blowfish's intra-process SipHash-1-3 (`hash`) and structural `==` (`Eq`). Keys use a per-process random hash seed and `Map` does not expose `.iter()` — track keys in a companion `Vec[K]` (or store ordered `Vec[(K, V)]` pairs) whenever you need deterministic iteration order.

| Operation | `Vec[T]` out of bounds | `Map[K, V]` missing key |
| --- | --- | --- |
| `c[key]` | Trap (exit `101`) | Trap (exit `101`) |
| `c.get(key)` | `null` | `null` |
| `c.try_get(key)` | `#OutOfBounds` | `#Missing` |

```blowfish maps.bf
use std::io
use std::collections::{Map, Vec}

effect fn main() {
    let mut counts = Map.new[Str, Int]()
    let mut order = Vec.new[Str]()

    for city in ["Oslo", "Riga", "Oslo", "Lima", "Riga"] {
        if not counts.contains_key(city) {
            order.push(city)
        }
        let prev = counts.get(city) ?? 0
        counts.insert(city, prev + 1)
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

Bounded ranges (`a..b`, `a..=b`), arrays, `Vec[T]`, `Bytes`, and iterators all support `.map(f)`, `.filter(f)`, and `.fold(init, f)`. To make any custom type iterable in `for` loops (and eligible for `.map`/`.filter`/`.fold`), define `iter(self)` and `next(mut self) -> [#Next(T) | #Done]` — no special interface is needed.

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
