# Performance, IR Inspection and Optimization

Blowfish compiles straight to native machine code through Cranelift, and lets you inspect every compiler stage — AST, typed HIR, Perceus RC/FBIP IR, Cranelift CLIF, and final assembly — directly from the CLI.

## Inspecting Compiler Stages (`bf dump`)

Save `sum.bf` and inspect how Blowfish lowers a tight loop with zero heap allocations:

```blowfish sum.bf
use std::io

fn sum(limit: Int) -> Int {
    let mut total = 0
    for n in 1..=limit {
        total = total + n
    }
    total
}

effect fn main() {
    io.println(sum(100))
}
```

```text output
5050
```

```powershell
bf dump hir sum.bf --fn sum
bf dump perceus sum.bf --fn sum --pass post-fbip
bf dump clif sum.bf --fn sum --pass post-opt
bf build sum.bf --release -o sum.exe
```

`bf dump perceus` supports `--pass=pre-rc|post-borrow|post-rc|post-fbip`, and `bf dump clif` supports `--pass=pre-opt|post-opt` (plus `--json` for tooling).

## Practical Performance Habits

1. **Release builds & overflow mode:** Use `bf build --release` for Cranelift optimizations and wrapping integer arithmetic (add `--checked-overflow` if you want checked integer traps in release too).
2. **Preallocate buffers and vectors:** Use `Vec.with_capacity[T](n)` and `Buffer.with_capacity(n)` inside hot loops. Build large strings incrementally in a `Buffer` and call `out.to_str_utf8()` once rather than concatenating `s = s + part` in a loop.
3. **Avoid pinning oversized buffers:** `Array[u8].slice(range)` copies only the requested sub-range into a compact `Array[u8]`, so small extracted keys never keep multi-megabyte input blocks alive.
4. **Drop snapshots before mutating:** Finish reading aliases before modifying a `mut` array, collection, or record so Perceus keeps `header == 1` and reuses memory in place via FBIP tokens (verify with `testing.rc_stats` and `bf dump perceus`).
5. **Isolate worker state & bound mailboxes:** Give each `spawn(inbox, cap: N)` worker its own local accumulator and send coarse `Array[u8]` chunks over a bounded mailbox rather than tiny per-line messages.
6. **Keep exact hot math in integers:** Accumulating scaled integers (such as tenths of a degree) avoids float parsing and rounding overhead on tight loops.
