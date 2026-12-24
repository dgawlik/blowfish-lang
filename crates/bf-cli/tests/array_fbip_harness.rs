//! End-to-end integration tests for Sprint 1: runtime-sized `Array[T]` builtin
//! and Perceus FBIP reuse tokens (`drop_reuse` + `alloc_reuse_array`) on array
//! element assignments (`Array[T]` and heap-boxed `[T; N]`).

use std::fs;
use std::process::Command;

fn run_bf_src(name: &str, src: &str, extra_args: &[&str]) -> (bool, String, String) {
    let dir = std::env::temp_dir().join(format!(
        "bf_array_fbip_{}_{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{name}.bf"));
    fs::write(&file, src).unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bf"));
    cmd.args(extra_args);
    cmd.arg(&file);
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap().replace("\r\n", "\n");
    let stderr = String::from_utf8(out.stderr).unwrap().replace("\r\n", "\n");
    let _ = fs::remove_dir_all(&dir);
    (out.status.success(), stdout, stderr)
}

#[test]
fn array_core_operations_and_zero_leaks() {
    let src = r#"
effect fn test_array_core() -> [#Ok(()) | #Fail(Str)] {
    testing.assert_no_leaks(effect fn() {
        let e: Array[Int] = Array.empty()
        let _ = testing.assert_eq(e.len(), 0)
        let _ = testing.assert(e.is_empty())
        let _ = testing.assert_eq(e.get(0), null)

        let mut a = Array.new(4, 10)
        let _ = testing.assert_eq(a.len(), 4)
        let _ = testing.assert(not a.is_empty())
        a[1] = 20
        a[2] = 30
        a[3] = 40
        let _ = testing.assert_eq(a[0], 10)
        let _ = testing.assert_eq(a[1], 20)
        let _ = testing.assert_eq(a[2], 30)
        let _ = testing.assert_eq(a[3], 40)
        let _ = testing.assert_eq(a.get(2), 30)
        let _ = testing.assert_eq(a.get(9), null)
        let _ = testing.assert_eq(a.to_str(), "[10, 20, 30, 40]")

        // `Array.from([T; N])` and equality/hash
        let b = Array.from([10, 20, 30, 40])
        let _ = testing.assert_eq(a, b)
        let _ = testing.assert_eq(a.hash(), b.hash())

        // `Array.from_fn` (empty and non-empty, RC elements)
        let empty_fn = Array.from_fn(0, fn(i: usize) -> Str { "s{i}" })
        let _ = testing.assert_eq(empty_fn.len(), 0)
        let labels = Array.from_fn(3, fn(i: usize) -> Str { "item_{i}" })
        let _ = testing.assert_eq(labels.to_str(), "[item_0, item_1, item_2]")

        // Slicing with all range forms
        let s1 = a.slice(1..3)
        let _ = testing.assert_eq(s1, Array.from([20, 30]))
        let s2 = a.slice(1..=2)
        let _ = testing.assert_eq(s2, Array.from([20, 30]))
        let s3 = a.slice(..2)
        let _ = testing.assert_eq(s3, Array.from([10, 20]))
        let s4 = a.slice(2..)
        let _ = testing.assert_eq(s4, Array.from([30, 40]))
        let s5 = a.slice(..)
        let _ = testing.assert_eq(s5, a)

        // Iteration (`for`, `.iter()`, `.map`, `.filter`, `.fold`)
        let mut sum = 0
        for x in a {
            sum = sum + x
        }
        let _ = testing.assert_eq(sum, 100)

        let mut iter_sum = 0
        for x in a.iter() {
            iter_sum = iter_sum + x
        }
        let _ = testing.assert_eq(iter_sum, 100)

        let doubled = a.map(fn(x: Int) -> Int { x * 2 })
        let _ = testing.assert_eq(doubled, Array.from([20, 40, 60, 80]))

        let big = a.filter(fn(x: Int) -> Bool { x >= 25 })
        let _ = testing.assert_eq(big, Array.from([30, 40]))

        let none_big = a.filter(fn(x: Int) -> Bool { x > 999 })
        let _ = testing.assert_eq(none_big.len(), 0)

        let folded = a.fold(0, fn(acc: Int, x: Int) -> Int { acc + x })
        let _ = testing.assert_eq(folded, 100)
    })
}

effect fn main() {
    match test_array_core() {
        #Ok(_) => io.println("OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("array_core", src, &["run"]);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "OK");
}

#[test]
fn array_assignment_emits_fbip_reuse_tokens_in_ir() {
    let src = r#"
fn update_dyn(mut a: Array[Int], i: usize, v: Int) {
    a[i] = v
}

fn update_boxed_fixed(mut b: [Int; 8], i: usize, v: Int) {
    b[i] = v
}

fn main() {
    let mut a = Array.new(4, 1)
    let mut b = [1, 2, 3, 4, 5, 6, 7, 8]
    update_dyn(mut a, 2, 99)
    update_boxed_fixed(mut b, 3, 77)
    let _ = a[2] + b[3]
}
"#;
    let (ok, post_rc, stderr) =
        run_bf_src("array_ir_rc", src, &["dump", "perceus", "--pass", "post-rc"]);
    assert!(ok, "post-rc dump failed:\n{stderr}");
    assert!(
        post_rc.contains("index_write"),
        "expected index_write in post-rc IR:\n{post_rc}"
    );

    let (ok, post_fbip, stderr) =
        run_bf_src("array_ir_fbip", src, &["dump", "perceus", "--pass", "post-fbip"]);
    assert!(ok, "post-fbip dump failed:\n{stderr}");
    assert!(
        post_fbip.contains("drop_reuse") && post_fbip.contains("alloc_reuse_array"),
        "expected drop_reuse + alloc_reuse_array in post-fbip IR:\n{post_fbip}"
    );

    // Confirm BOTH `update_dyn` (Array[Int]) and `update_boxed_fixed` ([Int; 8]) emit reuse tokens.
    let dyn_sec = post_fbip
        .split("fn update_dyn")
        .nth(1)
        .expect("missing update_dyn")
        .split("\nfn ")
        .next()
        .unwrap();
    assert!(
        dyn_sec.contains("drop_reuse") && dyn_sec.contains("alloc_reuse_array"),
        "update_dyn missing FBIP array reuse token:\n{dyn_sec}"
    );

    let fixed_sec = post_fbip
        .split("fn update_boxed_fixed")
        .nth(1)
        .expect("missing update_boxed_fixed")
        .split("\nfn ")
        .next()
        .unwrap();
    assert!(
        fixed_sec.contains("drop_reuse") && fixed_sec.contains("alloc_reuse_array"),
        "update_boxed_fixed missing FBIP array reuse token:\n{fixed_sec}"
    );
}

#[test]
fn array_fbip_runtime_zero_alloc_unique_and_cow_aliased() {
    let src = r#"
effect fn main() {
    let res = testing.assert_no_leaks(effect fn() {
        // 1. Unique Array[Int] updates: only 1 alloc (Array.new) and >= 100 FBIP reuses.
        let stats_dyn = testing.rc_stats(effect fn() {
            let mut a = Array.new(8, 0)
            for i in 0..100 {
                a[i % 8] = i
            }
            let _ = testing.assert_eq(a[0], 96)
            let _ = testing.assert_eq(a[3], 99)
        })
        let _ = testing.assert_eq(stats_dyn.allocs, 1)
        let _ = testing.assert(stats_dyn.fbip_reuses >= 100)

        // 2. Unique boxed [Int; 8] (> 32B) updates: only 1 alloc ([0; 8]) and >= 50 FBIP reuses.
        let stats_fixed = testing.rc_stats(effect fn() {
            let mut f = [0; 8]
            for i in 0..50 {
                f[i % 8] = i * 3
            }
            let _ = testing.assert_eq(f[1], 147)
        })
        let _ = testing.assert_eq(stats_fixed.allocs, 1)
        let _ = testing.assert(stats_fixed.fbip_reuses >= 50)

        // 3. Aliased Array[Str] update triggers CoW clone, leaving original intact.
        let orig = Array.from(["alpha", "beta", "gamma"])
        let mut copy = orig
        copy[1] = "BETA"
        let _ = testing.assert_eq(orig[1], "beta")
        let _ = testing.assert_eq(copy[1], "BETA")

        // 4. Nested Array[Array[usize]] update mutates inner array in-place via FBIP.
        let stats_nested = testing.rc_stats(effect fn() {
            let mut grid = Array.from_fn(3, fn(r: usize) -> Array[usize] {
                Array.from_fn(3, fn(c: usize) -> usize { r * 10 + c })
            })
            grid[1][2] = 777
            let _ = testing.assert_eq(grid[1][2], 777)
            let _ = testing.assert_eq(grid[0][0], 0)
        })
        // 1 outer array + 3 inner arrays = 4 allocations total; 0 extra allocs on `grid[1][2] = 777`.
        let _ = testing.assert_eq(stats_nested.allocs, 4)
        let _ = testing.assert(stats_nested.fbip_reuses >= 8)
    })
    match res {
        #Ok(_) => io.println("FBIP_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("array_fbip_rt", src, &["run"]);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "FBIP_OK");
}

#[test]
fn array_weak_observer_and_concurrency_and_oob_trap() {
    let src = r#"
effect fn main() {
    // 1. Weak[Array[Int]] observer safety: writing an observed array CoW-clones so
    // the observer never observes mutated contents or dangling memory.
    let res = testing.assert_no_leaks(effect fn() {
        let mut a = Array.from([1, 2, 3])
        let w = Weak.new(a)
        let _ = testing.assert(w.is_alive())
        a[0] = 99
        // Observer still sees original immutable snapshot `[1, 2, 3]` if kept alive,
        // or dies cleanly once original handle is released by CoW.
        let _ = testing.assert_eq(a[0], 99)
        let _ = testing.assert(not w.is_alive())
        let _ = testing.assert_eq(w.upgrade(), null)

        // 2. Cross-thread transfer (MarkShared) + CoW write on both sides.
        let shared = Array.from(["hello", "world"])
        let t = spawn {
            let mut local = shared
            local[1] = "worker"
            local[0] + " " + local[1]
        }
        let mut parent_copy = shared
        parent_copy[1] = "parent"
        let worker_out = t.join()
        let _ = testing.assert_eq(worker_out, "hello worker")
        let _ = testing.assert_eq(parent_copy[1], "parent")
    })
    match res {
        #Ok(_) => {}
        #Fail(msg) => panic(msg),
    }

    // 3. Out-of-bounds write traps cleanly with exit code 101.
    let trap1 = testing.expect_exit(101, effect fn() {
        let mut a = Array.new(2, 5)
        a[5] = 1
    })
    match trap1 {
        #Ok(_) => {}
        #Fail(msg) => panic(msg),
    }
    let trap2 = testing.expect_exit(101, effect fn() {
        let mut e: Array[Int] = Array.empty()
        e[0] = 1
    })
    match trap2 {
        #Ok(_) => io.println("SAFETY_OK"),
        #Fail(msg) => panic(msg),
    }
}
"#;
    let (ok, stdout, stderr) = run_bf_src("array_safety", src, &["run"]);
    assert!(ok, "stderr:\n{stderr}\nstdout:\n{stdout}");
    assert_eq!(stdout.trim(), "SAFETY_OK");
}
