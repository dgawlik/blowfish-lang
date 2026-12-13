// @error E_EFFECT_IN_PURE_FN

effect fn noisy() {
    io.println("hi")
}

fn pure_caller() {
    noisy()
}
