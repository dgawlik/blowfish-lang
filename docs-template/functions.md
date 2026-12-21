# Functions, Inference, `mut` Parameters and Closures

Functions in Blowfish are pure by default (`fn`), infer types automatically via Hindley–Milner unification, make in-out mutations explicit at the call site, and capture closure environments by immutable CoW snapshot.

## Hindley–Milner Type Inference and Generalization

Each unannotated parameter or local binding starts as a type variable. Operations emit constraints; the compiler solves them at compile time and generalizes unconstrained local helpers automatically. Write explicit types on `pub` functions, empty collections (`Vec.new[Int]()`), and unconstrained `null` bindings.

```blowfish inference.bf
use std::io

fn identity(x) { x }

fn in_bounds(v: Int, limit: Int) -> Bool {
    v >= 0 and v < limit
}

effect fn main() {
    let count = identity(12)       // Instantiated with Int
    let city = identity("Oslo")    // Instantiated with Str
    io.println("{city}: {in_bounds(count, 20)}")
}
```

```text output
Oslo: true
```

## In-Out `mut` Parameters and Disjoint-Place Aliasing

- Marking a non-`self` parameter `mut` lets the callee write back to the caller's binding; the call site **must** repeat `mut` (`add_reading(mut total, 4)`).
- Method receivers (`items.push(4)`) omit `mut` at the call site, though `items` itself must be a `mut` place.
- **Disjoint-place check (`E_MUT_ALIAS`):** Passing two `mut` arguments rooted at the same local variable (even distinct fields such as `swap(mut p.x, mut p.y)`), or mutating that root local inside a sibling argument or RHS, is rejected at compile time. Passing the same variable once as `mut` and once as read-only (`append(mut buf, buf)`) is safe because the read copy is `dup`'d first.
- Nested path mutations (`state.rows[0].push(5)`) update along the path using Perceus CoW.

```blowfish inout_mut.bf
use std::io

fn add_reading(mut total: Int, value: Int) {
    total = total + value
}

effect fn main() {
    let mut total = 10
    add_reading(mut total, 4)

    let mut grid = Vec.new[Vec[Int]]()
    let mut row = Vec.new[Int]()
    row.push(1)
    grid.push(row)
    grid[0].push(2)

    io.println("total={total} grid={grid}")
}
```

```text output
total=14 grid=[[1, 2]]
```

## Closures and Immutable Snapshot Captures

Closures reuse the `fn(...) { ... }` (pure) and `effect fn(...) { ... }` (effectful) syntax — there is no `|x|` lambda syntax and no `Fn`/`FnOnce` split.

Outer variables are captured by **immutable CoW snapshot** at closure creation time. Mutating an outer `mut` variable from inside a closure is a compile-time error (`E_MUT_CLOSURE_CAPTURE`) — preventing reference cycles by construction. Carry changing state via a `for`/`while` loop or pass and return updated values.

```blowfish closures.bf
use std::io

fn apply_twice(f: fn(Int) -> Int, n: Int) -> Int {
    f(f(n))
}

effect fn main() {
    let mut offset = 2
    let shift = fn(x) { x + offset }   // Captures snapshot offset = 2
    offset = 100

    let nums = [1, 2, 3, 4]
    let total = nums.map(fn(n) { n * n }).fold(0, fn(acc, n) { acc + n })

    io.println("twice={apply_twice(shift, 3)} offset={offset} sum_sq={total}")
}
```

```text output
twice=7 offset=100 sum_sq=30
```
