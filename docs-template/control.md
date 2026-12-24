# Control Flow and Pattern Matching

Conditionals, loops, and `match` are all expressions in Blowfish. Diverging keywords (`return`, `break`, `continue`) carry type `Never`, so they fit naturally inside any branch or `??` fallback.

## `if`, `if let`, `while`, `while let`, `loop` and `for`

- `if cond { a } else { b }` yields a value when both arms have compatible types; an `if` without `else` performs a side effect or mutation and yields `Unit`.
- `if let pat = expr { ... }` and `while let pat = expr { ... }` match a single refutable pattern without writing a full `match`.
- `loop { ... break value }` repeats until `break` delivers a result.
- `for pat in source { ... }` iterates half-open (`0..n`) and inclusive (`1..=n`) ranges, fixed arrays `[T; N]`, runtime-sized arrays `Array[T]`, `Vec[T]`, `Map[K, V]`, `Buffer`, `Str` (`Char`), built-in iterators, and user-defined UFCS iterators.

```blowfish loops.bf
use std::io

fn classify(cold: Int) -> Str {
    if cold == 0 { "clear" }
    else if cold == 1 { "one frost" }
    else { "repeated frost" }
}

effect fn main() {
    let mut cold = 0
    for temp in [2, -1, 0, -4, 3] {
        if temp < 0 { cold = cold + 1 }
    }

    let mut sum = 0
    for n in 1..=5 {
        if n == 3 { continue }
        sum = sum + n
    }

    let mut hits = Vec.new[Int]()
    hits.push(10)
    hits.push(20)
    let mut popped = 0
    while let #Ok(v) = hits.try_pop() {
        popped = popped + v
    }

    let mut step = 0
    let label = loop {
        step = step + 1
        if step == 4 { break "done at {step}" }
    }

    io.println("{cold}: {classify(cold)} | sum={sum} | popped={popped} | {label}")
}
```

```text output
2: repeated frost | sum=12 | popped=30 | done at 4
```

## Exhaustive Pattern Matching (`match`)

`match` checks exhaustiveness at compile time and supports:
- Literals (`-1`, `0`, `true`, `'a'`, `"hi"`, `null`) and in-scope `const` paths.
- Wildcard `_`, immutable bindings `x`, and mutable bindings `mut x`.
- Tagged variants `#Tag(p1, p2)`, nominal records `Point { x, y }`, structural records `{ name, .. }`, tuples `(a, b)`, and fixed-size arrays with optional rest bindings `[head, ..tail]`.
- Or-patterns `p1 | p2` (keep alternatives on one line or wrap after `|`).
- Guards `if cond` (guarded arms do not count toward exhaustiveness on their own).
- **Variant row narrowing:** a catch-all binding `other => ...` narrows `other`'s static type to only the remaining unmatched tags.

```blowfish matching.bf
use std::io

const ZERO: Int = 0

type Point = { x: Int, y: Int }

fn describe_point(p: Point) -> Str {
    match p {
        Point { x: ZERO, y: ZERO } => "origin"
        Point { x, y } if x == y => "diagonal ({x})"
        Point { x: 0, y } => "y-axis ({y})"
        Point { x, .. } => "x={x}"
    }
}

fn describe_triple(arr: [Int; 3]) -> Str {
    match arr {
        [0, 0, 0] => "all zero"
        [first, ..rest] if first < 0 => "neg {first} + {rest.len()} more"
        [a, b, c] => "{a}+{b}+{c}={a + b + c}"
    }
}

fn narrow_error(res: [#Ok(Int) | #Empty | #Bad(Str)]) -> [#Ok(Int) | #Bad(Str)] {
    match res {
        #Empty => #Ok(0)
        other => other
    }
}

effect fn main() {
    io.println(describe_point(Point { x: 0, y: 0 }))
    io.println(describe_point(Point { x: 5, y: 5 }))
    io.println(describe_triple([-2, 3, 4]))
    io.println(describe_triple([1, 2, 3]))
    io.println(narrow_error(#Empty))
}
```

```text output
origin
diagonal (5)
neg -2 + 2 more
1+2+3=6
#Ok(0)
```
