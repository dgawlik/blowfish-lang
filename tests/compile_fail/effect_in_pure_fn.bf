// @error E_EFFECT_IN_PURE_FN

fn pure_cannot_print(x: Int) -> Int {
    io.println(x)
    x + 1
}
