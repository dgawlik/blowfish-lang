// @error E_MUT_ALIAS

fn bad() {
    let mut v = Vec.new[Int]()
    v.push(1)
    v[0] = { v.push(2); 99 }
}
