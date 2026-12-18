# Closures and iteration

A closure is a function value that remembers values from its surroundings. You can pass one to a collection operation to describe what to do for each element.

## Capture a snapshot

```blowfish capture.bf
use std::io

fn twice(f: fn(Int) -> Int, n: Int) -> Int {
    f(f(n))
}

effect fn main() {
    let mut offset = 2
    let shift = fn(x: Int) -> Int { x + offset }
    offset = 100
    io.println(twice(shift, 3))
    io.println(offset)
}
```

```text output
7
100
```

`fn(Int) -> Int` describes a function taking one integer and returning one integer. `shift` captures 2 when it is created. The two calls compute 5 and then 7. Changing the outer binding later leaves that snapshot intact.

Ordinary closures capture by value. A captured collection can initially share storage with the original. To carry changing state through a calculation, pass it as an argument and return the new value, or use a loop. A closure that prints must be an `effect fn` and its caller must accept the relevant effects.

## Transform a sequence

```blowfish transform.bf
use std::io

effect fn main() {
    let values = [1, 2, 3, 4]
    let squares = values.map(fn(n) { n * n })
    let sum = squares.fold(0, fn(total, n) { total + n })
    io.println(sum)
}
```

```text output
30
```

`map` applies a function to each item. `filter` keeps items whose predicate is true. `fold` starts with an accumulator and updates it with each item. Here the accumulator goes through 0, 1, 5, 14 and 30. Folding an empty sequence returns the starting value.

A `for` loop is often clearer if you will stop early or maintain several totals. To make a custom type iterable, provide `iter` to produce an iterator and `next` on its mutable state returning `#Next(value)` or `#Done`.

**Try it.** Compute the sum of squares in a single `fold` using `total + n * n`. Check that the answer is unchanged.
