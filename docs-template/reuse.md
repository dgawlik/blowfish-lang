# In-place reuse and weak references

A long-running program may create many short-lived values. Two useful questions are whether updates can reuse old storage and whether an observer should keep storage alive.

## Functional but in place

**FBIP** stands for *functional but in place*. The program describes a value update. When the old storage is uniquely owned and compatible with the new layout, the compiler or runtime can reuse it. Copy-on-write preserves the old value when sharing prevents reuse.

```blowfish reuse_test.bf
use std::mem::RawVal
use std::testing

fn test_unique_updates() {
    let mut total = RawVal.alloc(0)
    let stats = testing.rc_stats(fn() {
        for n in 1..=4 {
            total.write(total.read() + n)
        }
    })
    testing.assert_eq(total.read(), 10)?
    testing.assert_eq(stats.allocs, 0)?
    testing.assert(stats.fbip_reuses >= 4)?
    #Ok(())
}
```

Run `bf test reuse_test.bf --check-leaks`. The initial box is allocated **before** the measured region. `testing.rc_stats` is a compiler-recognized measurement block. It can measure updates to outer locals, unlike an ordinary escaping closure. These allocation assertions describe the current implementation and belong in a performance test.

For an ordinary integer sum, prefer a local `let mut total = 0`. This example uses `RawVal` specifically to make heap reuse observable.

## Observe without extending lifetime

```blowfish observer.bf
use std::io
use std::mem::{RawVal, Weak}

fn observe() -> Weak[RawVal[Int]] {
    let owner = RawVal.alloc(42)
    Weak.new(owner)
}

effect fn main() {
    let observer = observe()
    let strong = observer.upgrade()
    if strong != null {
        io.println(strong.read())
    } else {
        io.println("expired")
    }
}
```

```text output
expired
```

The only strong owner disappears in `observe`. Keeping a `Weak` handle preserves the ability to ask about the allocation without keeping the payload alive. An upgrade returns a nullable strong reference. Bind the upgrade once and use that result. A separate `is_alive()` check cannot keep the target alive until the next instruction.

A weak observer tracks a particular allocation. If copy-on-write creates a different allocation, the observer stays with the original. Avoid using a string literal to demonstrate expiration because literal storage can be immortal.

**Try it.** Create the box in `main` and use the owner again after the upgrade. Now the strong owner must remain live during the upgrade.
