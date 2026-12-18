# Functions and type inference

A function signature is a promise about inputs and outputs. A pure function can still use a local counter. Reading a file or printing a value requires an effectful function.

## Follow the constraints

Blowfish uses **Hindley–Milner type inference**. Think of each missing type as a blank. Operations connect the blanks, and the compiler solves the resulting constraints before the program runs.

```blowfish infer.bf
use std::io

fn keep(value) { value }

fn below_limit(value: Int, limit: Int) -> Bool {
    value < limit
}

effect fn main() {
    let count = keep(12)
    let station = keep("Oslo")
    io.println("{station}: {below_limit(count, 20)}")
}
```

```text output
Oslo: true
```

1. The input of `keep` starts with an unknown type. Returning the input forces the output to have that same type. This process of making types agree is called **unification**.
2. Nothing else restricts that unknown. The compiler can **generalize** the function to the rule “for any T, take T and return T.”
3. Each call gets a fresh instance of the rule. One call uses `Int` and another uses `Str`. The binding `count` itself still has one static type.

Replacing `count` with `station` in the comparison fails. The compiler cannot make `Str` agree with an `Int` parameter. If an error appears far from its cause, annotate an intermediate binding to check your assumption.

## Pass an update back

```blowfish update.bf
use std::io

fn add_reading(mut total: Int, value: Int) {
    total = total + value
}

effect fn main() {
    let mut total = 10
    add_reading(mut total, 4)
    io.println(total)
}
```

```text output
14
```

`mut` on the parameter permits writing back to the caller. `mut` at the call site identifies the destination. Passing the same location twice to overlapping mutable parameters is an error. For a method like `items.push(4)`, the receiver can be mutable without writing `mut` before `items` at the call.

## When to write a type

Use explicit signatures for public APIs, empty collections and values such as `null` with no other type information. Inside a short function, let clear initializers carry the detail. For a named type variable or an interface requirement, use [generics](generics.md).

**Try it.** Turn `add_reading` into a function returning `Int` and assign the result at the call site. Which version makes the update easier to spot?
