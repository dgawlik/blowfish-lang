// @error E_IMMUTABLE_MUT_METHOD

fn bad() {
    let v = Vec.new[Int]()
    v.push(1)
}
