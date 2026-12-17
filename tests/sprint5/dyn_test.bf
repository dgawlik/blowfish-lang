use std::testing
use std::meta

interface Measure {
    fn size(self) -> usize
}
interface Inspect: Measure {
    fn ok(self) -> Bool { self.size() > 0 }
}
impl Measure for Str {
    fn size(self) -> usize { self.len() }
}
impl Inspect for Str {}

fn test_super_and_multiple_bounds() {
    let v: dyn (Inspect + Hashable + Display) = "hello" + "!"
    testing.assert_eq(v.size(), 6)?
    testing.assert(v.ok())?
    testing.assert_eq(v.hash(), hash("hello!"))?
    testing.assert_eq(v.to_str(), "hello!")?
    testing.assert_eq(meta.name(v), "Str")?
    #Ok(())
}
fn test_lazy_static_meta() {
    let stats = testing.rc_stats(fn() {
        for i in 0..1000 {
            let item = meta.info[Inspect]()
            let name = meta.type_name(i)
        }
    })
    testing.assert_eq(stats.allocs, 0)?
    #Ok(())
}

type Counter = { value: Int }
interface Count {
    fn bump(mut self, by: Int) -> Int
    fn current(self) -> Int
}
impl Count for Counter {
    fn bump(mut self, by: Int) -> Int {
        self.value = self.value + by
        self.value
    }
    fn current(self) -> Int { self.value }
}
fn test_mutable_object_snapshot() {
    let mut list = Vec.new[dyn Count]()
    list.push(Counter { value: 1 })
    let old = list
    for i in 0..1000 {
        let n = list[0].bump(1)
        testing.assert_eq(n, i + 2)?
    }
    testing.assert_eq(list[0].current(), 1001)?
    testing.assert_eq(old[0].current(), 1)?
    testing.assert_eq(meta.name(list[0]), "Counter")?
    #Ok(())
}
