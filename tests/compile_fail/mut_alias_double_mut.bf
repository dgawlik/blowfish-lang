// @error E_MUT_ALIAS

fn swap_vecs(mut a: Vec[Int], mut b: Vec[Int]) {
    a.push(1)
    b.push(2)
}

fn bad() {
    let mut v = Vec.new[Int]()
    swap_vecs(mut v, mut v)
}
