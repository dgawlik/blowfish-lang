# Generic functions and types

Generics let you describe a relationship once. A type parameter stands for a type chosen at a call. A constant parameter stands for a value known at compile time.

## Keep the element type

```blowfish pair.bf
use std::io

type Pair[T] = { first: T, second: T }

fn first[T](pair: Pair[T]) -> T { pair.first }

effect fn main() {
    let cities = Pair { first: "Oslo", second: "Riga" }
    let counts = Pair { first: 3, second: 7 }
    io.println(first(cities))
    io.println(first[Int](counts))
}
```

```text output
Oslo
3
```

The two fields share one `T`. At the first call, `T` is inferred as `Str`. The second call explicitly chooses `Int`. Remove `[Int]` and try again. The argument already tells the compiler what it needs.

A plain `T` gives you no promise that an operation such as `value.label()` exists. Add an [interface bound](interfaces.md) when a function depends on behavior.

## Keep the length

```blowfish size.bf
use std::io

fn total[const N: usize](values: [Int; N]) -> Int {
    let mut sum = 0
    for value in values { sum = sum + value }
    sum
}

effect fn main() {
    io.println(total([3, 4]))
    io.println(total([2; 5]))
}
```

```text output
7
10
```

`N` becomes 2 and 5 in the respective calls. A `Vec[Int]` has a runtime length, so it cannot satisfy this array parameter. Pick a vector when the number of items comes from the input file.

## What gets compiled?

The compiler specializes generic code for concrete combinations of types and constants. This is called **monomorphization**. It lets the generated code know element sizes and field offsets. Many combinations can also increase compile time and binary size. A recursive function that keeps constructing larger type arguments would need infinitely many versions and is rejected.

**Try it.** Write `second[T]` and pass it a `Pair[Bool]`. Then try mixing a string and an integer in the same pair.
