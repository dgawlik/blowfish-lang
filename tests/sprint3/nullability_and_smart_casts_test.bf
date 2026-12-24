//! Sprint 3 Nullability (`T?`), Flat Nullability (`T?? == T?`), `0x0` Niche vs Tagged Scalar,
//! `??`, Short-Circuiting `?.`, and Flow-Sensitive Smart-Casts.

use std::testing

type User = {
    name: Str,
    nick: Str?,
    age: Int?,
}

type Node = {
    label: Str,
    next: Node?,
}

fn inc_and_return(mut counter: Int, val: Int) -> Int {
    counter = counter + 1
    val
}

fn str_side_effect(mut counter: Int, s: Str) -> Str {
    counter = counter + 1
    s
}

fn early_return_smart_cast(x: Str?) -> Int {
    if x == null {
        return -1
    }
    // `x` is smart-cast to `Str` here
    let n: usize = x.len()
    n.trunc_to_i64()
}

fn not_and_or_smart_cast(a: Str?, b: Str?) -> Int {
    let mut score = 0
    if not (a == null) {
        score = score + a.len().trunc_to_i64()
    }
    if a != null and a.len() > 2 {
        score = score + 100
    }
    if b == null or b.len() == 0 {
        score = score + 10
    } else {
        score = score + b.len().trunc_to_i64()
    }
    score
}

fn test_flat_nullability_and_bare_null() {
    let a: Int? = null
    let b: Int?? = null
    let c: Int?? = 42
    testing.assert(a == null)?
    testing.assert(b == null)?
    testing.assert(c != null)?
    testing.assert_eq(c ?? 0, 42)?
    testing.assert_eq(a ?? 99, 99)?

    // Heap / boxed `0x0` niche nullability
    let s1: Str? = null
    let s2: Str? = "blowfish"
    testing.assert(s1 == null)?
    testing.assert(s2 != null)?
    testing.assert_eq(to_str(s1), "null")?
    testing.assert_eq(s2 ?? "fallback", "blowfish")?
    testing.assert_eq(s1 ?? "fallback", "fallback")?

    // Empty Str is distinct from null (immortal sentinel != 0x0)
    let empty: Str? = ""
    testing.assert(empty != null)?
    testing.assert_eq(empty ?? "bad", "")?

    // `Array[u8]` nullability (`0x0` niche on buf ptr)
    let b_null: Array[u8]? = null
    let b_empty: Array[u8]? = Array.empty[u8]()
    testing.assert(b_null == null)?
    testing.assert(b_empty != null)?
    #Ok(())
}

fn test_coalesce_short_circuit_and_diverging_rhs() {
    let mut hits = 0
    let some_v: Int? = 7
    let none_v: Int? = null

    let r1 = some_v ?? inc_and_return(mut hits, 99)
    testing.assert_eq(r1, 7)?
    testing.assert_eq(hits, 0)?

    let r2 = none_v ?? inc_and_return(mut hits, 99)
    testing.assert_eq(r2, 99)?
    testing.assert_eq(hits, 1)?

    // Chained `??` with nullable intermediate
    let s1: Str? = null
    let s2: Str? = "mid"
    let r3: Str = s1 ?? s2 ?? str_side_effect(mut hits, "end")
    testing.assert_eq(r3, "mid")?
    testing.assert_eq(hits, 1)?

    // Diverging `?? return`
    let res = helper_coalesce_return(null)
    testing.assert_eq(res, -42)?
    let res2 = helper_coalesce_return(15)
    testing.assert_eq(res2, 30)?
    #Ok(())
}

fn helper_coalesce_return(x: Int?) -> Int {
    let v = x ?? return -42
    v * 2
}

fn test_optional_chaining_fields_tuples_methods_and_short_circuit() {
    let u1: User? = User { name: "Ada", nick: "lovelace", age: 36 }
    let u2: User? = User { name: "Bob", nick: null, age: null }
    let u3: User? = null

    // Flat chaining: `User? -> Str?` stays `Str?` (never `Str??`)
    let n1: Str? = u1?.nick
    let n2: Str? = u2?.nick
    let n3: Str? = u3?.nick
    testing.assert_eq(n1 ?? "none", "lovelace")?
    testing.assert_eq(n2 ?? "none", "none")?
    testing.assert_eq(n3 ?? "none", "none")?

    // Chained method call on optional field
    let l1: usize? = u1?.nick?.len()
    let l2: usize? = u2?.nick?.len()
    let l3: usize? = u3?.nick?.len()
    testing.assert_eq(l1 ?? 0, 8)?
    testing.assert_eq(l2 ?? 0, 0)?
    testing.assert_eq(l3 ?? 0, 0)?

    // Recursive node chain `a?.next?.next?.label`
    let leaf = Node { label: "end", next: null }
    let mid = Node { label: "mid", next: leaf }
    let head: Node? = Node { label: "head", next: mid }
    testing.assert_eq(head?.next?.next?.label ?? "?", "end")?
    testing.assert_eq(head?.next?.next?.next?.label ?? "?", "?")?

    // Optional tuple index chaining `pair?.0?.1`
    let inner: (Int, Str)? = (10, "ok")
    let outer: ((Int, Str)?, Bool)? = (inner, true)
    let empty_outer: ((Int, Str)?, Bool)? = null
    testing.assert_eq(outer?.0?.1 ?? "no", "ok")?
    testing.assert_eq(empty_outer?.0?.1 ?? "no", "no")?

    // Short-circuit side-effect check on `?.`
    let mut calls = 0
    let mut v_none: Vec[Int]? = null
    let got = v_none?.get(inc_and_return(mut calls, 0).trunc_to_usize())
    testing.assert(got == null)?
    testing.assert_eq(calls, 0)?

    let mut v_some = Vec.new()
    v_some.push(123)
    let opt_v: Vec[Int]? = v_some
    let got2 = opt_v?.get(inc_and_return(mut calls, 0).trunc_to_usize())
    testing.assert_eq(got2 ?? -1, 123)?
    testing.assert_eq(calls, 1)?
    #Ok(())
}

fn test_smart_casts_control_flow_and_while() {
    testing.assert_eq(early_return_smart_cast(null), -1)?
    testing.assert_eq(early_return_smart_cast("hello"), 5)?

    testing.assert_eq(not_and_or_smart_cast("abcd", "xy"), 4 + 100 + 2)?
    testing.assert_eq(not_and_or_smart_cast("hi", null), 2 + 10)?
    testing.assert_eq(not_and_or_smart_cast(null, ""), 10)?

    // Field smart-cast
    let u = User { name: "Grace", nick: "hopper", age: 85 }
    if u.nick != null and u.age != null {
        testing.assert_eq(u.nick.len(), 6)?
        testing.assert_eq(u.age + 1, 86)?
    } else {
        testing.fail("expected non-null fields")?
    }

    // `while cur != null` smart-cast traversal over recursive `Node`
    let n3 = Node { label: "c", next: null }
    let n2 = Node { label: "b", next: n3 }
    let n1 = Node { label: "a", next: n2 }
    let mut cur: Node? = n1
    let mut joined = ""
    while cur != null {
        joined = joined + cur.label
        cur = cur.next
    }
    testing.assert_eq(joined, "abc")?
    #Ok(())
}
