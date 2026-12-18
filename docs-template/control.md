# Decisions, loops and mutation

Suppose a station sends five readings. We want the number below freezing and a short description of the result. Variables that change are marked `mut`, so you can find the state of the algorithm by scanning its declarations.

## Branches return values

```blowfish frost.bf
use std::io

fn classify(cold: Int) -> Str {
    if cold == 0 { "clear" }
    else if cold == 1 { "one frost reading" }
    else { "repeated frost" }
}

effect fn main() {
    let readings = [1, -3, 0, -1, 4]
    let mut cold = 0
    for value in readings {
        if value < 0 { cold = cold + 1 }
    }
    io.println("{cold}: {classify(cold)}")
}
```

```text output
2: repeated frost
```

Each branch of `classify` produces a string. When you need a value, cover both outcomes and use compatible types. The shorter `if` in the loop performs an update and needs no `else`.

A second `let cold = ...` would create a new binding. An assignment `cold = ...` updates the existing mutable binding. A new binding in an inner block disappears at its closing brace.

## Choose the loop

```blowfish ranges.bf
use std::io

effect fn main() {
    let mut sum = 0
    for n in 1..=4 {
        if n == 3 { continue }
        sum = sum + n
    }
    while sum > 5 { sum = sum - 1 }
    let result = loop {
        if sum == 5 { break "ready" }
        sum = sum + 1
    }
    io.println(result)
}
```

```text output
ready
```

The inclusive range visits 1 through 4. `continue` skips 3, giving a sum of 7. The `while` loop stops at 5. The final `loop` illustrates how `break` can deliver a result. In real code, remove the last loop here because the answer is already known.

## Make the grouping visible

Multiplication, division and remainder bind more tightly than addition and subtraction. Write `low <= x and x < high` for a bounded comparison. Comparisons cannot be chained as `low <= x < high`. When mixing `and` and `or`, add parentheses, for example `(online and ready) or retry`. Both logical operators short-circuit.

**Try it.** Count exactly-zero readings separately. Which bindings need `mut`? A reading of zero must contribute to only one count.
