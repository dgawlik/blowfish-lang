use std::testing
extern "rust" from "bridge" {
    effect fn stamp(mut s: Str, mut b: Bytes)
    effect fn extract(result: [#Ok(Str) | #Err(Str)]) -> Str
    effect fn greet(s: Str) -> Str
    effect fn reverse(b: Bytes) -> Bytes
    effect fn result(s: Str) -> [#Ok(Str) | #Err(Str)]
}
effect fn test_buffers() {
    let b = Bytes.from("!abc!")
    for i in 0..5000 {
        let mut s = greet("world")
        let old = s
        let mut view = b.slice(1..4)?
        stamp(mut s, mut view)
        testing.assert(view == b"abc!")?
        testing.assert(old == "Hello world")?
        testing.assert(s == "Hello world!")?
        testing.assert(extract(result("abc")) == "ABC")?
        testing.assert(extract(result("")) == "empty")?
        testing.assert(greet("world") == "Hello world")?
        testing.assert(reverse(b.slice(1..4)?) == Bytes.from("cba"))?
        testing.assert(result("abc") == #Ok("ABC"))?
        testing.assert(result("") == #Err("empty"))?
    }
    #Ok(())
}
