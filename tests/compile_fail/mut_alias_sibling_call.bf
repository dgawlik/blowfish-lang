// @error E_MUT_ALIAS

fn push_with_arg(mut b: Bytes, _x: Int) {
    b.push(1)
}

fn bad() {
    let mut b = Bytes.new()
    push_with_arg(mut b, { b.push(2); 0 })
}
