extern "rust" from "bridge" {
    effect fn greet(s: Str) -> Str
    effect fn reverse(b: Bytes) -> Bytes
    effect fn result(s: Str) -> [#Ok(Str) | #Err(Str)]
    effect fn maybe(x: Int?) -> Int?
    effect fn explode()
}
extern "rust" from "unicode-ident" {
    effect fn is_xid_start(c: Char) -> Bool
}

effect fn main(args: Vec[Str]) {
    if args.len() > 0 { explode() }
    io.println(greet("world"))
    io.println(reverse(Bytes.from("abc")))
    io.println(result("hello"))
    io.println(result(""))
    io.println(maybe(41) ?? 0)
    io.println(maybe(null) ?? 7)
    io.println(is_xid_start('a'))
}
