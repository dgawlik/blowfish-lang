# Nullability and Type Narrowing

Every Blowfish type `T` is non-null by default. Writing `T?` forms the flat nullable supertype (`T <: T?`, `Null <: T?`, and `T?? == T?`), replacing `Option[T]` with zero-overhead pointer niches for heap types and flow-sensitive smart-casts.

## Fallbacks, Optional Chaining and Smart-Casts

| Expression | Behavior when value is `null` |
| --- | --- |
| `x ?? fallback` | Evaluates and returns `fallback` (right-associative: `a ?? b ?? c`) |
| `x?.field` / `x?.method()` / `x?.0` | Short-circuits and produces `null` without calling the method |
| `if x != null { ... }` | Skips branch; inside the true branch `x` is narrowed to `T` |
| `if x == null { return ... }` | Narrows `x` to `T` for the rest of the enclosing block |

Assigning `x = null` drops `x`'s previous Perceus reference immediately and writes the `0x0` null sentinel.

```blowfish nullability.bf
use std::io

type Station = { name: Str, nickname: Str?, coords: (Int, Int)? }

fn display_name(s: Station) -> Str {
    s.nickname ?? s.name
}

fn nick_length(text: Str?) -> usize {
    if text == null { return 0 }
    text.len() // Narrowed to `Str` after early return
}

effect fn main() {
    let a = Station { name: "North Ridge", nickname: null, coords: null }
    let b = Station { ..a, nickname: "NR", coords: (59, 10) }

    io.println(display_name(a))
    io.println("len(a)={nick_length(a.nickname)} len(b)={nick_length(b.nickname)}")
    io.println("chain(a)={a.nickname?.len() ?? 0} lat(b)={b.coords?.0 ?? -1}")
}
```

```text output
North Ridge
len(a)=0 len(b)=2
chain(a)=0 lat(b)=59
```

## Smart-Cast Invalidation on `mut` Places

If a `mut` variable has been narrowed to `T`, any subsequent write to that variable (or passing it to a `mut` call) immediately **invalidates** the smart-cast back to `T?`. Bind an immutable local (`let stable = x`) when you need the narrowed value to stay valid across mutations.

```blowfish smart_cast.bf
use std::io

effect fn main() {
    let mut cached: Str? = "ready"
    if cached != null {
        let snapshot = cached        // Immutable `Str`
        cached = null                // Drops old RC and invalidates smart-cast on `cached`
        io.println("snapshot={snapshot} now={cached ?? "cleared"}")
    }
}
```

```text output
snapshot=ready now=cleared
```

> **`T?` vs `#Tag` variants:** Use `T?` when absence has one uniform meaning. Use tagged variants when callers must distinguish error causes or when `null` is itself a valid element (for example, `vec.try_get(i)` returns `[#Ok(T) | #OutOfBounds]` so `Vec[Int?]` never confuses a stored `null` with an out-of-bounds index). Never apply postfix `?` to `T?` — postfix `?` is strictly for `[#Ok(T) | ..r]` variants.
