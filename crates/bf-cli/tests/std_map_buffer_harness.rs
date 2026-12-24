//! End-to-end integration tests for Sprint 3:
//! - Pure Blowfish `std::map::Map[K, V]` built on top of `Array`
//! - Pure Blowfish `std::buffer::Buffer` built on top of `Vec[u8]`
//! - Re-exports via `std::collections`

use std::fs;
use std::process::Command;

fn run_bf_src(name: &str, src: &str) -> (bool, String, String) {
    let dir = std::env::temp_dir().join(format!(
        "bf_std_map_buf_{}_{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{name}.bf"));
    fs::write(&file, src).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_bf"))
        .args(["run", file.to_str().unwrap()])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap().replace("\r\n", "\n");
    let stderr = String::from_utf8(out.stderr).unwrap().replace("\r\n", "\n");
    let _ = fs::remove_dir_all(&dir);
    (out.status.success(), stdout, stderr)
}

#[test]
fn std_map_crud_rehash_tombstones_nested_and_fbip() {
    let src = r#"
use std::vec::Vec
use std::map::Map

effect fn main() {
    let res = testing.assert_no_leaks(effect fn() {
        // 1. Core CRUD, indexing, lossless nullable values
        let mut m = Map.new[Str, Int]()
        let _ = testing.assert(m.is_empty())
        let _ = testing.assert_eq(m.len(), 0)
        let _ = testing.assert_eq(m.get("a"), null)
        let _ = testing.assert(not m.contains_key("a"))

        let prev1 = m.insert("a", 10)
        let _ = testing.assert_eq(prev1, null)
        let prev2 = m.insert("a", 20)
        let _ = testing.assert_eq(prev2, 10)
        m["b"] = 30
        let _ = testing.assert_eq(m["a"], 20)
        let _ = testing.assert_eq(m["b"], 30)
        let _ = testing.assert_eq(m.len(), 2)
        let _ = testing.assert_eq(m.get_or_insert("c", 40), 40)
        let _ = testing.assert_eq(m.get_or_insert("c", 999), 40)

        match m.remove("a") {
            #Ok(v) => { let _ = testing.assert_eq(v, 20) }
            #Missing => panic("expected #Ok(20)"),
        }
        match m.remove("a") {
            #Missing => {}
            #Ok(_) => panic("expected #Missing"),
        }
        let _ = testing.assert_eq(m.len(), 2)

        // Lossless Map[Str, Int?]
        let mut opt_m = Map.new[Str, Int?]()
        let _ = opt_m.insert("present_null", null)
        let _ = opt_m.insert("present_val", 7)
        match opt_m.try_get("present_null") {
            #Ok(v) => { let _ = testing.assert_eq(v, null) }
            #Missing => panic("present_null must exist"),
        }
        match opt_m.try_get("absent") {
            #Missing => {}
            #Ok(_) => panic("absent must be #Missing"),
        }

        // 2. High-volume rehash + tombstone saturation + retain + iter + views
        let mut big = Map.new[Int, Str]()
        for i in 0..120 {
            let _ = big.insert(i, "v{i}")
        }
        let _ = testing.assert_eq(big.len(), 120)
        for i in 0..80 {
            match big.remove(i) {
                #Ok(s) => { let _ = testing.assert_eq(s, "v{i}") }
                #Missing => panic("missing key during delete"),
            }
        }
        let _ = testing.assert_eq(big.len(), 40)
        for i in 50..150 {
            let _ = big.insert(i, "w{i}")
        }
        let _ = testing.assert_eq(big.len(), 100)
        for i in 50..150 {
            let _ = testing.assert_eq(big[i], "w{i}")
        }
        for i in 0..50 {
            let _ = testing.assert(not big.contains_key(i))
        }

        let mut iter_count: usize = 0
        for (k, v) in big {
            let _ = testing.assert_eq(v, "w{k}")
            iter_count = iter_count + 1
        }
        let _ = testing.assert_eq(iter_count, 100)
        let _ = testing.assert_eq(big.keys().len(), 100)
        let _ = testing.assert_eq(big.values().len(), 100)
        let _ = testing.assert_eq(big.entries().len(), 100)

        big.retain(fn(k: Int, _v: Str) -> Bool { k >= 140 })
        let _ = testing.assert_eq(big.len(), 10)
        big.clear()
        let _ = testing.assert(big.is_empty())

        // 3. Order-independent Eq & Hashable across different capacities
        let mut m1 = Map.new[Str, Int]()
        m1["one"] = 1
        m1["two"] = 2
        m1["three"] = 3
        let mut m2 = Map.with_capacity[Str, Int](32)
        m2["three"] = 3
        m2["one"] = 1
        m2["two"] = 2
        let _ = testing.assert_eq(m1, m2)
        let _ = testing.assert_eq(m1.hash(), m2.hash())

        // 4. Aliased CoW isolation
        let m3 = m1
        m1["one"] = 999
        let _ = testing.assert_eq(m3["one"], 1)
        let _ = testing.assert_eq(m1["one"], 999)

        // 5. FBIP zero-extra-alloc inserts/updates within pre-reserved capacity
        let stats_map = testing.rc_stats(effect fn() {
            let mut fast = Map.with_capacity[Int, Int](32)
            for i in 0..20 {
                fast[i] = i * 2
            }
            for i in 0..20 {
                fast[i] = fast[i] + 1
            }
            let _ = testing.assert_eq(fast[19], 39)
        })
        // Exactly 1 bucket array allocation; all 40 inserts/updates reuse in-place via FBIP!
        let _ = testing.assert_eq(stats_map.allocs, 1)
        let _ = testing.assert(stats_map.fbip_reuses >= 40)

        // 6. Nested IndexMut (`Map[Str, Vec[Int]]`): zero extra clones
        let mut groups = Map.new[Str, Vec[Int]]()
        groups["nums"] = Vec.with_capacity[Int](8)
        groups["nums"].push(10)
        groups["nums"].push(20)
        groups["nums"][1] = 25
        let _ = testing.assert_eq(groups["nums"].to_str(), "[10, 25]")
    })
    match res {
        #Ok(_) => {}
        #Fail(msg) => panic(msg),
    }

    // 7. Indexing missing key traps cleanly
    let trap = testing.expect_exit(101, effect fn() {
        let m = Map.new[Str, Int]()
        let _ = m["nope"]
    })
    match trap {
        #Ok(_) => io.println("MAP_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("std_map", src);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "MAP_OK");
}

#[test]
fn std_buffer_endian_slice_fbip_and_zero_leaks() {
    let src = r#"
use std::vec::Vec
use std::buffer::Buffer

effect fn main() {
    let res = testing.assert_no_leaks(effect fn() {
        // 1. Constructors & conversions (`From[Array[u8]]`, `From[Vec[u8]]`, `From[Str]`)
        let mut buf = Buffer.new()
        let _ = testing.assert(buf.is_empty())
        let _ = testing.assert_eq(buf.len(), 0)
        buf.push_str("Hello")
        buf.push(32)
        buf.push_str("BF")
        let _ = testing.assert_eq(buf.len(), 8)
        let _ = testing.assert_eq(buf[0], 72)
        let _ = testing.assert_eq(buf.find_byte(32), 5)
        let _ = testing.assert_eq(buf.find_byte(255), null)

        let from_s = "Hello BF".to[Buffer]()
        let _ = testing.assert_eq(buf, from_s)
        let _ = testing.assert_eq(buf.hash(), from_s.hash())

        let arr = buf.to_array()
        let from_a = arr.to[Buffer]()
        let _ = testing.assert_eq(buf, from_a)

        let prefix = Buffer.from_str("Hello")
        let suffix = Buffer.from_str("BF")
        let _ = testing.assert(buf.starts_with(prefix))
        let _ = testing.assert(buf.ends_with(suffix))

        // 2. Slicing, split_off, append, truncate, resize, mutation, iteration
        match buf.slice(0, 5) {
            #Ok(s) => { let _ = testing.assert_eq(s, prefix) }
            #OutOfBounds => panic("valid slice"),
        }
        match buf.slice(5, 99) {
            #OutOfBounds => {}
            #Ok(_) => panic("expected #OutOfBounds"),
        }
        let mut work = buf
        let tail = work.split_off(5)
        let _ = testing.assert_eq(work, prefix)
        let _ = testing.assert_eq(tail, Buffer.from_str(" BF"))
        work.append(tail)
        let _ = testing.assert_eq(work, buf)
        work[0] = 104
        let _ = testing.assert_eq(buf[0], 72)
        let _ = testing.assert_eq(work[0], 104)

        let mut byte_sum: Int = 0
        for b in prefix {
            byte_sum = byte_sum + b
        }
        let _ = testing.assert_eq(byte_sum, 500)

        // 3. Binary endian readers & writers (u16, u32, u64 BE & LE)
        let mut wire = Buffer.with_capacity(28)
        wire.write_u16_be(0x1234)
        wire.write_u16_le(0x5678)
        wire.write_u32_be(0x11223344)
        wire.write_u32_le(0xAABBCCDD)
        wire.write_u64_be(0x0102030405060708)
        wire.write_u64_le(0x1020304050607080)
        let _ = testing.assert_eq(wire.len(), 28)

        match wire.read_u16_be(0) {
            #Ok(v) => { let _ = testing.assert_eq(v, 0x1234) }
            #OutOfBounds => panic("u16_be"),
        }
        match wire.read_u16_le(2) {
            #Ok(v) => { let _ = testing.assert_eq(v, 0x5678) }
            #OutOfBounds => panic("u16_le"),
        }
        match wire.read_u32_be(4) {
            #Ok(v) => { let _ = testing.assert_eq(v, 0x11223344) }
            #OutOfBounds => panic("u32_be"),
        }
        match wire.read_u32_le(8) {
            #Ok(v) => { let _ = testing.assert_eq(v, 0xAABBCCDD) }
            #OutOfBounds => panic("u32_le"),
        }
        match wire.read_u64_be(12) {
            #Ok(v) => { let _ = testing.assert_eq(v, 0x0102030405060708) }
            #OutOfBounds => panic("u64_be"),
        }
        match wire.read_u64_le(20) {
            #Ok(v) => { let _ = testing.assert_eq(v, 0x1020304050607080) }
            #OutOfBounds => panic("u64_le"),
        }
        match wire.read_u64_be(24) {
            #OutOfBounds => {}
            #Ok(_) => panic("expected #OutOfBounds on short read"),
        }

        // 4. FBIP zero-extra-alloc writes inside pre-reserved Buffer
        let stats_buf = testing.rc_stats(effect fn() {
            let mut b = Buffer.with_capacity(64)
            for i in 0..64 {
                let byte: u8 = i.trunc_to_u8()
                b.push(byte)
            }
            for i in 0..64 {
                b[i] = bit_xor(b[i], 0xFF)
            }
            let _ = testing.assert_eq(b[0], 0xFF)
            let _ = testing.assert_eq(b[63], 0xC0)
        })
        let _ = testing.assert_eq(stats_buf.allocs, 1)
        let _ = testing.assert(stats_buf.fbip_reuses >= 128)
    })
    match res {
        #Ok(_) => io.println("BUFFER_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("std_buffer", src);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "BUFFER_OK");
}

#[test]
fn std_map_hash_collisions_nested_maps_and_buffer_combinators() {
    let src = r#"
use std::vec::Vec
use std::map::Map
use std::buffer::Buffer

/// Adversarial key type where EVERY distinct key collides to the exact same hash (`42`),
/// exercising linear probing chains, tombstone reuse without duplicate insertion, and rehashes.
type CollideKey = { id: Int }

impl Eq for CollideKey {
    fn eq(self, other: CollideKey) -> Bool {
        self.id == other.id
    }
}

impl Hashable for CollideKey {
    fn hash(self) -> u64 {
        42
    }
}

impl Display for CollideKey {
    fn to_str(self) -> Str {
        "K({self.id})"
    }
}

effect fn main() {
    let res = testing.assert_no_leaks(effect fn() {
        // 1. Adversarial 100% hash-collision chain + delete + update + tombstone reuse + rehash
        let mut cm = Map.new[CollideKey, Int]()
        for i in 0..25 {
            let _ = cm.insert(CollideKey { id: i }, i * 100)
        }
        let _ = testing.assert_eq(cm.len(), 25)
        // Delete odd keys to interleave tombstones across the collision chain
        for i in 0..25 {
            if i % 2 == 1 {
                match cm.remove(CollideKey { id: i }) {
                    #Ok(v) => { let _ = testing.assert_eq(v, i * 100) }
                    #Missing => panic("missing odd colliding key"),
                }
            }
        }
        let _ = testing.assert_eq(cm.len(), 13)
        // Update surviving even keys (must NOT duplicate at earlier tombstones!)
        for i in 0..25 {
            if i % 2 == 0 {
                let prev = cm.insert(CollideKey { id: i }, i * 1000)
                let _ = testing.assert_eq(prev, i * 100)
            }
        }
        let _ = testing.assert_eq(cm.len(), 13)
        // Re-insert new colliding keys (reusing tombstones) and verify all values
        for i in 100..120 {
            let _ = cm.insert(CollideKey { id: i }, i)
        }
        let _ = testing.assert_eq(cm.len(), 33)
        for i in 0..25 {
            if i % 2 == 0 {
                let _ = testing.assert_eq(cm[CollideKey { id: i }], i * 1000)
            } else {
                let _ = testing.assert(not cm.contains_key(CollideKey { id: i }))
            }
        }
        for i in 100..120 {
            let _ = testing.assert_eq(cm[CollideKey { id: i }], i)
        }

        // 2. Display formatting & empty map equality/hash
        let e1 = Map.new[Str, Int]()
        let e2 = Map.with_capacity[Str, Int](16)
        let _ = testing.assert_eq(e1, e2)
        let _ = testing.assert_eq(e1.hash(), e2.hash())
        let _ = testing.assert_eq(e1.to_str(), "\{}")
        let mut single = Map.new[CollideKey, Int]()
        single[CollideKey { id: 7 }] = 99
        let _ = testing.assert_eq(single.to_str(), "\{K(7): 99}")

        // 3. Nested Map[Str, Map[Str, Int]] deep IndexMut mutation + FBIP
        let mut matrix = Map.new[Str, Map[Str, Int]]()
        matrix["row0"] = Map.with_capacity[Str, Int](8)
        matrix["row0"]["a"] = 1
        matrix["row0"]["b"] = 2
        matrix["row0"]["a"] = 10
        let _ = testing.assert_eq(matrix["row0"]["a"], 10)
        let _ = testing.assert_eq(matrix["row0"]["b"], 2)

        // 4. Buffer Ord, Display, map, filter, fold, and overflow-safe OOB endian checks
        let ba = Buffer.from_str("abc")
        let bb = Buffer.from_str("abd")
        match ba.cmp(bb) {
            #Less => {}
            _ => panic("expected abc < abd"),
        }
        let _ = testing.assert_eq(ba.to_str(), "Buffer[97, 98, 99]")
        let upper = ba.map(fn(b: u8) -> u8 { b - 32 })
        let _ = testing.assert_eq(Buffer.from_vec(upper), Buffer.from_str("ABC"))
        let only_b = ba.filter(fn(b: u8) -> Bool { b == 98 })
        let _ = testing.assert_eq(only_b, Buffer.from_str("b"))
        let folded: Int = ba.fold(0, fn(acc: Int, b: u8) -> Int { acc + b })
        let _ = testing.assert_eq(folded, 294)

        let tiny = Buffer.from_str("x")
        match tiny.read_u16_be(0) {
            #OutOfBounds => {}
            #Ok(_) => panic("1-byte buffer cannot read u16"),
        }
        match tiny.read_u64_le(1000000) {
            #OutOfBounds => {}
            #Ok(_) => panic("huge offset must return #OutOfBounds"),
        }
    })
    match res {
        #Ok(_) => io.println("STRESS_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("std_map_buf_stress", src);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "STRESS_OK");
}

#[test]
fn sprint4_prelude_auto_import_array_boundaries_and_composite_eq() {
    // Zero `use std::vec/map/buffer` statements: Vec, Map, and Buffer resolve from prelude.
    let src = r#"
use std::meta

type Payload = {
    tags: Vec[Str],
    meta: Map[Str, Int],
    raw: Buffer,
    opt: Vec[Int]?,
}

effect fn main(args: Array[Str]) {
    let _ = args.len()
    let res = testing.assert_no_leaks(effect fn() {
        // 1. `b"..."` is `Array[u8]`, `Str.as_bytes()` -> `Array[u8]`, `Str.from_utf8(Array[u8])`
        let lit: Array[u8] = b"hello"
        let bytes: Array[u8] = "hello".as_bytes()
        let _ = testing.assert_eq(lit, bytes)
        match Str.from_utf8(lit) {
            #Ok(s) => { let _ = testing.assert_eq(s, "hello") }
            #InvalidUtf8(_) => panic("expected valid utf8"),
        }
        let buf = Buffer.from_str("hello")
        match buf.to_str_utf8() {
            #Ok(s) => { let _ = testing.assert_eq(s, "hello") }
            #InvalidUtf8(_) => panic("expected valid utf8 from Buffer"),
        }

        // 2. Structural Eq on composites containing Vec / Map / Buffer with DIFFERENT capacities
        let mut t1 = Vec.new[Str]()
        t1.push("a")
        t1.push("b")
        let mut t2 = Vec.with_capacity[Str](32)
        t2.push("a")
        t2.push("b")

        let mut m1 = Map.new[Str, Int]()
        m1["x"] = 1
        m1["y"] = 2
        let mut m2 = Map.with_capacity[Str, Int](32)
        m2["y"] = 2
        m2["x"] = 1

        let mut b1 = Buffer.new()
        b1.push_str("ok")
        let mut b2 = Buffer.with_capacity(64)
        b2.push_str("ok")

        let mut o1 = Vec.new[Int]()
        o1.push(7)
        let mut o2 = Vec.with_capacity[Int](16)
        o2.push(7)

        let p1 = Payload { tags: t1, meta: m1, raw: b1, opt: o1 }
        let p2 = Payload { tags: t2, meta: m2, raw: b2, opt: o2 }
        let _ = testing.assert(p1 == p2)
        let _ = testing.assert(not (p1 != p2))
        let _ = testing.assert_eq(p1, p2)

        // Tuple & fixed array containing prelude collections
        let pair1 = (p1, b"xy")
        let pair2 = (p2, "xy".as_bytes())
        let _ = testing.assert(pair1 == pair2)

        // 3. `meta.field_names[T]()` returns `Array[Str]`
        let fnames: Array[Str] = meta.field_names[Payload]()
        let _ = testing.assert_eq(fnames.len(), 4)
        let _ = testing.assert_eq(fnames[0], "meta")
        let _ = testing.assert_eq(fnames[3], "tags")

        // 4. Iterator `.map`/`.filter` produces prelude `Vec[T]`
        let chars: Vec[Str] = "abc".chars().map(fn(c) { c.to_str() })
        let _ = testing.assert_eq(chars.len(), 3)
        let _ = testing.assert_eq(chars[1], "b")
    })
    match res {
        #Ok(_) => io.println("SPRINT4_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("sprint4_prelude", src);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "SPRINT4_OK");
}
