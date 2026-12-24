//! End-to-end integration tests for Sprint 2: Blowfish-written `std::vec::Vec[T]`
//! built on top of `Array[Slot[T]]` with Rust `Vec<T>` parity and FBIP in-place updates.

use std::fs;
use std::process::Command;

fn run_bf_src(name: &str, src: &str) -> (bool, String, String) {
    let dir = std::env::temp_dir().join(format!(
        "bf_std_vec_{}_{}",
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
fn std_vec_rust_parity_operations_and_zero_leaks() {
    let src = r#"
use std::vec::Vec

effect fn main() {
    let res = testing.assert_no_leaks(effect fn() {
        // Construction & capacity
        let mut v = Vec.new[Int]()
        let _ = testing.assert_eq(v.len(), 0)
        let _ = testing.assert(v.is_empty())
        let _ = testing.assert_eq(v.capacity(), 0)
        let _ = testing.assert_eq(v.first(), null)
        let _ = testing.assert_eq(v.last(), null)
        let _ = testing.assert_eq(v.pop(), null)

        // Geometric growth on push
        for i in 0..10 {
            v.push(i * 10)
        }
        let _ = testing.assert_eq(v.len(), 10)
        let _ = testing.assert(v.capacity() >= 10)
        let _ = testing.assert_eq(v.first(), 0)
        let _ = testing.assert_eq(v.last(), 90)
        let _ = testing.assert_eq(v[3], 30)
        let _ = testing.assert_eq(v.get(3), 30)
        let _ = testing.assert_eq(v.get(99), null)
        v[3] = 333
        let _ = testing.assert_eq(v[3], 333)
        let _ = testing.assert_eq(v.pop(), 90)
        let _ = testing.assert_eq(v.len(), 9)

        // reserve, reserve_exact, shrink_to, shrink_to_fit
        v.reserve(20)
        let _ = testing.assert(v.capacity() >= 29)
        v.shrink_to(12)
        let _ = testing.assert_eq(v.capacity(), 12)
        v.shrink_to_fit()
        let _ = testing.assert_eq(v.capacity(), 9)
        v.reserve_exact(3)
        let _ = testing.assert_eq(v.capacity(), 12)

        // insert, remove, swap_remove, swap
        let mut a = Vec.from(Array.from([1, 2, 4, 5]))
        a.insert(2, 3)
        let _ = testing.assert_eq(a.to_str(), "[1, 2, 3, 4, 5]")
        let r1 = a.remove(1)
        let _ = testing.assert_eq(r1, 2)
        let _ = testing.assert_eq(a.to_str(), "[1, 3, 4, 5]")
        let r2 = a.swap_remove(1)
        let _ = testing.assert_eq(r2, 3)
        let _ = testing.assert_eq(a.to_str(), "[1, 5, 4]")
        a.swap(0, 2)
        let _ = testing.assert_eq(a.to_str(), "[4, 5, 1]")

        // reverse, split_off, drain, slice, append, extend
        a.reverse()
        let _ = testing.assert_eq(a.to_str(), "[1, 5, 4]")
        let mut b = Vec.from_elem(9, 2)
        a.append(mut b)
        let _ = testing.assert_eq(b.len(), 0)
        let _ = testing.assert_eq(a.to_str(), "[1, 5, 4, 9, 9]")

        let tail = a.split_off(3)
        let _ = testing.assert_eq(a.to_str(), "[1, 5, 4]")
        let _ = testing.assert_eq(tail.to_str(), "[9, 9]")

        a.extend_from_array(Array.from([7, 8]))
        a.extend_from_vec(tail)
        let _ = testing.assert_eq(a.to_str(), "[1, 5, 4, 7, 8, 9, 9]")

        let mid = a.slice(1, 4)
        let _ = testing.assert_eq(mid.to_str(), "[5, 4, 7]")
        let drained = a.drain(2, 5)
        let _ = testing.assert_eq(drained.to_str(), "[4, 7, 8]")
        let _ = testing.assert_eq(a.to_str(), "[1, 5, 9, 9]")

        // dedup, retain, truncate, resize, resize_with, clear
        a.dedup()
        let _ = testing.assert_eq(a.to_str(), "[1, 5, 9]")
        a.retain(fn(x: Int) -> Bool { x >= 5 })
        let _ = testing.assert_eq(a.to_str(), "[5, 9]")
        a.resize(4, 10)
        let _ = testing.assert_eq(a.to_str(), "[5, 9, 10, 10]")
        let mut next_val = 100
        a.resize_with(6, fn() -> Int { 42 })
        let _ = testing.assert_eq(a.to_str(), "[5, 9, 10, 10, 42, 42]")
        a.truncate(2)
        let _ = testing.assert_eq(a.to_str(), "[5, 9]")
        a.clear()
        let _ = testing.assert(a.is_empty())
        let _ = testing.assert(a.capacity() >= 2)
        let _ = next_val
    })
    match res {
        #Ok(_) => io.println("PARITY_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("parity", src);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "PARITY_OK");
}

#[test]
fn std_vec_sort_search_hofs_iter_and_interfaces() {
    let src = r#"
use std::vec::Vec

effect fn main() {
    let res = testing.assert_no_leaks(effect fn() {
        let mut nums = Vec.from(Array.from([5, 1, 4, 2, 8, 3, 7, 6, 2]))
        nums.sort()
        let _ = testing.assert_eq(nums.to_str(), "[1, 2, 2, 3, 4, 5, 6, 7, 8]")
        let _ = testing.assert(nums.contains(7))
        let _ = testing.assert(not nums.contains(99))
        let _ = testing.assert_eq(nums.position(fn(x: Int) -> Bool { x == 4 }), 4)

        match nums.binary_search(6) {
            #Ok(idx) => { let _ = testing.assert_eq(idx, 6) }
            #Err(_) => panic("expected #Ok(6)"),
        }
        match nums.binary_search(0) {
            #Err(pos) => { let _ = testing.assert_eq(pos, 0) }
            #Ok(_) => panic("expected #Err(0)"),
        }

        // starts_with / ends_with / Eq / Ord / Hashable / From[Array[T]]
        let p = Vec.from(Array.from([1, 2, 2]))
        let s = Vec.from(Array.from([7, 8]))
        let _ = testing.assert(nums.starts_with(p))
        let _ = testing.assert(nums.ends_with(s))

        let v1 = Vec.from(Array.from([1, 2, 3]))
        let v2 = Array.from([1, 2, 3]).to[Vec[Int]]()
        let v3 = Vec.from(Array.from([1, 2, 4]))
        let _ = testing.assert_eq(v1, v2)
        let _ = testing.assert_eq(v1.hash(), v2.hash())
        let _ = testing.assert(v1 < v3)
        let _ = testing.assert(v3 > v1)
        let _ = testing.assert_eq(v1.to_array(), Array.from([1, 2, 3]))

        // `for x in v`, `v.iter()`, `map`, `filter`, `fold`, `any`, `all`
        let mut total = 0
        for x in v1 {
            total = total + x
        }
        let _ = testing.assert_eq(total, 6)

        let mut total2 = 0
        for x in v1.iter() {
            total2 = total2 + x
        }
        let _ = testing.assert_eq(total2, 6)

        let mapped = v1.map(fn(x: Int) -> Str { "n{x}" })
        let _ = testing.assert_eq(mapped.to_str(), "[n1, n2, n3]")
        let filtered = nums.filter(fn(x: Int) -> Bool { x % 2 == 0 })
        let _ = testing.assert_eq(filtered.to_str(), "[2, 2, 4, 6, 8]")
        let folded = v1.fold(10, fn(acc: Int, x: Int) -> Int { acc + x })
        let _ = testing.assert_eq(folded, 16)
        let _ = testing.assert(v1.any(fn(x: Int) -> Bool { x == 2 }))
        let _ = testing.assert(v1.all(fn(x: Int) -> Bool { x > 0 }))
    })
    match res {
        #Ok(_) => io.println("SORT_HOF_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("sort_hof", src);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "SORT_HOF_OK");
}

#[test]
fn std_vec_nullable_elements_fbip_and_nested_index_modify() {
    let src = r#"
use std::vec::Vec

effect fn main() {
    let res = testing.assert_no_leaks(effect fn() {
        // 1. Lossless nullable elements `Vec[Int?]` (Slot[T] avoids T?? flattening).
        let mut opt_v = Vec.new[Int?]()
        opt_v.push(1)
        opt_v.push(null)
        opt_v.push(3)
        let _ = testing.assert_eq(opt_v.len(), 3)
        match opt_v.try_get(1) {
            #Ok(val) => { let _ = testing.assert_eq(val, null) }
            #OutOfBounds => panic("index 1 must be in bounds"),
        }
        match opt_v.try_get(9) {
            #OutOfBounds => {}
            #Ok(_) => panic("index 9 must be out of bounds"),
        }
        match opt_v.try_pop() {
            #Ok(v) => { let _ = testing.assert_eq(v, 3) }
            #Empty => panic("expected 3"),
        }
        match opt_v.try_pop() {
            #Ok(v) => { let _ = testing.assert_eq(v, null) }
            #Empty => panic("expected null element, not #Empty"),
        }
        let _ = opt_v.try_pop()
        match opt_v.try_pop() {
            #Empty => {}
            #Ok(_) => panic("expected #Empty"),
        }

        // 2. FBIP zero-extra-alloc push/set/pop within pre-reserved capacity.
        let stats_push = testing.rc_stats(effect fn() {
            let mut v = Vec.with_capacity[Int](64)
            for i in 0..64 {
                v.push(i)
            }
            for i in 0..64 {
                v[i] = v[i] * 2
            }
            let _ = testing.assert_eq(v[63], 126)
            for _ in 0..64 {
                let _ = v.pop()
            }
        })
        // Exactly 1 heap allocation (backing Array[Slot[Int]] of cap 64); 0 allocs on 192 writes!
        let _ = testing.assert_eq(stats_push.allocs, 1)
        let _ = testing.assert(stats_push.fbip_reuses >= 192)

        // 3. Aliased CoW isolation with RC elements (`Vec[Str]`).
        let mut s1 = Vec.new[Str]()
        s1.push("hello")
        s1.push("world")
        let s2 = s1
        s1[1] = "blowfish"
        s1.push("!")
        let _ = testing.assert_eq(s2.to_str(), "[hello, world]")
        let _ = testing.assert_eq(s1.to_str(), "[hello, blowfish, !]")

        // 4. Nested `Vec[Vec[Int]]` mutation via `IndexMut::index_modify` (zero extra clones!).
        let stats_nested = testing.rc_stats(effect fn() {
            let mut grid = Vec.with_capacity[Vec[Int]](2)
            grid.push(Vec.with_capacity[Int](8))
            grid.push(Vec.with_capacity[Int](8))
            for i in 0..8 {
                grid[0].push(i)
            }
            grid[0][4] = 999
            let _ = testing.assert_eq(grid[0][4], 999)
            let _ = testing.assert_eq(grid[0].len(), 8)
        })
        // 1 outer backing array + 2 inner backing arrays = 3 allocs total, 0 extra clones!
        let _ = testing.assert_eq(stats_nested.allocs, 3)
    })
    match res {
        #Ok(_) => {}
        #Fail(msg) => panic(msg),
    }

    // 5. Out-of-bounds traps.
    let trap = testing.expect_exit(101, effect fn() {
        let v = Vec.new[Int]()
        let _ = v[0]
    })
    match trap {
        #Ok(_) => io.println("FBIP_NESTED_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("fbip_nested", src);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "FBIP_NESTED_OK");
}
