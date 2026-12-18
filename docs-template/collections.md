# Arrays, vectors and maps

Pick the shape that matches the question. An array answers “what are the three calibration values?” A vector answers “which readings have arrived so far?” A map answers “how many readings came from this station?”

## Fixed length and growing sequences

```blowfish series.bf
use std::io
use std::collections::Vec

effect fn main() {
    let offsets: [Int; 3] = [-1, 0, 1]
    let mut readings = Vec.with_capacity[Int](3)
    for offset in offsets { readings.push(20 + offset) }
    io.println(readings[0])
    io.println(readings.get(3) ?? -1)
    io.println(readings.pop()?)
    io.println(readings.len())
    #Ok(())
}
```

```text output
19
-1
21
2
```

An array’s length belongs to its type. `[0; 3]` means three zeros. Vector capacity is reserved space. A vector created with capacity three still starts with length zero. Indexes start at zero, so a sequence of length three ends at index two.

`pop` removes the last element and returns `#Empty` on an empty vector. `swap_remove(i)` fills the hole with the last element, which changes order. Choose it only if order is unimportant.

## Count by key

```blowfish counts.bf
use std::io
use std::collections::Map

effect fn main() {
    let mut counts = Map.new[Str, Int]()
    for name in ["Oslo", "Riga", "Oslo"] {
        let old = counts.get(name) ?? 0
        counts.insert(name, old + 1)
    }
    io.println(counts.get("Oslo") ?? 0)
    io.println(counts.contains_key("Lima"))
}
```

```text output
2
false
```

A map stores one value per key. A second insertion replaces the first. Equal keys must have equal hashes. Keep printed reports deterministic by tracking and sorting the keys you want to display. The runtime’s hash seed varies between processes.

## Handle missing elements

| Operation | Vector outside bounds | Map without key |
| --- | --- | --- |
| `items[index]` | Trap | Trap |
| `items.get(index)` | `null` | `null` |
| `items.try_get(index)` | `#OutOfBounds` | `#Missing` |

For `Vec[Int?]`, `get` can return `null` for a present element. Use `try_get` to distinguish `#Ok(null)` from `#OutOfBounds`. An explicit tag saves you from inventing a sentinel such as -1 that may later become valid data.

**Try it.** Keep a second vector of station names. Push a name only on its first appearance. Print counts in first-seen order.
