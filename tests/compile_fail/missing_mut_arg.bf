// @error E_MISSING_MUT_ARG

fn bump(mut x: Int) {
    x = x + 1
}

fn bad() {
    let mut n = 0
    bump(n)
}
