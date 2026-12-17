use std::mem::{Weak, RawVal}
use std::testing

fn watch[T](value: T) -> Weak[T] { Weak.new(value) }

fn test_weak_in_containers() {
    let owner = RawVal.alloc("a" + "b")
    let w = watch(owner)
    let mut keys = Map.new[Weak[RawVal[Str]], Int]()
    keys.insert(w, 42)
    let mut entries = Vec.new[Weak[RawVal[Str]]?]()
    entries.push(w)
    entries.push(null)
    let old = entries
    entries.push(w)
    testing.assert_eq(entries.len(), 3)?
    testing.assert(old[1] == null)?
    let saved = old[0] ?? w
    testing.assert_eq(keys[saved], 42)?
    testing.assert_eq((saved.upgrade() ?? RawVal.alloc("")).read(), "ab")?
    testing.assert_eq(owner.read(), "ab")?
    #Ok(())
}

fn test_collection_detach() {
    let mut v = Vec.with_capacity[Str](4)
    v.push("a" + "b")
    let w = Weak.new(v)
    v.push("next")
    testing.assert(not w.is_alive())?
    testing.assert_eq(v.len(), 2)?
    let mut m = Map.new[Str, Str]()
    m.insert("key", "a" + "b")
    let old = Weak.new(m)
    let snapshot = old.upgrade() ?? Map.new[Str, Str]()
    m.insert("key", "next")
    testing.assert(old.is_alive())?
    testing.assert_eq(snapshot["key"], "ab")?
    testing.assert_eq(m["key"], "next")?
    #Ok(())
}

fn test_dead_identity() {
    let mut keys = Map.new[Weak[Str], Str]()
    let s = "same" + " contents"
    let t = "same" + " contents"
    let a = Weak.new(s)
    let b = Weak.new(s)
    let other = Weak.new(t)
    keys.insert(a, "found")
    let h = hash(a)
    testing.assert_eq(s, t)?
    testing.assert(not a.is_alive())?
    testing.assert(a != other)?
    testing.assert_eq(a, b)?
    testing.assert_eq(hash(b), h)?
    testing.assert_eq(keys[b], "found")?
    #Ok(())
}

fn test_unrelated_box_reuse() {
    let first = RawVal.alloc(1)
    let old = Weak.new(first)
    let next = RawVal.alloc(first.read() + 1)
    testing.assert(old.upgrade() == null)?
    testing.assert_eq(next.read(), 2)?
    #Ok(())
}

fn test_one_sidecar_many_writes() {
    let stats = testing.rc_stats(fn() {
        let mut cell = RawVal.alloc(0)
        let w = Weak.new(cell)
        for i in 0..10000 {
            let other = Weak.new(cell)
            cell.write(i)
            let current = other.upgrade()
        }
        let last = w.upgrade()
        let n = cell.read()
    })
    testing.assert_eq(stats.sidecars_alloc, 1)?
    testing.assert_eq(stats.sidecars_freed, 1)?
    testing.assert_eq(stats.fbip_reuses, 10000)?
    testing.assert_eq(stats.live_bytes, 0)?
    #Ok(())
}

fn test_nested_weak_and_closure() {
    let s = "capture" + "!"
    let w = Weak.new(s)
    let f = fn() { w.upgrade() ?? "" }
    let holder = RawVal.alloc(w)
    testing.assert_eq(f(), s)?
    testing.assert_eq(holder.read(), w)?
    testing.assert_eq(f(), "")?
    #Ok(())
}

alias Observer[T] = Weak[RawVal[T]]?

fn observed[T](x: RawVal[T]) -> Observer[T] {
    Weak.new(x)
}

fn test_generic_observer() {
    let source = RawVal.alloc("generic" + "!")
    let w: Observer[Str] = observed(source)
    testing.assert(w != null)?
    if w != null {
        let hit = w.upgrade() ?? RawVal.alloc("")
        testing.assert_eq(hit.read(), "generic!")?
    }
    testing.assert_eq(source.read(), "generic!")?
    #Ok(())
}
