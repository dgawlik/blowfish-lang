use std::mem::{Weak, RawVal}
use std::testing

type Node = { label: Str, parent?: Weak[RawVal[Node]] }

fn test_self_weak_edge() {
    let stats = testing.rc_stats(fn() {
        let mut cell = RawVal.alloc(Node { label: "first" })
        let w = Weak.new(cell)
        cell.write(Node { label: "second" + "!", parent: w })
        let link = cell.read().parent
    })
    testing.assert_eq(stats.sidecars_alloc, 1)?
    testing.assert_eq(stats.sidecars_freed, 1)?
    testing.assert_eq(stats.fbip_reuses, 1)?
    testing.assert_eq(stats.live_bytes, 0)?
    #Ok(())
}

fn test_dead_byte_views() {
    let mut buffer = Bytes.from("ab" + "cdef")
    let view = Weak.new(buffer.slice(1..4)?)
    let short = Weak.new(buffer.slice(1..3)?)
    let saved = hash(view)
    buffer.push(65)
    testing.assert(view.upgrade() == null)?
    testing.assert(not short.is_alive())?
    testing.assert(view != short)?
    testing.assert_eq(hash(view), saved)?
    testing.assert_eq(buffer.len(), 7)?
    #Ok(())
}

interface Size { fn size(self) -> usize }
impl Size for Str { fn size(self) -> usize { self.len() } }

fn dynamic_handle() -> Weak[dyn Size] {
    let item: dyn Size = "dead" + "!"
    Weak.new(item)
}

fn test_fat_values_in_vectors() {
    let item: dyn Size = "live" + "!"
    let mut list = Vec.new[Weak[dyn Size]]()
    list.push(dynamic_handle())
    list.push(Weak.new(item))
    let snapshot = list
    list.push(Weak.new(item))
    testing.assert(snapshot[0].upgrade() == null)?
    testing.assert_eq(list[1], list[2])?
    let found = snapshot[1].upgrade()
    testing.assert(found != null)?
    if found != null {
        testing.assert_eq(found.size(), 5)?
    }
    testing.assert_eq(item.size(), 5)?
    #Ok(())
}

fn test_many_independent_handles() {
    let mut cache = Vec.new[Weak[RawVal[Str]]]()
    for i in 0..2000 {
        let box = RawVal.alloc("value" + i.to_str())
        cache.push(Weak.new(box))
    }
    let old = cache
    cache.push(Weak.new(RawVal.alloc("extra")))
    for i in 0..2000 {
        testing.assert(old[i].upgrade() == null)?
        testing.assert_eq(old[i], cache[i])?
    }
    #Ok(())
}

fn test_identity_ignores_target_structure() {
    let owner = RawVal.alloc(fn() { 1 })
    let a = Weak.new(owner)
    let b = Weak.new(owner)
    testing.assert(a == b)?
    testing.assert_eq(hash(a), hash(b))?
    let root = RawVal.alloc(Node { label: "root" })
    let w = Weak.new(root)
    testing.assert_eq(hash(w), hash(Weak.new(root)))?
    #Ok(())
}
