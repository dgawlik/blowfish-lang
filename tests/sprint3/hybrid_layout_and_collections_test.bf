//! Sprint 3 Hybrid `<= 32B` Unboxed vs `> 32B` Perceus-Boxed Boundary Tests,
//! Fixed Arrays `[T; N]`, Boxed `Vec.pop()` / `Map.remove()`, and Collections of Composites.

use std::testing

// Exactly 32B (4 x i64) -> UNBOXED
type Rec32 = { a: Int, b: Int, c: Int, d: Int }

// 40B (5 x i64) -> PERCEUS-BOXED (`[header: i64 | 40B payload]`)
type Rec40 = { a: Int, b: Int, c: Int, d: Int, e: Int }

// Boxed variant (> 32B: 8B tag+pad + 32B payload = 40B > 32B)
type BigVariant = [#Quad(Int, Int, Int, Int) | #Empty]

fn test_exact_32b_unboxed_vs_40b_boxed_boundary() {
    // 32B unboxed record -> ZERO heap allocations!
    let stats_unboxed = testing.rc_stats(fn() {
        let mut r = Rec32 { a: 1, b: 2, c: 3, d: 4 }
        r = Rec32 { ..r, a: 10 }
        let _ = r.a + r.b + r.c + r.d
    })
    testing.assert_eq(stats_unboxed.allocs, 0)?
    testing.assert_eq(stats_unboxed.frees, 0)?

    // 40B boxed record -> heap allocated and freed cleanly!
    let stats_boxed = testing.rc_stats(fn() {
        let r = Rec40 { a: 1, b: 2, c: 3, d: 4, e: 5 }
        let _ = r.a + r.e
    })
    testing.assert_eq(stats_boxed.allocs, 1)?
    testing.assert_eq(stats_boxed.frees, 1)?
    testing.assert_eq(stats_boxed.live_bytes, 0)?

    // Boxed record `0x0` null niche
    let opt_null: Rec40? = null
    let opt_some: Rec40? = Rec40 { a: 10, b: 20, c: 30, d: 40, e: 50 }
    testing.assert(opt_null == null)?
    testing.assert(opt_some != null)?
    testing.assert_eq(opt_some?.e ?? 0, 50)?

    // 32B tuple (unboxed) vs 40B tuple (boxed)
    let t32 = (1, 2, 3, 4)
    let t40 = (1, 2, 3, 4, 5)
    testing.assert_eq(t32.0 + t32.3, 5)?
    testing.assert_eq(t40.0 + t40.4, 6)?
    testing.assert_eq(to_str(t40), "(1, 2, 3, 4, 5)")?

    // Boxed variant (> 32B)
    let bv1 = BigVariant(#Quad(10, 20, 30, 40))
    let bv2 = BigVariant(#Quad(10, 20, 30, 40))
    let bv3 = BigVariant(#Empty)
    testing.assert_eq(bv1, bv2)?
    testing.assert_ne(bv1, bv3)?
    testing.assert_eq(hash(bv1), hash(bv2))?
    let sum = match bv1 {
        BigVariant(#Quad(a, b, c, d)) => a + b + c + d,
        BigVariant(#Empty) => 0,
    }
    testing.assert_eq(sum, 100)?
    #Ok(())
}

fn test_fixed_arrays_unboxed_boxed_cow_and_oob() {
    // Unboxed [Int; 4] (32B)
    let mut a4 = [10, 20, 30, 40]
    let a4_snap = a4
    a4[2] = 99
    testing.assert_eq(a4_snap[2], 30)?
    testing.assert_eq(a4[2], 99)?

    // Unboxed [Str; 3] (24B, RC elements!)
    let mut s3 = ["a" + "1", "b" + "2", "c" + "3"]
    let s3_snap = s3
    s3[1] = "REPLACED" + "!"
    testing.assert_eq(s3_snap[1], "b2")?
    testing.assert_eq(s3[1], "REPLACED!")?

    // Boxed [Int; 6] (48B > 32B) + repeat syntax `[7; 6]`
    let mut a6 = [7; 6]
    let a6_snap = a6
    a6[0] = 100
    a6[5] = 200
    testing.assert_eq(a6_snap[0], 7)?
    testing.assert_eq(a6_snap[5], 7)?
    testing.assert_eq(a6[0], 100)?
    testing.assert_eq(a6[5], 200)?

    // Boxed [Str; 5] (40B > 32B, RC elements!) CoW + `for` iteration
    let mut s5 = ["x", "y", "z", "w", "q"]
    let s5_snap = s5
    s5[3] = "NEW" + "!"
    testing.assert_eq(s5_snap[3], "w")?
    testing.assert_eq(s5[3], "NEW!")?

    let mut concat = ""
    for item in s5 {
        concat = concat + item
    }
    testing.assert_eq(concat, "xyzNEW!q")?

    // OOB traps with exit code 101 for both unboxed and boxed arrays!
    testing.expect_exit(101, effect fn() {
        let arr = [1, 2, 3, 4]
        let idx: usize = 4
        let _ = arr[idx]
    })?
    testing.expect_exit(101, effect fn() {
        let arr = [1, 2, 3, 4, 5, 6]
        let idx: usize = 9
        let _ = arr[idx]
    })?
    #Ok(())
}

fn test_collections_of_sprint3_composites_and_boxed_pop() {
    // `Vec[Rec32]`: `pop()` returns `Rec32?` (32B payload + tag -> > 32B boxed/multi-word)
    let mut vr: Vec[Rec32] = Vec.new()
    vr.push(Rec32 { a: 1, b: 2, c: 3, d: 4 })
    vr.push(Rec32 { a: 5, b: 6, c: 7, d: 8 })
    match vr.pop() {
        null => testing.fail("expected non-null")?,
        r => testing.assert_eq(r.a + r.d, 13)?,
    }
    testing.assert_eq(vr.len(), 1)?

    // `Map[Rec40, (Str, [Int; 2])]` — boxed record keys + composite values!
    let mut m: Map[Rec40, (Str, [Int; 2])] = Map.new()
    let k1 = Rec40 { a: 1, b: 2, c: 3, d: 4, e: 5 }
    let k2 = Rec40 { a: 1, b: 2, c: 3, d: 4, e: 5 }
    let k3 = Rec40 { a: 9, b: 8, c: 7, d: 6, e: 5 }
    m.insert(k1, ("first" + "!", [10, 20]))
    m.insert(k3, ("second", [30, 40]))
    testing.assert_eq(m.len(), 2)?
    testing.assert(m.contains_key(k2))?

    match m.remove(k2) {
        #Ok((label, arr)) => {
            testing.assert_eq(label, "first!")?
            testing.assert_eq(arr[0] + arr[1], 30)?
        }
        #Missing => testing.fail("expected key present")?,
    }
    testing.assert_eq(m.len(), 1)?

    // `RawVal[Rec40]`
    let rv = RawVal.alloc(Rec40 { a: 11, b: 22, c: 33, d: 44, e: 55 })
    testing.assert_eq(rv.read().c, 33)?
    #Ok(())
}

fn test_inline_vector_index_cow() {
    let mut items = Vec.new[Rec32]()
    for i in 0..64 {
        items.push(Rec32 { a: i, b: i + 1, c: i + 2, d: i + 3 })
    }
    let snapshot = items
    for i in 0..64 {
        let old = items[i]
        items[i] = Rec32 { ..old, d: old.d + 100 }
    }
    testing.assert_eq(snapshot[0].d, 3)?
    testing.assert_eq(snapshot[63].d, 66)?
    testing.assert_eq(items[0].d, 103)?
    testing.assert_eq(items[63].d, 166)?
    #Ok(())
}

// Taking one field must still release siblings and preserve shared boxes.
fn take_first(v: [#Pair(Str, Str) | #Empty]) -> Str {
    match v {
        #Pair(first, _) => first
        #Empty => ""
    }
}

fn take_boxed(v: [#View(Buffer) | #Wide(Int, Int, Int, Int)]) -> Buffer {
    match v {
        #View(view) => view
        #Wide(_, _, _, _) => Buffer.new()
    }
}

fn test_payload_ownership() {
    testing.assert_eq(take_first(#Pair("a" + "b", "c" + "d")), "ab")?
    let boxed: [#View(Buffer) | #Wide(Int, Int, Int, Int)] = #View(Buffer.from_str("keep"))
    let mut copy = take_boxed(boxed)
    copy.push(0x21)
    testing.assert_eq(copy.to_array(), b"keep!")?
    testing.assert_eq(take_boxed(boxed).to_array(), b"keep")?
    #Ok(())
}
