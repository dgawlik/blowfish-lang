use std::json
use std::json::{ToJson, FromJson, Json}
use std::meta
use std::testing

alias Person = { name: Str, age: Int, nick: Str?, active: Bool }
alias Team = { members: Vec[Person], score: f64, leader: Person? }

fn names[T]() -> Array[Str] { meta.field_names[T]() }

fn test_structural_json_round_trip() {
    let v: Person = {name: "Tom", age: 12, nick: null, active: true}
    testing.assert_eq(meta.field_count[Person](), 4)?
    let keys = names[Person]()
    testing.assert_eq(keys.len(), 4)?
    testing.assert_eq(keys[0], "active")?
    testing.assert_eq(keys[3], "nick")?
    let s = json.encode(v)
    testing.assert_eq(s, "\{\"active\":true,\"age\":12,\"name\":\"Tom\",\"nick\":null}")?
    testing.assert_eq(json.from_json[Person](json.to_json(v))?, v)?
    testing.assert_eq(json.decode_bytes[Person](json.encode_pretty(v, 2).as_bytes())?, v)?
    let w = json.decode[Person](s)?
    testing.assert_eq(w, v)?
    // Unordered input, extra keys, and an omitted nullable field.
    let other = json.decode[Person]("\{\"junk\":1,\"age\":12,\"name\":\"Tom\",\"active\":true}")?
    testing.assert_eq(other, v)?
    let mut members = Vec.new[Person]()
    members.push(v)
    members.push({name: "Łódź\n🐡", nick: "a\"b", age: -12, active: false})
    let team: Team = {score: 2.5, members: members, leader: v}
    let tree = json.to_value(team)?
    testing.assert_eq(json.from_value[Team](tree)?, team)?
    testing.assert_eq(json.decode[Team](json.try_encode(team)?)?, team)?
    #Ok(())
}

fn test_structural_json_checked_numbers() {
    let value: { a: u8, b: i16, c: f32, d: u64, e: usize } = {a: 255, b: -12, c: 1.5, d: 42, e: 5}
    let text = json.try_encode(value)?
    let copy = json.decode[{ a: u8, b: i16, c: f32, d: u64, e: usize }](text)?
    testing.assert_eq(copy, value)?
    let huge: u64 = 18446744073709551615
    match json.try_encode(huge) {
        #Ok(_) => { return testing.fail("overflow was accepted") }
        #JsonError(_) => ()
    }
    #Ok(())
}

fn rejects[T](text: Str, message: Str) -> [#Ok(()) | #Fail(Str)] {
    match json.decode[T](text) {
        #Ok(_) => testing.fail("expected JSON error")
        #JsonError(e) => testing.assert_eq(e, message)
    }
}

fn test_structural_json_errors() {
    rejects[Person]("null", "expected object")?
    rejects[Person]("\{}", "missing field active")?
    rejects[Person]("\{\"active\":null}", "active: expected boolean")?
    rejects[Team]("\{\"members\":[\{\"active\":true,\"age\":\"oops\"}]}", "members: [0]: age: expected integer")?
    rejects[u8]("256", "number out of range")?
    rejects[u8]("-1", "number out of range")?
    rejects[i8]("-129", "number out of range")?
    rejects[f32]("1e39", "number out of range")?
    #Ok(())
}

alias Products = { pair: (Int, Str), values: [Str; 3] }

fn test_structural_json_products() {
    let value: Products = {pair: (1, "test"), values: ["x", "y", "z"]}
    let text = json.try_encode(value)?
    testing.assert_eq(json.decode[Products](text)?, value)?
    rejects[(Int, Str)]("[1]", "expected 2 elements")?
    rejects[[Int; 2]]("[1,2,3]", "expected 2 elements")?
    rejects[[Int; 2]]("[1,null]", "[1]: expected integer")?
    #Ok(())
}

fn test_structural_json_stress() {
    // Successful and partially constructed values share the same cleanup paths
    // as handwritten code, including a failure after an owned string.
    for i in 1..2000 {
        let v = i.trunc_to_f64() / 17.0
        let record = { text: "value {i}", reading: v }
        let decoded = json.decode[{ text: Str, reading: f64 }](json.try_encode(record)?)?
        testing.assert_eq(record, decoded)?
        rejects[{ a: Str, z: Bool }]("\{\"a\":\"kept\",\"z\":0}", "z: expected boolean")?
    }
    let mut many = Vec.with_capacity[Int](4096)
    for i in 0..4096 { many.push(i) }
    testing.assert_eq(json.decode[Vec[Int]](json.try_encode(many)?)?, many)?
    #Ok(())
}

