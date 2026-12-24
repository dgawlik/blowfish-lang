//! Adversarial Sprint 2 Stress-Test Suite:
//! Hunts for RC leaks, use-after-free, double-drop, ABI misalignment, short-circuit bugs,
//! variant remapping bugs, empty-range loops, 16-byte `i128` alignment, and multi-qword payloads.

use std::{io, testing}

// 1. Recursive RC function returning owned Str
fn repeat_bang(s: Str, n: Int) -> Str {
    if n <= 0 {
        s
    } else {
        repeat_bang(s + "!", n - 1)
    }
}

// 2. Borrowed param assigned into `mut` RC param (must dup borrowed `src`!)
fn overwrite_from_borrowed(mut dst: Str, src: Str) -> usize {
    let n = src.len()
    dst = src
    n
}

// 3. `mut` RC param mutated inside conditional loop + early return
fn conditional_loop_mut(mut s: Str, limit: Int, bail: Bool) {
    let mut i = 0
    while i < limit {
        if i % 2 == 0 {
            s = s + "_" + i.to_str()
        }
        if bail and i == 3 {
            return
        }
        i = i + 1
    }
}

// 4. Callee & caller with DIFFERENT variant tag alphabets for `?` remapping
fn inner_err(which: Int) -> [#Ok(Buffer) | #Boom(Str)] {
    if which == 0 {
        #Ok(Buffer.from_str("payload_" + "bytes"))
    } else {
        #Boom("inner_" + "boom")
    }
}

fn outer_remap(which: Int) -> [#Alpha(Int) | #Boom(Str) | #Ok(Buffer) | #Zeta(Vec[Str])] {
    if which == 2 {
        return #Alpha(99)
    }
    if which == 3 {
        let mut z = Vec.new[Str]()
        z.push("z_" + "val")
        return #Zeta(z)
    }
    let b = inner_err(which)?
    #Ok(b)
}

fn test_recursive_and_borrowed_to_mut_rc() {
    let r = repeat_bang("go" + "", 5)
    testing.assert_eq(r, "go!!!!!")?

    let mut dst = "old_" + "value"
    let src = "new_" + "value"
    let n = overwrite_from_borrowed(mut dst, src)
    testing.assert_eq(n, 9)?
    testing.assert_eq(dst, "new_value")?
    testing.assert_eq(src, "new_value")?

    let mut acc = "start" + ""
    conditional_loop_mut(mut acc, 6, false)
    testing.assert_eq(acc, "start_0_2_4")?

    let mut acc2 = "early" + ""
    conditional_loop_mut(mut acc2, 10, true)
    testing.assert_eq(acc2, "early_0_2")?
    #Ok(())
}

fn test_loop_break_with_heap_value_and_shadowing() {
    let mut i = 0
    let result = loop {
        let candidate = "iter_" + i.to_str()
        if i == 4 {
            break candidate
        }
        i = i + 1
    }
    testing.assert_eq(result, "iter_4")?

    // Shadowing heap bindings must drop the shadowed binding cleanly!
    let s = "first_" + "alloc"
    let s = s + "_second"
    let s = "third_" + "alloc"
    testing.assert_eq(s, "third_alloc")?
    #Ok(())
}

fn test_short_circuit_and_or_coalesce_heap_temps() {
    let mut hits = 0

    // `false and <heap-allocating expr>` must NOT evaluate RHS or drop uninitialized temp!
    let c1 = false and ({ hits = hits + 1; ("a" + "b") == "ab" })
    testing.assert(not c1)?
    testing.assert_eq(hits, 0)?

    // `true or <heap-allocating expr>` must NOT evaluate RHS!
    let c2 = true or ({ hits = hits + 1; ("c" + "d") == "cd" })
    testing.assert(c2)?
    testing.assert_eq(hits, 0)?

    // Evaluating RHS when not short-circuited must cleanly drop RHS heap temps!
    let c3 = true and ({ hits = hits + 1; ("x" + "y") == "xy" })
    testing.assert(c3)?
    testing.assert_eq(hits, 1)?

    let c4 = false or ({ hits = hits + 1; ("m" + "n") == "mn" })
    testing.assert(c4)?
    testing.assert_eq(hits, 2)?

    // Null-coalescing `??` short-circuit with heap `Str?`
    let present: Str? = "here_" + "now"
    let v1 = present ?? { hits = hits + 100; "never_" + "used" }
    testing.assert_eq(v1, "here_now")?
    testing.assert_eq(hits, 2)?

    let absent: Str? = null
    let v2 = absent ?? { hits = hits + 1; "fallback_" + "heap" }
    testing.assert_eq(v2, "fallback_heap")?
    testing.assert_eq(hits, 3)?
    #Ok(())
}

