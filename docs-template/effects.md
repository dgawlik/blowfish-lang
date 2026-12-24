# Effect System and Error Handling

Blowfish separates **side effects** (tracked in the function signature by `effect`) from **recoverable errors** (pure structural variant values propagated with postfix `?`).

## Purity by Default, `effect fn` and Capability Ceilings

A plain `fn` is guaranteed pure (`<>`) — calling any `effect fn` from a pure `fn` is a compile-time error (`E_EFFECT_IN_PURE_FN`). Local `let mut` counters and buffers remain pure. Marking a function `effect fn` lets the compiler infer its exact effect row over eight built-in tags, while explicit ceilings (`effect<io, fs> fn`) constrain what the function and its callees may touch.

| Effect tag | Operations covered |
| --- | --- |
| `io` | `std::io` (`println`, `eprintln`, `print`, `read_line`, `env_get`, `exit`) |
| `fs` | `std::fs` and `File` handles |
| `net` | `std::net`, `std::http` network calls, `TcpStream` / `TcpListener` / `UdpSocket` |
| `proc` | `std::proc::spawn` and `ChildProcess` handles |
| `time` | `std::time` (`now`, `monotonic`, `sleep`) |
| `rand` | `std::rand` OS entropy and randomness |
| `conc` | `spawn` / `try_spawn`, `Thread`, `Inbox`, `Reply` |
| `ffi` | Calls to imported `extern "C"` and `extern "rust"` functions |

## Higher-Order Effect Polymorphism

Combinators such as `.map`, `.filter`, `.fold`, and `Thread.ask` are effect-polymorphic: passing a pure `fn(...)` keeps the call pure, while passing an `effect fn(...)` propagates its effects into the enclosing function.

```blowfish effects_demo.bf
use std::io

fn double_all(nums: [Int; 3]) -> [Int; 3] {
    nums.map(fn(x) { x * 2 })
}

effect<io> fn log_all(nums: [Int; 3]) {
    let _ = nums.map(effect fn(x) { io.println("item={x}") })
}

effect fn main() {
    log_all(double_all([2, 4, 6]))
}
```

```text output
item=4
item=8
item=12
```

## Recoverable Errors with Postfix `?` and `main` Return Rules

Postfix `?` operates strictly on `[#Ok(T) | ..r]` variants: it unwraps `#Ok(v)` and forwards every other tag directly into the enclosing function's return row. Two `?` sites forwarding the same tag name must unify their payload types, so prefer descriptive tag names (`#InvalidInt(Str)`, `#OutOfRange(Int)`).

An `app` entry point `main` may be pure (`fn main`) or effectful (`effect fn main`), optionally take `(args: Array[Str])`, and return `Unit`, `Never`, `i32`/`Int` (exit code `0..=99`), or `[#Ok(()) | ..]` (unhandled error variants print to `stderr` and exit `1`). Reserve `panic(msg)` for broken internal invariants (aborts immediately with exit `101`).

```blowfish errors_demo.bf
use std::io

fn parse_port(raw: Str) {
    if raw == "" { return #Empty }
    let value = Int.parse(raw)?
    if value < 1 or value > 65535 {
        #OutOfRange(value)
    } else {
        #Ok(value)
    }
}

effect fn main() {
    for raw in ["80", "", "abc", "70000"] {
        let msg = match parse_port(raw) {
            #Ok(p) => "connect :{p}"
            #Empty => "missing port"
            #InvalidInt(s) => "bad digits: {s}"
            #OutOfRange(n) => "out of range: {n}"
        }
        io.println(msg)
    }
}
```

```text output
connect :80
missing port
bad digits: abc
out of range: 70000
```
