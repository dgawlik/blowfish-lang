use std::testing
use std::mem::{Weak, RawVal}

type Bundle = { first: Vec[Str], second: Map[Str, Array[u8]], weak: Weak[RawVal[Str]] }

effect fn test_composite_return() {
    let source = RawVal.alloc("referent" + "!")
    let mut list = Vec.new[Str]()
    list.push("item" + "!")
    let mut map = Map.new[Str, Array[u8]]()
    map.insert("key", ("ab" + "cdef").as_bytes())
    let packet = Bundle { first: list, second: map, weak: Weak.new(source) }
    let worker = spawn { packet }
    let got = worker.try_join()?
    testing.assert_eq(got.first[0], "item!")?
    testing.assert_eq(got.second["key"], b"abcdef")?
    testing.assert_eq((got.weak.upgrade() ?? RawVal.alloc("")).read(), source.read())?
    testing.assert_eq(packet.first.len(), 1)?
    #Ok(())
}

interface Named { fn name(self) -> Str }
impl Named for Str { fn name(self) -> Str { self } }

effect fn test_dynamic_and_closure_capture() {
    let obj: dyn Named = "hello" + "!"
    let name = fn() { obj.name() }
    let w = spawn { name() }
    testing.assert_eq(w.join(), name())?
    let weak = Weak.new(obj)
    let other = spawn {
        let v = weak.upgrade()
        if v != null { v.name() } else { "" }
    }
    testing.assert_eq(other.join(), obj.name())?
    #Ok(())
}

effect fn test_mailbox_bytes_views() {
    let bytes = ("abc" + "def").as_bytes()
    let w: Thread[Array[u8], Array[u8]] = spawn(q) {
        match q.recv() {
            #Msg(data) => {
                let mut copy = Buffer.from(data)
                copy.push(33)
                copy.to_array()
            }
            #Closed => b""
        }
    }
    w.send(bytes.slice(1..4))?
    testing.assert_eq(w.join(), b"bcd!")?
    testing.assert_eq(bytes, b"abcdef")?
    #Ok(())
}

effect fn test_weak_expires_across_mailbox() {
    let worker = spawn(q) {
        let mut previous: Weak[Str]? = null
        loop {
            match q.recv() {
                #Msg(#Remember(w, reply)) => {
                    previous = w
                    let _ = reply.send(())
                }
                #Msg(#Check(r)) => {
                    let mut alive = false
                    let saved = previous
                    if saved != null { alive = saved.is_alive() }
                    let _ = r.send(alive)
                }
                #Closed => break ()
            }
        }
    }
    let owner = "weak" + "!"
    let weak = Weak.new(owner)
    worker.ask(fn(r) { #Remember(weak, r) })?
    testing.assert_eq(worker.ask(fn(r) { #Check(r) }), #Ok(true))?
    testing.assert_eq(owner, "weak!")?
    testing.assert_eq(worker.ask(fn(r) { #Check(r) }), #Ok(false))?
    worker.close()
    worker.join()
    #Ok(())
}