fn test_structural_json_boundaries() {
    rejects[Vec[Int]]("false", "expected array")?
    rejects[Bool?]("0", "expected boolean")?
    rejects[Int]("1.0", "expected integer")?
    rejects[Int]("9223372036854775808", "expected integer")?
    testing.assert_eq(json.decode[Int]("-9223372036854775808")?, -9223372036854775808)?
    testing.assert_eq(json.decode[Int]("9223372036854775807")?, 9223372036854775807)?
    testing.assert_eq(json.decode[Str?]("null")?, null)?
    testing.assert_eq(json.decode[Str?]("\"x\"")? ?? "", "x")?
    let v: { x: Int, note?: Str } = json.decode[{ x: Int, note?: Str }]("\{\"x\":42}")?
    testing.assert_eq(v.note, null)?
    let subnormal = json.decode[f64]("5e-324")?
    testing.assert(subnormal > 0.0)?
    testing.assert_eq(json.decode[f64](json.try_encode(subnormal)?)?, subnormal)?
    let largest = json.decode[f64]("1.7976931348623157e308")?
    testing.assert_eq(json.decode[f64](json.try_encode(largest)?)?, largest)?
    match json.try_encode(1.0 / 0.0) {
        #Ok(_) => { return testing.fail("non-finite number accepted") }
        #JsonError(_) => ()
    }
    match json.decode[Person]("\{") {
        #Ok(_) => { return testing.fail("invalid JSON accepted") }
        #JsonError(_) => ()
    }
    #Ok(())
}

opaque type Id = Int
impl ToJson for Id {
    fn to_json(self) -> Json { json.int_val(self.inner() + 1) }
}
impl FromJson for Id {
    fn from_json(val: Json) -> [#Ok(Self) | #JsonError(Str)] {
        let n = json.from_json[Int](val)?
        #Ok(Id(n - 1))
    }
}
fn test_json_custom_opaque() {
    testing.assert_eq(json.encode(Id(41)), "42")?
    testing.assert_eq((json.decode[Id]("42")?).inner(), 41)?
    #Ok(())
}

alias Event = [#Idle | #Text(Str) | #Pair(Int, Str)]
type Shape = [#Point(Int, Int) | #Blank]
type Key = Int
type Packet = { data: Array[u8], key: Key, event: Event }

fn test_json_tags() {
    let event: Event = #Pair(9, "xyz")
    let packet = Packet { data: b"\x00\xFF", key: Key(32), event: event }
    let text = json.encode(packet)
    testing.assert_eq(json.decode[Packet](text)?, packet)?
    let empty: Event = #Idle
    testing.assert_eq(json.encode(empty), "\{\"Idle\":null}")?
    testing.assert_eq(json.decode[Event](json.encode(empty))?, empty)?
    rejects[Event]("\{\"Bad\":null}", "unknown variant tag")?
    rejects[Event]("\{\"Idle\":false}", "expected null")?
    rejects[Event]("\{}", "expected a single variant tag")?
    rejects[Array[u8]]("[256]", "[0]: number out of range")?
    rejects[Buffer]("[256]", "[0]: number out of range")?
    let shape = Shape(#Point(2, 4))
    testing.assert_eq(json.decode[Shape](json.encode(shape))?, shape)?
    #Ok(())
}

type Tree = [#Leaf(Str) | #Node(Tree, Tree)]

fn test_recursive_json() {
    let a = Tree(#Leaf("first"))
    let tree = Tree(#Node(a, Tree(#Node(a, a))))
    let s = json.encode(tree)
    testing.assert_eq(json.decode[Tree](s)?, tree)?
    #Ok(())
}

alias Widths = { a: i8, b: i32, c: i128, d: isize, e: u16, f: u32, g: u128 }

fn test_json_integer_widths() {
    let v: Widths = {a: -128, b: 123, c: -1, d: 23, e: 65535, f: 12, g: 999}
    let s = json.encode(v)
    let w = json.decode[Widths](s)?
    testing.assert_eq(w, v)?
    #Ok(())
}

fn test_json_identity() {
    let arr = json.parse("[1,true]")?
    testing.assert_eq(json.encode(arr),"[1,true]")?
    let r = json.decode[Json]("1")?
    testing.assert_eq(json.as_int(r) ?? 0,1)?
    #Ok(())
}

fn test_json_empty_array() {
    let a = json.decode[[Int; 0]]("[]")?
    testing.assert_eq(json.encode(a),"[]")?
    let r = json.decode[{ a: [Int; 0] }]("\{\"a\":[]}")?
    testing.assert_eq(json.encode(r), "\{\"a\":[]}")?
    #Ok(())
}