fn test_variant_remapping_and_multi_qword_payloads() {
    let r0 = outer_remap(0)
    let ok0 = match r0 {
        #Ok(b) => Str.from_utf8(b.to_array())?,
        _ => "wrong",
    }
    testing.assert_eq(ok0, "payload_bytes")?

    let r1 = outer_remap(1)
    let ok1 = match r1 {
        #Boom(msg) => msg,
        _ => "wrong",
    }
    testing.assert_eq(ok1, "inner_boom")?

    // Wildcard match arm ignoring heap payload must still drop it!
    let r3 = outer_remap(3)
    let ignored = match r3 {
        #Zeta(_) => 1,
        _ => 0,
    }
    testing.assert_eq(ignored, 1)?

    // Variant containing `RcStats` (48-byte, 6-qword payload!)
    let st = testing.rc_stats(fn() { let _x = "a" + "b" })
    let v_big = #Big(st)
    let got_allocs = match v_big {
        #Big(s) => s.allocs,
    }
    testing.assert_eq(got_allocs, 1)?
    #Ok(())
}

fn test_i128_alignment_and_nested_bytes_collections() {
    // 16-byte aligned `i128` inside `Vec`, `Map`, and `RawVal` (with FBIP!)
    let mut v128 = Vec.new[i128]()
    let big: i128 = 1234567890123456789012345
    v128.push(big)
    v128.push(-big)
    testing.assert_eq(v128[0], big)?
    testing.assert_eq(v128[1], -big)?

    let mut m128 = Map.new[i128, Str]()
    m128.insert(big, "huge_" + "pos")
    m128.insert(-big, "huge_" + "neg")
    testing.assert_eq(m128[big], "huge_pos")?
    testing.assert_eq(m128[-big], "huge_neg")?

    let mut rv128 = RawVal.alloc(big)
    let stats = testing.rc_stats(fn() {
        for _i in 0..10 {
            let cur = rv128.read()
            rv128.write(cur + 1)
        }
    })
    testing.assert_eq(rv128.read(), big + 10)?
    testing.assert_eq(stats.allocs, 0)?
    testing.assert(stats.fbip_reuses >= 10)?

    // `Buffer` elements inside `Vec[Buffer]` and `Map[Buffer, RawVal[Str]]`
    let mut vb = Vec.new[Buffer]()
    vb.push(Buffer.from_str("alpha_" + "1"))
    vb.push(Buffer.from_str("beta_" + "2"))
    let vb_copy = vb
    vb[0] = Buffer.from_str("gamma_" + "3")
    testing.assert_eq(vb_copy[0].to_array(), b"alpha_1")?
    testing.assert_eq(vb[0].to_array(), b"gamma_3")?

    let mut mb = Map.new[Buffer, RawVal[Str]]()
    mb.insert(Buffer.from_str("k1_" + "x"), RawVal.alloc("v1_" + "y"))
    let got_rv = mb[Buffer.from(b"k1_x")]
    testing.assert_eq(got_rv.read(), "v1_y")?
    #Ok(())
}

fn test_empty_ranges_and_bytes_float_endian() {
    // Empty ranges must execute 0 iterations (never underflow or infinite-loop!)
    let mut ran = 0
    for _i in 5..5 {
        ran = ran + 1
    }
    for _i in 5..3 {
        ran = ran + 1
    }
    for _i in 5..=3 {
        ran = ran + 1
    }
    testing.assert_eq(ran, 0)?

    // Big-endian & little-endian 32-bit and 64-bit integer reads on `Buffer`
    let u32_be = Buffer.from(b"\x3F\x80\x00\x00")
    let u32_le = Buffer.from(b"\x00\x00\x80\x3F")
    testing.assert_eq(u32_be.read_u32_be(0)?, 0x3F80_0000)?
    testing.assert_eq(u32_le.read_u32_le(0)?, 0x3F80_0000)?

    let u64_be = Buffer.from(b"\x3F\xF0\x00\x00\x00\x00\x00\x00")
    let u64_le = Buffer.from(b"\x00\x00\x00\x00\x00\x00\xF0\x3F")
    testing.assert_eq(u64_be.read_u64_be(0)?, 0x3FF0_0000_0000_0000)?
    testing.assert_eq(u64_le.read_u64_le(0)?, 0x3FF0_0000_0000_0000)?
    #Ok(())
}

fn test_rc_stats_with_nested_collections_and_cow_reassignment() {
    // Stress: reassigning a `mut` local to a slice/clone of itself (`b = b.slice(1, b.len())?`)
    let mut b = Buffer.from_str("0123456789")
    for _i in 0..5 {
        b = b.slice(1, b.len())?
    }
    testing.assert_eq(b.to_array(), b"56789")?

    // Stress: `Map[Str, Vec[Int]]` updated via read -> mutate -> reinsert
    let mut groups = Map.new[Str, Vec[Int]]()
    for i in 0..12 {
        let key = if i % 2 == 0 { "even" } else { "odd" }
        let mut bucket = groups.get(key) ?? Vec.new[Int]()
        bucket.push(i)
        groups.insert(key, bucket)
    }
    testing.assert_eq(groups["even"].len(), 6)?
    testing.assert_eq(groups["odd"].len(), 6)?
    testing.assert_eq(groups["even"][5], 10)?
    testing.assert_eq(groups["odd"][5], 11)?
    #Ok(())
}

fn append_from_readonly(mut dst: Vec[Str], src: Vec[Str]) {
    for item in src {
        dst.push(item)
    }
}

