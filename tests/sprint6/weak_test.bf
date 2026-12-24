use std::mem::{RawVal, Weak}
use std::testing

fn expired() -> Weak[RawVal[Str]] {
    let owner = RawVal.alloc("temporary" + " payload")
    Weak.new(owner)
}

fn test_dead_payload() {
    let w = expired()
    testing.assert(not w.is_alive())?
    testing.assert(w.upgrade() == null)?
    testing.assert_eq(w.to_str(), "<Weak: dead>")?
    #Ok(())
}

fn test_observer_and_alias() {
    let mut cell = RawVal.alloc(10)
    let w: Weak[RawVal[Int]] = Weak.new(cell)
    let copy = Weak.new(cell)
    testing.assert_eq(w, copy)?
    testing.assert_eq(hash(w), hash(copy))?
    testing.assert_eq(w.to_str(), "<Weak: alive>")?
    cell.write(20)
    let seen = w.upgrade() ?? RawVal.alloc(-1)
    testing.assert_eq(seen.read(), 20)?
    cell.write(30)
    testing.assert_eq(cell.read(), 30)?
    testing.assert_eq(seen.read(), 20)?
    testing.assert(copy.is_alive())?
    testing.assert_eq((copy.upgrade() ?? RawVal.alloc(-1)).read(), 20)?
    testing.assert_eq(seen.read(), 20)?
    #Ok(())
}

fn test_immortal() {
    let stats = testing.rc_stats(fn() {
        let w = Weak.new("literal")
        let s = w.upgrade() ?? "missing"
        let b = Weak.new(b"bytes")
        let payload = b.upgrade() ?? b""
    })
    testing.assert_eq(stats.allocs, 0)?
    testing.assert_eq(stats.sidecars_alloc, 0)?
    testing.assert_eq(Weak.new("literal").upgrade() ?? "", "literal")?
    testing.assert_eq(Weak.new(b"bytes").upgrade() ?? b"", b"bytes")?
    #Ok(())
}

fn test_bytes_view() {
    let bytes = ("ab" + "cdef").as_bytes()
    let slice_a = bytes.slice(1..4)
    let slice_b = bytes.slice(2..5)
    let a = Weak.new(slice_a)
    let b = Weak.new(slice_b)
    let c = Weak.new(slice_a)
    testing.assert(a != b)?
    testing.assert_eq(a, c)?
    testing.assert_eq(hash(a), hash(c))?
    testing.assert_eq(a.upgrade() ?? b"", b"bcd")?
    testing.assert_eq(b.upgrade() ?? b"", b"cde")?
    testing.assert_eq(slice_a, b"bcd")?
    testing.assert_eq(slice_b, b"cde")?
    testing.assert_eq(bytes.len(), 6)?
    #Ok(())
}

interface Named { fn name(self) -> Str }
impl Named for Str { fn name(self) -> Str { self } }

fn test_dynamic() {
    let x: dyn Named = "hello" + "!"
    let w: Weak[dyn Named] = Weak.new(x)
    let hit = w.upgrade()
    testing.assert(hit != null)?
    if hit != null {
        testing.assert_eq(hit.name(), "hello!")?
    }
    testing.assert_eq(x.name(), "hello!")?
    #Ok(())
}
