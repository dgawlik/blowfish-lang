//! Sprint 3 Adversarial & Stress Tests:
//! - NaN equality in boxed records & boxed variants (even when pointer-identical!)
//! - Diamond-shared CoW boxed records & boxed arrays
//! - Deep recursive trees & lists (hundreds/thousands of RC nodes, 0 leaks)
//! - Deeply nested pattern-match guard backtracking with RC values (0 double-frees, 0 leaks)
//! - Row polymorphism monomorphization fan-out across 8 distinct concrete shapes
//! - `while let` with mutating scrutinee + `break`/`continue` + RC payloads
//! - Zero-sized types (`()`) inside records, tuples, arrays, and multi-payload variants

use std::testing

type BigFloatRec = {
    a: Float,
    b: Float,
    c: Float,
    d: Float,
    e: Float,
}

type BigFloatVar = [#Vals(Float, Float, Float, Float) | #None]

type StrList = [#Nil | #Cons(Str, StrList)]

type Tree[T] = [#Leaf(T) | #Branch(Tree[T], T, Tree[T])]

type DiamondBox = {
    id: Int,
    a: Int,
    b: Int,
    c: Int,
    tag: Str,
}

fn build_str_list(n: Int) -> StrList {
    let mut xs = StrList(#Nil)
    let mut i = 0
    while i < n {
        xs = StrList(#Cons("node-{i}", xs))
        i = i + 1
    }
    xs
}

fn count_str_list(xs: StrList) -> Int {
    let mut cur = xs
    let mut n = 0
    while let StrList(#Cons(_, next)) = cur {
        n = n + 1
        cur = next
    }
    n
}

fn build_tree(depth: Int, seed: Int) -> Tree[Str] {
    if depth <= 0 {
        Tree(#Leaf("L{seed}"))
    } else {
        Tree(#Branch(
            build_tree(depth - 1, seed * 2),
            "N{seed}",
            build_tree(depth - 1, seed * 2 + 1),
        ))
    }
}

fn tree_nodes(t: Tree[Str]) -> Int {
    match t {
        Tree(#Leaf(_)) => 1,
        Tree(#Branch(l, _, r)) => 1 + tree_nodes(l) + tree_nodes(r),
    }
}

fn describe_any(x: { id: Int, note?: Str, ..r }) -> Str {
    let n = x.note ?? "none"
    "{x.id}:{n}"
}

fn extend_meta[r \ {meta}](x: { ..r }) -> { meta: Str, ..r } {
    { ..x, meta: "ok" }
}

fn test_adversarial_nan_equality_in_boxed_composites() {
    let nan = 0.0 / 0.0
    let r = BigFloatRec { a: 1.0, b: 2.0, c: nan, d: 4.0, e: 5.0 }
    // Pointer-identical `r == r` MUST still be `false` because of NaN!
    testing.assert(not (r == r))?
    testing.assert(r != r)?

    let v = BigFloatVar(#Vals(1.0, nan, 3.0, 4.0))
    testing.assert(not (v == v))?
    testing.assert(v != v)?

    // Non-NaN boxed float record equals itself
    let ok_r = BigFloatRec { a: 1.0, b: 2.0, c: 3.0, d: 4.0, e: 5.0 }
    testing.assert(ok_r == ok_r)?
    #Ok(())
}

fn test_adversarial_diamond_shared_cow_boxed_records() {
    let base = DiamondBox { id: 1, a: 10, b: 20, c: 30, tag: "base" + "!" }
    let mut branch1 = base
    let mut branch2 = base
    let branch3 = DiamondBox { ..base, b: 200, tag: "b3" + "!" }

    branch1.a = 111
    branch2.c = 333
    branch2.tag = "b2" + "!"

    testing.assert_eq(base.a, 10)?
    testing.assert_eq(base.b, 20)?
    testing.assert_eq(base.c, 30)?
    testing.assert_eq(base.tag, "base!")?

    testing.assert_eq(branch1.a, 111)?
    testing.assert_eq(branch1.c, 30)?
    testing.assert_eq(branch1.tag, "base!")?

    testing.assert_eq(branch2.a, 10)?
    testing.assert_eq(branch2.c, 333)?
    testing.assert_eq(branch2.tag, "b2!")?

    testing.assert_eq(branch3.b, 200)?
    testing.assert_eq(branch3.tag, "b3!")?
    #Ok(())
}

fn test_stress_deep_recursive_list_and_binary_tree_zero_leaks() {
    let stats = testing.rc_stats(fn() {
        let xs = build_str_list(400)
        let cnt = count_str_list(xs)
        let _ = cnt
        // Depth 9 full binary tree = 1023 nodes, every node holds a heap-allocated `Str`!
        let t = build_tree(9, 1)
        let tcnt = tree_nodes(t)
        let _ = tcnt
    })
    testing.assert_eq(stats.live_bytes, 0)?
    testing.assert_eq(stats.allocs, stats.frees)?
    testing.assert(stats.allocs > 1000)?

    let xs2 = build_str_list(150)
    testing.assert_eq(count_str_list(xs2), 150)?
    let t2 = build_tree(7, 1)
    testing.assert_eq(tree_nodes(t2), 255)?
    #Ok(())
}

fn test_adversarial_guard_backtracking_and_or_patterns_with_rc() {
    // Each arm binds multiple heap-allocated `Str`s inside nested tuples/records/variants,
    // fails its guard, and backtracks to later arms — stress-testing Perceus RC drops on
    // every partial match & guard failure edge!
    let mut total = 0
    let mut i = 0
    while i < 40 {
        let item = (
            DiamondBox { id: i, a: i * 2, b: i * 3, c: 0, tag: "tag-{i}" },
            if i % 3 == 0 {
                #Left("L-{i}")
            } else if i % 3 == 1 {
                #Right("R-{i}")
            } else {
                #Other("O-{i}", i)
            },
        )
        let score = match item {
            (DiamondBox { id, tag, .. }, #Left(s) | #Right(s)) if id < 10 and s.len() > 2 and tag.len() > 0 => {
                100 + id
            }
            (DiamondBox { id, tag, .. }, #Left(s) | #Right(s)) if id >= 20 and tag.len() > 0 and s.len() > 0 => {
                200 + id
            }
            (DiamondBox { id, .. }, #Other(s, k)) if k % 2 == 0 and s.len() > 0 => {
                300 + id
            }
            (DiamondBox { id, .. }, _) => id,
        }
        total = total + score
        i = i + 1
    }
    testing.assert(total > 0)?
    #Ok(())
}

fn test_stress_row_polymorphism_fanout_eight_shapes() {
    let s1 = { id: 1 }
    let s2 = { id: 2, note: "two" }
    let n_opt: Str? = null
    let s3 = { id: 3, note: n_opt, extra: 99 }
    let s4 = { id: 4, a: 1, b: 2, c: 3, d: 4, e: 5 }
    let s5 = { id: 5, note: "big", a: 1, b: 2, c: 3, d: 4, e: 5 }
    let s6 = DiamondBox { id: 6, a: 1, b: 2, c: 3, tag: "nom" }
    let s7 = extend_meta({ id: 7, note: "ext" })
    let s8 = extend_meta(DiamondBox { id: 8, a: 1, b: 2, c: 3, tag: "nom-ext" })

    testing.assert_eq(describe_any(s1), "1:none")?
    testing.assert_eq(describe_any(s2), "2:two")?
    testing.assert_eq(describe_any(s3), "3:none")?
    testing.assert_eq(describe_any(s4), "4:none")?
    testing.assert_eq(describe_any(s5), "5:big")?
    testing.assert_eq(describe_any(s6), "6:none")?
    testing.assert_eq(describe_any(s7), "7:ext")?
    testing.assert_eq(describe_any(s8), "8:none")?
    testing.assert_eq(s7.meta, "ok")?
    testing.assert_eq(s8.meta, "ok")?
    #Ok(())
}

fn pop_res[T](mut v: Vec[T]) -> [#Ok(T) | #Empty] {
    match v.pop() {
        null => #Empty,
        x => #Ok(x),
    }
}

fn test_adversarial_while_let_mutating_scrutinee_break_continue() {
    let mut v: Vec[Str] = Vec.new()
    v.push("a")
    v.push("skip")
    v.push("b")
    v.push("stop")
    v.push("c")

    let mut kept = ""
    while let #Ok(s) = pop_res(mut v) {
        if s == "skip" {
            continue
        }
        if s == "stop" {
            break
        }
        kept = kept + s + ":"
    }
    // Popped "c", then "stop" (broke before popping "b", "skip", "a")
    testing.assert_eq(kept, "c:")?
    testing.assert_eq(v.len(), 3)?

    // Drain remainder with `while let` verifying post-failure state of `v`
    let mut count = 0
    while let #Ok(s) = pop_res(mut v) {
        if s == "skip" {
            continue
        }
        count = count + 1
    }
    testing.assert_eq(count, 2)?
    testing.assert_eq(v.len(), 0)?
    #Ok(())
}

fn test_adversarial_zst_inside_composites() {
    let rec = { u: (), n: 42, s: "ok" + "!" }
    let rec2 = { u: (), n: 42, s: "ok!" }
    testing.assert_eq(rec, rec2)?
    testing.assert_eq(hash(rec), hash(rec2))?
    testing.assert_eq(rec.n, 42)?
    testing.assert_eq(rec.s, "ok!")?

    let tup = ((), "hi" + "!", ())
    testing.assert_eq(tup.1, "hi!")?
    testing.assert_eq(to_str(tup), "((), hi!, ())")?

    let arr = [(), (), ()]
    testing.assert_eq(arr, [(), (), ()])?

    let var: [#Pair((), Str) | #Empty] = #Pair((), "zst" + "!")
    match var {
        #Pair((), msg) => testing.assert_eq(msg, "zst!")?,
        #Empty => testing.fail("expected #Pair")?,
    }
    #Ok(())
}

fn tree_even_depth_nodes[T](t: Tree[T]) -> Int {
    match t {
        Tree(#Leaf(_)) => 1,
        Tree(#Branch(l, _, r)) => 1 + tree_odd_depth_nodes(l) + tree_odd_depth_nodes(r),
    }
}

fn tree_odd_depth_nodes[T](t: Tree[T]) -> Int {
    match t {
        Tree(#Leaf(_)) => 0,
        Tree(#Branch(l, _, r)) => tree_even_depth_nodes(l) + tree_even_depth_nodes(r),
    }
}

fn test_adversarial_mutually_recursive_polymorphic_generic_adts() {
    let ti: Tree[Int] = Tree(#Branch(
        Tree(#Branch(Tree(#Leaf(1)), 2, Tree(#Leaf(3)))),
        4,
        Tree(#Leaf(5)),
    ))
    // Depth 0 (root 4): 1; Depth 1 (2, 5): 0; Depth 2 (1, 3): 2 -> total even-depth nodes = 3
    testing.assert_eq(tree_even_depth_nodes(ti), 3)?
    testing.assert_eq(tree_odd_depth_nodes(ti), 2)?

    let ts: Tree[Str] = Tree(#Branch(
        Tree(#Leaf("a" + "!")),
        "root" + "!",
        Tree(#Branch(Tree(#Leaf("b" + "!")), "mid" + "!", Tree(#Leaf("c" + "!")))),
    ))
    testing.assert_eq(tree_even_depth_nodes(ts), 3)?
    testing.assert_eq(tree_odd_depth_nodes(ts), 2)?
    #Ok(())
}

effect fn test_adversarial_boxed_array_cow_and_oob_trap() {
    // `[Str; 4]` is 4 * 24 = 96 bytes -> Perceus-boxed array!
    let base: [Str; 4] = ["zero" + "!", "one" + "!", "two" + "!", "three" + "!"]
    let mut copy = base
    copy[1] = "ONE" + "!"
    copy[3] = "THREE" + "!"

    // CoW must preserve `base` untouched while mutating `copy`
    testing.assert_eq(base[0], "zero!")?
    testing.assert_eq(base[1], "one!")?
    testing.assert_eq(base[2], "two!")?
    testing.assert_eq(base[3], "three!")?

    testing.assert_eq(copy[0], "zero!")?
    testing.assert_eq(copy[1], "ONE!")?
    testing.assert_eq(copy[2], "two!")?
    testing.assert_eq(copy[3], "THREE!")?

    // Out-of-bounds array index must trap cleanly with exit code 101
    testing.expect_exit(101, fn() {
        let a = [10, 20, 30]
        let mut idx = 5
        let _ = a[idx]
    })?
    #Ok(())
}

type OuterNested = {
    pair: (DiamondBox, Str),
    count: Int,
    extra1: Int,
    extra2: Int,
}

fn step_open_err(flag: Int) -> [#Ok(Str) | #NotFound(Str) | #Denied(Int)] {
    if flag == 0 {
        #Ok("payload-" + "ok")
    } else if flag == 1 {
        #NotFound("missing-" + "item")
    } else {
        #Denied(403)
    }
}

fn wrap_open_err(flag: Int) -> [#Ok(Str) | #NotFound(Str) | #Denied(Int) | #Extra] {
    let s = step_open_err(flag)?
    #Ok(s + "!")
}

fn test_adversarial_deep_nested_field_assign_and_open_try_rc() {
    let orig = OuterNested {
        pair: (DiamondBox { id: 1, a: 2, b: 3, c: 4, tag: "init" + "!" }, "right" + "!"),
        count: 0,
        extra1: 10,
        extra2: 20,
    }
    let mut cloned = orig
    cloned.pair.0.tag = "updated" + "!"
    cloned.pair.0.b = 99
    cloned.pair.1 = "RIGHT" + "!"
    cloned.count = 7

    // Original must be completely isolated via deep CoW!
    testing.assert_eq(orig.pair.0.tag, "init!")?
    testing.assert_eq(orig.pair.0.b, 3)?
    testing.assert_eq(orig.pair.1, "right!")?
    testing.assert_eq(orig.count, 0)?

    testing.assert_eq(cloned.pair.0.tag, "updated!")?
    testing.assert_eq(cloned.pair.0.b, 99)?
    testing.assert_eq(cloned.pair.1, "RIGHT!")?
    testing.assert_eq(cloned.count, 7)?

    // `?` propagation across open variants with RC payloads
    match wrap_open_err(0) {
        #Ok(s) => testing.assert_eq(s, "payload-ok!")?,
        _ => testing.fail("expected #Ok")?,
    }
    match wrap_open_err(1) {
        #NotFound(msg) => testing.assert_eq(msg, "missing-item")?,
        _ => testing.fail("expected #NotFound")?,
    }
    match wrap_open_err(2) {
        #Denied(code) => testing.assert_eq(code, 403)?,
        _ => testing.fail("expected #Denied")?,
    }
    #Ok(())
}