fn make_unused_heap_str(n: Int) -> Str {
    "discarded_" + n.to_str()
}

fn test_zst_collections_if_let_unused_rc_and_read_alias() {
    // 1. Zero-sized `Unit` elements in `Vec`, `Map`, and `RawVal`
    let mut vu = Vec.new[Unit]()
    vu.push(())
    vu.push(())
    testing.assert_eq(vu.len(), 2)?
    let popped_u = vu.pop()
    testing.assert(popped_u != null)?

    let mut mu = Map.new[Str, Unit]()
    mu.insert("k_" + "1", ())
    mu.insert("k_" + "2", ())
    testing.assert(mu.contains_key("k_1"))?
    testing.assert_eq(mu.len(), 2)?
    let _rem_u = mu.remove("k_1")?
    testing.assert_eq(mu.len(), 1)?

    let mut rvu = RawVal.alloc(())
    rvu.write(())
    testing.assert_eq(rvu.read(), ())?

    // 2. `if let` on heap-carrying variants (both matching and non-matching paths)
    let mut got_ok = ""
    if let #Ok(b) = inner_err(0) {
        got_ok = Str.from_utf8(b.to_array())?
    } else {
        got_ok = "unexpected"
    }
    testing.assert_eq(got_ok, "payload_bytes")?

    let mut got_else = ""
    if let #Ok(_) = inner_err(1) {
        got_else = "unexpected"
    } else {
        got_else = "took_" + "else"
    }
    testing.assert_eq(got_else, "took_else")?

    // 3. Unused RC return values must be dropped (zero leaks!)
    make_unused_heap_str(1)
    make_unused_heap_str(2)
    let _ = testing.assert_eq("a" + "b", "ab")

    // 4. Read-only alias passed alongside `mut` parameter (`append_from_readonly(mut v, v)`)
    let mut vs = Vec.new[Str]()
    vs.push("x_" + "1")
    vs.push("y_" + "2")
    append_from_readonly(mut vs, vs)
    testing.assert_eq(vs.len(), 4)?
    testing.assert_eq(vs[2], "x_1")?
    testing.assert_eq(vs[3], "y_2")?

    // 5. Empty sub-slice CoW + sub-slice invalid UTF-8 offset
    let mut empty_sub = Buffer.from(b"abc".slice(3..3))
    testing.assert(empty_sub.is_empty())?
    empty_sub.push(0x5A)
    testing.assert_eq(empty_sub.to_array(), b"Z")?

    let bad_utf8_parent = b"XXok\xFFzz"
    let bad_sub = bad_utf8_parent.slice(2..)
    let rel_idx = match Str.from_utf8(bad_sub) {
        #Ok(_) => 999,
        #InvalidUtf8(idx) => idx,
    }
    testing.assert_eq(rel_idx, 2)?

    // 6. `RawVal[Str]` FBIP reuse in a loop with heap inner payloads:
    //    `rvs` starts holding immortal `.rodata` `"s"` (0 heap bytes) and ends holding
    //    heap `"s!!!!!!!!!!"` (24B BfBufHeader + 11B = 35 live bytes); all 10 `RawVal.write`
    //    updates reuse the box in-place (`fbip_reuses == 10`, only the 10 new strings allocate,
    //    and 9 intermediate strings are freed immediately!).
    let mut rvs = RawVal.alloc("s" + "")
    let fbip_stats = testing.rc_stats(fn() {
        for _i in 0..10 {
            let cur = rvs.read()
            rvs.write(cur + "!")
        }
    })
    testing.assert_eq(rvs.read(), "s!!!!!!!!!!")?
    testing.assert_eq(fbip_stats.fbip_reuses, 10)?
    testing.assert_eq(fbip_stats.allocs, 10)?
    testing.assert_eq(fbip_stats.frees, 9)?
    testing.assert_eq(fbip_stats.live_bytes, 35)?

    // 7. Large `Vec[Str]` growth + CoW clone
    let mut big_v = Vec.new[Str]()
    for i in 0..45 {
        big_v.push("elem_" + i.to_str())
    }
    let big_copy = big_v
    big_v[0] = "changed_" + "0"
    testing.assert_eq(big_copy[0], "elem_0")?
    testing.assert_eq(big_v[0], "changed_0")?
    testing.assert_eq(big_v[44], "elem_44")?

    // 8. `testing.assert` (1-arg & 2-arg), `testing.fail`, `testing.assert_ne` failure messages
    let f1 = match testing.assert(false) {
        #Fail(m) => m,
        #Ok(_) => "wrong",
    }
    testing.assert_eq(f1, "assertion failed")?

    let f2 = match testing.assert(false, "custom_" + "err") {
        #Fail(m) => m,
        #Ok(_) => "wrong",
    }
    testing.assert_eq(f2, "custom_err")?

    let f3 = match testing.fail("direct_" + "fail") {
        #Fail(m) => m,
        #Ok(_) => "wrong",
    }
    testing.assert_eq(f3, "direct_fail")?

    let f4 = match testing.assert_ne(7, 7) {
        #Fail(m) => m,
        #Ok(_) => "wrong",
    }
    testing.assert(f4 != "")?
    #Ok(())
}
