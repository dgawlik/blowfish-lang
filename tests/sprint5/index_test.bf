use std::testing
type Bucket = { slot: Vec[Int] }
impl Index[Int] for Bucket {
    type Output = Vec[Int]
    fn index(self, i: Int) -> Vec[Int] { self.slot }
}
impl IndexMut[Int] for Bucket {
    fn index_set(mut self, i: Int, val: Vec[Int]) { self.slot = val }
    effect fn index_modify[R, e](mut self, i: Int, f: effect<e> fn(mut Vec[Int]) -> R) -> R {
        f(mut self.slot)
    }
}
fn read[T: Index[Int]](x: T) -> T::Output { x[0] }
fn get[T: Index[usize]](x: T) -> T::Output { x[0] }
fn test_modify() {
    let mut b = Bucket { slot: Vec.new[Int]() }
    b[0] = Vec.with_capacity[Int](4)
    let n = b.index_modify(0, fn(mut v) {
        v.push(11)
        v.len()
    })
    b[0].push(12)
    testing.assert_eq(b[0][1], 12)?
    testing.assert_eq(n, 1)?
    testing.assert_eq(b[0][0], 11)?
    testing.assert_eq(get(read(b)), 11)?
    #Ok(())
}
