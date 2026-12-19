use std::testing
use std::collections::Vec
use std::math
use std::math::{TAU, gcd}
use std::str
use std::path
use std::iter
use std::time
use std::rand
use std::fs

// Pure helper statically verifies `std::math`, `std::str`, `std::path`, `std::iter`, and `std::time::elapsed_ms` are pure.
fn pure_math_check() -> Int {
    let g = gcd(48, 18)
    let l = math.lcm(12, 18)
    let p = math.pow(2, 10)
    let c = math.clamp(-5, 0, 10)
    let a = math.abs(-42)
    g + l + p + c + a
}

fn test_std_math() {
    testing.assert_eq(pure_math_check(), 6 + 36 + 1024 + 0 + 42)?
    testing.assert(math.PI > 3.14 and math.PI < 3.15)?
    testing.assert(TAU > 6.28 and TAU < 6.29)?
    testing.assert(std::math::E > 2.71 and std::math::E < 2.72)?
    testing.assert_eq(math.min(3, 9), 3)?
    testing.assert_eq(math.max(3, 9), 9)?
    testing.assert_eq(math.sign(-9), -1)?
    testing.assert_eq(math.sign(0), 0)?
    testing.assert_eq(math.sign(9), 1)?
    testing.assert_eq(math.abs_f64(-2.5), 2.5)?
    testing.assert_eq(math.clamp_f64(1.5, 0.0, 1.0), 1.0)?
    testing.assert(math.is_even(14))?
    testing.assert(math.is_odd(15))?

    // First-class function value from Blowfish-written std::math
    let f = math.gcd
    testing.assert_eq(f(84, 36), 12)?
    #Ok(())
}

fn test_std_str() {
    testing.assert_eq(str.repeat("ab", 3), "ababab")?
    testing.assert_eq(str.repeat("x", 0), "")?

    let mut parts = Vec.new[Str]()
    parts.push("alpha")
    parts.push("beta")
    parts.push("gamma")
    testing.assert_eq(str.join(parts, ", "), "alpha, beta, gamma")?
    testing.assert_eq(str.join(Vec.new[Str](), ","), "")?

    testing.assert(str.starts_with("blowfish", "blow"))?
    testing.assert(not str.starts_with("blow", "blowfish"))?
    testing.assert(str.ends_with("blowfish", "fish"))?
    testing.assert(not str.ends_with("fish", "blowfish"))?
    testing.assert(str.contains("hello blowfish world", "blowfish"))?
    testing.assert(not str.contains("hello world", "blowfish"))?
    testing.assert(str.contains("abc", ""))?

    testing.assert_eq(str.trim("  \t hello \r\n "), "hello")?
    testing.assert(str.is_blank(" \t\r\n "))?
    testing.assert(not str.is_blank(" a "))?

    let ls = str.lines("one\r\ntwo\nthree")
    testing.assert_eq(ls.len(), 3)?
    testing.assert_eq(ls[0], "one")?
    testing.assert_eq(ls[1], "two")?
    testing.assert_eq(ls[2], "three")?

    testing.assert_eq(str.pad_left("7", 4, "0"), "0007")?
    testing.assert_eq(str.pad_right("hi", 5, "."), "hi...")?
    #Ok(())
}

fn test_std_path() {
    testing.assert(path.is_absolute("/usr/bin"))?
    testing.assert(path.is_absolute("C:\\Users\\demo"))?
    testing.assert(not path.is_absolute("src/main.bf"))?

    testing.assert_eq(path.join("src", "main.bf"), "src/main.bf")?
    testing.assert_eq(path.join("src/", "main.bf"), "src/main.bf")?
    testing.assert_eq(path.join("src", "/etc/hosts"), "/etc/hosts")?

    testing.assert_eq(path.file_name("src/main.bf") ?? "", "main.bf")?
    testing.assert_eq(path.file_name("src/dir/") ?? "", "dir")?
    testing.assert(path.file_name("/") == null)?

    testing.assert_eq(path.parent("src/main.bf") ?? "", "src")?
    testing.assert_eq(path.parent("/main.bf") ?? "", "/")?
    testing.assert(path.parent("main.bf") == null)?

    testing.assert_eq(path.extension("archive.tar.gz") ?? "", "gz")?
    testing.assert(path.extension(".gitignore") == null)?
    testing.assert_eq(path.stem("archive.tar.gz") ?? "", "archive.tar")?
    testing.assert(path.has_extension("hello.bf", "bf"))?
    testing.assert(not path.has_extension("hello.rs", "bf"))?
    #Ok(())
}

fn test_std_iter() {
    let mut nums = Vec.new[Int]()
    nums.push(2)
    nums.push(4)
    nums.push(6)
    nums.push(8)

    testing.assert_eq(iter.sum(nums), 20)?
    testing.assert_eq(iter.product(nums), 384)?
    testing.assert(iter.all(nums, fn(x) { math.is_even(x) }))?
    testing.assert(iter.any(nums, fn(x) { x > 7 }))?
    testing.assert(not iter.any(nums, fn(x) { x > 10 }))?
    testing.assert_eq(iter.count(nums, fn(x) { x >= 4 }), 3)?
    testing.assert_eq(iter.find(nums, fn(x) { x > 4 }) ?? -1, 6)?
    testing.assert(iter.find(nums, fn(x) { x > 100 }) == null)?
    testing.assert(iter.contains(nums, 6))?
    testing.assert(not iter.contains(nums, 5))?

    let rev = iter.reverse(nums)
    testing.assert_eq(rev[0], 8)?
    testing.assert_eq(rev[3], 2)?
    #Ok(())
}

effect fn test_std_time_rand_and_fs() {
    let t0 = time.monotonic_ms()
    time.sleep_ms(1)
    let t1 = time.monotonic()
    testing.assert(time.elapsed_ms(t0, t1) >= 0)?
    testing.assert(time.now_ms() > 0)?

    let r = rand.range(10, 20)
    testing.assert(r >= 10 and r < 20)?
    let _b = rand.bool()
    let buf = rand.bytes(16)?
    testing.assert_eq(buf.len(), 16)?

    // First-class function value from Blowfish-written `std::fs`
    let exists_fn = fs.exists
    testing.assert(not exists_fn("definitely_nonexistent_stdlib_test_file_xyz.bf"))?
    #Ok(())
}
