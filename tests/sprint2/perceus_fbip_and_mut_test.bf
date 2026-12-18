//! Sprint 2 Perceus FBIP Reuse (`testing.rc_stats`), In-Out `mut` Multi-Value Returns,
//! `testing.expect_exit` Subprocess Isolation, and Heavy RC Control-Flow Stress Tests.

use std::testing

fn swap_ints(mut a: Int, mut b: Int) {
    let tmp = a
    a = b
    b = tmp
}

fn swap_strs(mut a: Str, mut b: Str) {
    let tmp = a
    a = b
    b = tmp
}

fn push_with_early_return(mut v: Vec[Str], stop_early: Bool) -> Int {
    let tag = "item_" + "prefix"
    v.push(tag)
    if stop_early {
        return 1
    }
    v.push("second_" + "entry")
    2
}

fn forward_mut(mut v: Vec[Str]) -> Int {
    push_with_early_return(mut v, false)
}

fn test_rawval_fbip_zero_alloc_reuse() {
    let mut cell = RawVal.alloc(0)

    // Updating a unique `RawVal[Int]` 100 times MUST reuse the heap box in-place:
    // zero new allocations, zero frees, >= 100 FBIP reuses!
    let stats = testing.rc_stats(fn() {
        for i in 1..=100 {
            let cur = cell.read()
            cell.write(cur + i)
        }
    })
    testing.assert_eq(cell.read(), 5050)?
    testing.assert_eq(stats.allocs, 0)?
    testing.assert_eq(stats.frees, 0)?
    testing.assert_eq(stats.live_bytes, 0)?
    testing.assert(stats.fbip_reuses >= 100)?

    // Shared `RawVal` copy triggers CoW allocation instead of clobbering copy
    let shared = cell
    cell.write(42)
    testing.assert_eq(shared.read(), 5050)?
    testing.assert_eq(cell.read(), 42)?

    // `clone` & `into_inner` on heap payload `RawVal[Str]`
    let mut scell = RawVal.alloc("hello" + "_world")
    let cloned = scell.clone()
    scell.write("updated" + "_val")
    testing.assert_eq(cloned.read(), "hello_world")?
    let extracted = scell.into_inner()
    testing.assert_eq(extracted, "updated_val")?
    #Ok(())
}

fn test_mut_multi_value_user_functions() {
    let mut x = 10
    let mut y = 20
    swap_ints(mut x, mut y)
    testing.assert_eq(x, 20)?
    testing.assert_eq(y, 10)?

    let mut s1 = "left_" + "1"
    let mut s2 = "right_" + "2"
    swap_strs(mut s1, mut s2)
    testing.assert_eq(s1, "right_2")?
    testing.assert_eq(s2, "left_1")?

    let mut v = Vec.new[Str]()
    let r1 = push_with_early_return(mut v, true)
    testing.assert_eq(r1, 1)?
    testing.assert_eq(v.len(), 1)?

    let r2 = forward_mut(mut v)
    testing.assert_eq(r2, 2)?
    testing.assert_eq(v.len(), 3)?
    testing.assert_eq(v[2], "second_entry")?
    #Ok(())
}

fn helper_may_fail(flag: Bool) -> [#Ok(Str) | #Boom(Str)] {
    let mut tmp = Vec.new[Str]()
    tmp.push("alloc_1_" + "live")
    tmp.push("alloc_2_" + "live")
    if flag {
        return #Boom("exploded_" + tmp[0])
    }
    #Ok(tmp[1])
}

fn propagate_with_live_heap_locals(fail: Bool) -> [#Ok(Str) | #Boom(Str)] {
    let mut m = Map.new[Str, Vec[Str]]()
    let mut row = Vec.new[Str]()
    row.push("keep_" + "alive")
    m.insert("k_" + "1", row)
    let res = helper_may_fail(fail)?
    #Ok(res + ":" + m["k_1"][0])
}

fn test_heavy_rc_control_flow_and_assert_no_leaks() {
    testing.assert_no_leaks(fn() {
        for i in 0..20 {
            let r = propagate_with_live_heap_locals(i % 2 == 0)
            let s = match r {
                #Ok(v) => v,
                #Boom(e) => e,
            }
            let maybe: Str? = if i % 3 == 0 { null } else { s }
            let _final = maybe ?? ("fallback_" + i.to_str())
        }
    })?
    #Ok(())
}

effect fn test_expect_exit_traps_and_custom_codes() {
    // 1. Explicit panic -> 101
    testing.expect_exit(101, effect fn() {
        panic("boom inside expect_exit")
    })?

    // 2. Vec index out of bounds -> 101
    testing.expect_exit(101, effect fn() {
        let v = Vec.new[Int]()
        let _x = v[0]
    })?

    // 3. Bytes index out of bounds -> 101
    testing.expect_exit(101, effect fn() {
        let b = b"hi"
        let _x = b[5]
    })?

    testing.expect_exit(101, effect fn() {
        let mut v = Vec.new[Int]()
        v.push(1)
        v[1] = 2
    })?
    testing.expect_exit(101, effect fn() {
        let b = match b"abc".slice(1..2) {
            #Ok(view) => view
            _ => b""
        }
        let _x = b[1]
    })?

    // 4. Map missing key index -> 101
    testing.expect_exit(101, effect fn() {
        let m = Map.new[Str, Int]()
        let _x = m["nope"]
    })?

    // 5. Checked integer overflow -> 101
    testing.expect_exit(101, effect fn() {
        let big = 9223372036854775807
        let _ov = big + 1
    })?

    // 6. Custom io.exit(7) -> 7
    testing.expect_exit(7, effect fn() {
        io.exit(7)
    })?
    #Ok(())
}
