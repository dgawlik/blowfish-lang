use std::testing
type Key = { id: Int, label: Str }
impl Eq for Key {
    fn eq(self, other: Self) -> Bool { self.id == other.id }
}
impl Hashable for Key {
    fn hash(self) -> u64 { hash(self.id) }
}
impl Display for Key {
    fn to_str(self) -> Str { self.label }
}
impl Ord for Key {
    fn cmp(self, other: Self) -> [#Less | #Equal | #Greater] {
        if self.id < other.id { #Less } else if self.id == other.id { #Equal } else { #Greater }
    }
}
impl Index[Int] for Key {
    type Output = Int
    fn index(self, idx: Int) -> Int { self.id + idx }
}
fn test_standard() {
    let a = Key { id: 2, label: "a" }
    let b = Key { id: 2, label: "b" }
    let c = Key { id: 3, label: "c" }
    testing.assert(a == b)?
    testing.assert(a != c)?
    testing.assert(a < c)?
    testing.assert(a >= b)?
    testing.assert_eq(hash(a), hash(b))?
    testing.assert_eq("{a}", "a")?
    testing.assert_eq(to_str(b), "b")?
    testing.assert_eq(c[2], 5)?
    #Ok(())
}

fn lower[T: Ord](a: T, b: T) -> Bool { a < b }
fn put[T: IndexMut[usize]](mut v: T, elem: T::Output) { v[0] = elem }
fn test_standard_bounds() {
    let a = Key { id: 1, label: "a" }
    let b = Key { id: 2, label: "b" }
    testing.assert(lower(a, b))?
    testing.assert(lower(1, 2))?
    testing.assert(lower("abc", "bcd"))?
    let mut xs = Vec.new[Int]()
    xs.push(1)
    put(mut xs, 40)
    xs.index_set(0, xs[0] + 2)
    testing.assert_eq(xs.index(0), 42)?
    #Ok(())
}
