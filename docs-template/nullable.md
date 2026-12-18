# Nullability and type narrowing

A nickname may be absent without anything having gone wrong. Write `Str?` to allow either a string or `null`. An empty string is still a present string.

## Supply a fallback

```blowfish nickname.bf
use std::io

type Station = { name: Str, nickname: Str? }

fn label(station: Station) -> Str {
    station.nickname ?? station.name
}

fn length(text: Str?) -> usize {
    if text != null { text.len() } else { 0 }
}

effect fn main() {
    let a = Station { name: "North Ridge", nickname: null }
    let b = Station { ..a, nickname: "NR" }
    io.println(label(a))
    io.println(length(b.nickname))
    io.println(a.nickname?.len() ?? 0)
}
```

```text output
North Ridge
2
0
```

| Expression | What happens when the value is absent? |
| --- | --- |
| `name ?? fallback` | Evaluate and return the fallback |
| `name?.len()` | Skip the method call and produce `null` |
| `if name != null { ... }` | Skip the block |

Inside the true branch of `length`, the compiler knows `text` is a `Str`. This is **flow-sensitive narrowing**. No cast is needed. A reassignment or mutable call that could change the tested location can invalidate the proof. If you need a stable value across an update, bind it to a new immutable local first.

## Missing field or missing value?

`nickname: Str?` requires a field in the record and permits a null value. A field declared `nickname?: Str` can be omitted from construction. Keeping the two spellings distinct helps when designing an API where callers often omit optional data.

## Pick the right kind of absence

Use `T?` when every absence has the same meaning. Use [tagged variants](variants.md) when a caller must distinguish a missing key, invalid text or a failed read. The postfix `?` on a result expression has a different job, explained in [the next chapter](errors.md).

**Try it.** Set `nickname` to `""` and print `label` between brackets. The fallback runs only for `null`.
