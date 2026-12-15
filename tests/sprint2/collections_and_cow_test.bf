//! Sprint 2 `Vec[T]`, `Map[K, V]`, CoW Aliasing, CoW Snapshot Iteration,
//! Overflow-Safe `for a..=b`, `Vec[Int?]` `get` vs `try_get`, and Float Hash Canonicalization.

use std::testing

fn test_vec_operations_and_cow_nested() {
    let mut v = Vec.with_capacity[Int](2)
    testing.assert(v.is_empty())?
    for i in 0..10 {
        v.push(i * 10)
    }
    testing.assert_eq(v.len(), 10)?
    testing.assert(v.cap() >= 10)?
    testing.assert_eq(v[0], 0)?
    testing.assert_eq(v[9], 90)?

    // CoW aliasing on nested `Vec[Vec[Str]]`
    let mut inner = Vec.new[Str]()
    inner.push("one" + "!")
    inner.push("two" + "!")

    let mut outer = Vec.new[Vec[Str]]()
    outer.push(inner)
    let snapshot = outer

    let mut inner2 = Vec.new[Str]()
    inner2.push("three" + "!")
    outer.push(inner2)
    outer[0] = inner2

    testing.assert_eq(snapshot.len(), 1)?
    testing.assert_eq(snapshot[0][0], "one!")?
    testing.assert_eq(outer.len(), 2)?
    testing.assert_eq(outer[0][0], "three!")?

    // `pop`, `swap_remove`, `shrink_to_fit`, `clear`
    let popped = v.pop()?
    testing.assert_eq(popped, 90)?
    let swapped = v.swap_remove(1)?
    testing.assert_eq(swapped, 10)?
    testing.assert_eq(v[1], 80)?
    v.shrink_to_fit()
    testing.assert_eq(v.cap(), v.len())?
    v.clear()
    testing.assert(v.is_empty())?
    let empty_pop = match v.pop() {
        #Empty => true,
        _ => false,
    }
    testing.assert(empty_pop)?
    #Ok(())
}

fn test_vec_nullable_get_vs_try_get() {
    let mut v = Vec.new[Int?]()
    v.push(10)
    v.push(null)
    v.push(30)

    // `get` flattens `Int?? == Int?`
    testing.assert_eq(v.get(0) ?? -1, 10)?
    testing.assert_eq(v.get(1) ?? -1, -1)?
    testing.assert_eq(v.get(99) ?? -1, -1)?

    // `try_get` distinguishes stored `null` from `#OutOfBounds`!
    let at_1 = match v.try_get(1) {
        #Ok(x) => x == null,
        #OutOfBounds => false,
    }
    let at_99 = match v.try_get(99) {
        #Ok(_) => false,
        #OutOfBounds => true,
    }
    testing.assert(at_1)?
    testing.assert(at_99)?
    #Ok(())
}

fn test_map_insert_overwrite_remove_cow_and_order_independence() {
    let mut m = Map.new[Str, Int]()
    for i in 0..50 {
        let k = "key_{i}"
        m.insert(k, i)
    }
    testing.assert_eq(m.len(), 50)?

    // Overwrite existing keys (must drop old heap keys cleanly)
    for i in 0..10 {
        m["key_{i}"] = i * 100
    }
    testing.assert_eq(m.len(), 50)?
    testing.assert_eq(m["key_5"], 500)?

    // CoW alias before heavy backward-shift deletions
    let backup = m

    // Remove every even key -> exercises linear-probing backward-shift deletion
    for i in 0..50 {
        if i % 2 == 0 {
            let removed = m.remove("key_{i}")?
            let expected = if i < 10 { i * 100 } else { i }
            testing.assert_eq(removed, expected)?
        }
    }
    testing.assert_eq(m.len(), 25)?
    testing.assert_eq(backup.len(), 50)?

    // Verify all 25 odd keys are still reachable after backward shifts!
    for i in 0..50 {
        let k = "key_{i}"
        if i % 2 == 1 {
            testing.assert(m.contains_key(k))?
            let expected = if i < 10 { i * 100 } else { i }
            testing.assert_eq(m[k], expected)?
        } else {
            testing.assert(not m.contains_key(k))?
            let is_missing = match m.try_get(k) {
                #Missing => true,
                _ => false,
            }
            testing.assert(is_missing)?
        }
    }

    // Order-independent equality and hashing
    let mut m1 = Map.new[Str, Int]()
    m1.insert("a", 1)
    m1.insert("b", 2)
    m1.insert("c", 3)

    let mut m2 = Map.new[Str, Int]()
    m2.insert("c", 3)
    m2.insert("a", 1)
    m2.insert("b", 2)

    testing.assert_eq(m1, m2)?
    testing.assert_eq(m1.hash(), m2.hash())?

    // Float `-0.0` / `+0.0` canonicalization in Map & hash
    let pos_zero = 0.0
    let neg_zero = -0.0
    testing.assert_eq(pos_zero.hash(), neg_zero.hash())?
    let mut fm = Map.new[f64, Str]()
    fm.insert(pos_zero, "zero")
    testing.assert_eq(fm.get(neg_zero) ?? "miss", "zero")?
    #Ok(())
}

fn test_cow_snapshot_mutation_during_iteration() {
    // Mutating `Vec` while iterating it MUST iterate the original immutable snapshot!
    let mut v = Vec.new[Int]()
    v.push(1)
    v.push(2)
    v.push(3)

    let mut sum = 0
    for item in v {
        sum = sum + item
        v.push(item * 10)
        v[0] = 999
    }
    testing.assert_eq(sum, 6)?
    testing.assert_eq(v.len(), 6)?
    testing.assert_eq(v[0], 999)?
    testing.assert_eq(v[3], 10)?
    testing.assert_eq(v[4], 20)?
    testing.assert_eq(v[5], 30)?

    // Clearing a `Vec[Str]` inside `for s in vs` must NOT cause use-after-free!
    let mut vs = Vec.new[Str]()
    vs.push("first" + "_s")
    vs.push("second" + "_s")
    vs.push("third" + "_s")
    let mut joined = ""
    for s in vs {
        vs.clear()
        joined = joined + s + ","
    }
    testing.assert_eq(joined, "first_s,second_s,third_s,")?
    testing.assert(vs.is_empty())?

    // Mutating `Bytes` during `for b in buf`
    let mut buf = Bytes.from("abc")
    let mut bsum: u64 = 0
    for byte in buf {
        bsum = bsum + byte
        buf.push(0xFF)
    }
    testing.assert_eq(bsum, 97 + 98 + 99)?
    testing.assert_eq(buf.len(), 6)?
    #Ok(())
}

fn test_overflow_safe_inclusive_range_and_continue_break() {
    // `250..=255` as `u8` MUST NOT trap on `255 + 1`!
    let lo: u8 = 250
    let hi: u8 = 255
    let mut count = 0
    let mut acc: u64 = 0
    for x in lo..=hi {
        if x == 252 {
            continue
        }
        count = count + 1
        acc = acc + x
    }
    testing.assert_eq(count, 5)?
    testing.assert_eq(acc, 250 + 251 + 253 + 254 + 255)?

    // Break out of range loop
    let mut stopped = 0
    for i in 0..100 {
        if i == 7 {
            stopped = i
            break
        }
    }
    testing.assert_eq(stopped, 7)?
    #Ok(())
}
