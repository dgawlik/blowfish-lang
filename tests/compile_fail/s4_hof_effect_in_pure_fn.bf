// @error E_EFFECT_IN_PURE_FN
use std::io

effect fn apply(f: effect fn(Int) -> Int, x: Int) -> Int {
    f(x)
}

fn pure_bad() -> Int {
    apply(effect fn(n: Int) -> Int {
        io.println(n)
        n + 1
    }, 5)
}
