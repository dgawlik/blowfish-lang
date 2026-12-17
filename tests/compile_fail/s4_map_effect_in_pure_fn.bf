// @error E_EFFECT_IN_PURE_FN
use std::io

fn pure_bad() -> [Int; 2] {
    [1, 2].map(effect fn(x: Int) -> Int {
        io.println(x)
        x + 1
    })
}
