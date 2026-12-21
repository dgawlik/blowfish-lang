# Tagged Variants and Algebraic Data Types

Tagged variants represent values that can take one of several distinct shapes. Tags start with `#` (`#PascalCase`), keeping variant construction unambiguous against types, fields, and functions.

## Open Structural Variants and Row Narrowing

Open structural variants (`[#Ok(T) | #Empty | #Fault(Str)]`) require no upfront `enum` declaration. Functions compose different failure tags naturally, and `match` narrows the remaining unmatched tags into a smaller variant type automatically.

```blowfish structural_variants.bf
use std::io

alias SensorResult = [#Reading(Int) | #Offline | #Fault(Str)]

fn explain_problem(problem: [#Offline | #Fault(Str)]) -> Str {
    match problem {
        #Offline => "retry later"
        #Fault(reason) => "replace sensor ({reason})"
    }
}

fn report(status: SensorResult) -> Str {
    match status {
        #Reading(n) => "value {n}"
        other => explain_problem(other)
    }
}

effect fn main() {
    io.println(report(#Reading(19)))
    io.println(report(#Offline))
    io.println(report(#Fault("battery")))
}
```

```text output
value 19
retry later
replace sensor (battery)
```

> **Typo safety:** If a structural `#Tag` is constructed in a module and never matched anywhere, the compiler emits a warning (`W_UNMATCHED_TAG`) to help catch spelling mistakes early.

## Closed Nominal ADTs and Recursive Trees

When a sum type represents a core domain model — or recurses into itself — wrap the variant set in a nominal `type` declaration. Construct and match values through the nominal wrapper (`Shape(#Circle(r))`, `Expr(#Add(l, r))`). Recursive nominal ADTs are automatically Perceus-boxed on the heap.

```blowfish adt.bf
use std::io

type Expr = [
    #Num(Int)
    | #Neg(Expr)
    | #Add(Expr, Expr)
]

fn eval(e: Expr) -> Int {
    match e {
        Expr(#Num(n)) => n
        Expr(#Neg(inner)) => 0 - eval(inner)
        Expr(#Add(lhs, rhs)) => eval(lhs) + eval(rhs)
    }
}

effect fn main() {
    let tree = Expr(#Add(Expr(#Num(10)), Expr(#Neg(Expr(#Num(3))))))
    io.println("result = {eval(tree)}")
}
```

```text output
result = 7
```

List every variant arm explicitly on domain ADTs instead of reaching for a catch-all `_` wildcard so adding a new case later produces a compile-time exhaustiveness check across your codebase.
