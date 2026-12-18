# Effects and recoverable errors

Ask two independent questions about a function. Can it interact with the outside world? Can it return an unsuccessful result? Parsing an integer can fail while remaining pure. Printing the parsed integer has an effect even when the value is valid.

## Forward an error with ?

```blowfish port.bf
use std::io

fn port(raw: Str) {
    if raw == "" { return #Empty }
    let value = Int.parse(raw)?
    if value < 1 or value > 65535 {
        #OutOfRange(value)
    } else {
        #Ok(value)
    }
}

effect fn main() {
    for input in ["80", "", "abc", "70000"] {
        let message = match port(input) {
            #Ok(n) => "connect to {n}"
            #Empty => "missing port"
            #InvalidInt(text) => "invalid digits: {text}"
            #OutOfRange(n) => "out of range: {n}"
        }
        io.println(message)
    }
}
```

```text output
connect to 80
missing port
invalid digits: abc
out of range: 70000
```

On `#Ok(n)`, the postfix `?` evaluates to `n`. On another tag, it returns that tag and payload from `port` immediately. The compiler infers a result that includes `#InvalidInt(Str)` alongside the alternatives written explicitly. This ability to forward additional cases is a use of variant rows.

A caller can propagate again or use `match` to recover. Handle the error where you know what action makes sense. For configuration input that might mean asking for a new value. For a batch job it might mean reporting the row and stopping.

## Set an effect boundary

```blowfish boundary.bf
use std::io

fn answer() -> Int { 6 * 7 }

effect<io> fn report(value: Int) {
    io.println("Result: {value}")
}

effect fn main() {
    report(answer())
}
```

```text output
Result: 42
```

An ordinary `fn` promises purity. `effect fn` permits effects inferred from the body and its calls. The explicit list in `effect<io>` limits what `report` may do. Adding a file operation would need the `fs` capability as well. See [auditing](audit.md) for a package-wide view.

An effectful entry point can end with `#Ok(())` after several uses of `?`. An unhandled error variant from `main` is printed to standard error and yields exit status 1. Reserve a panic for an invariant your own code has broken.

**Try it.** Add tests for 1, 65535 and 65536. The most useful cases often sit on either side of a boundary.
