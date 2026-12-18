# Tagged variants and pattern matching

Sometimes a reading is present, sometimes a station is offline, and sometimes its sensor has failed. A tag records which case occurred. Its payload holds the data for just that case.

## Match every possibility

```blowfish status.bf
use std::io

alias Status = [#Reading(Int) | #Offline | #Fault(Str)]

fn explain(status: Status) -> Str {
    match status {
        #Reading(n) => "Reading: {n}"
        #Offline => "No connection"
        #Fault(reason) => "Sensor fault: {reason}"
    }
}

effect fn main() {
    io.println(explain(#Reading(0)))
    io.println(explain(#Offline))
    io.println(explain(#Fault("battery")))
}
```

```text output
Reading: 0
No connection
Sensor fault: battery
```

`#Reading(0)` is a genuine reading. It stays distinct from `#Offline`. A tag without a payload needs no parentheses. The names `n` and `reason` exist only in their respective arms.

`alias` names the structural set of alternatives. Use `type` for a nominal sum when different domains must remain distinct. A record combines fields together. A variant selects one alternative at a time.

## Narrow the remaining alternatives

```blowfish retry.bf
use std::io

alias Result = [#Ok(Int) | #Busy | #Broken]

fn recovery(problem: [#Busy | #Broken]) -> Str {
    match problem {
        #Busy => "retry later"
        #Broken => "replace sensor"
    }
}

fn display(result: Result) -> Str {
    match result {
        #Ok(n) => "value {n}"
        other => recovery(other)
    }
}

effect fn main() {
    io.println(display(#Busy))
}
```

```text output
retry later
```

After the first arm, `other` can only carry the two remaining tags. That smaller set fits `recovery`. This is **variant narrowing**. It is particularly useful when several functions agree on error tags but handle different success values.

Use `_` to discard a value intentionally. Use `if let #Ok(n) = result { ... }` when you only need one case. A wildcard can hide future additions, so list each case when every new status deserves a decision.

**Try it.** Add `#Maintenance` to `Status`. Update `explain` to keep the match exhaustive.
