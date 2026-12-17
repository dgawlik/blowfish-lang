use std::testing
use std::io
use std::collections::Vec

fn double(x: Int) -> Int {
    x * 2
}

fn id_poly[T](x: T) -> T {
    x
}

type Adder = {
    step: Int,
}

fn Adder.make(s: Int) -> Adder {
    Adder { step: s }
}

// User-defined HOF with higher-order effect polymorphism!
effect fn apply(f: effect fn(Int) -> Int, x: Int) -> Int {
    f(x)
}

effect fn apply_twice(f: effect fn(Int) -> Int, x: Int) -> Int {
    apply(f, apply(f, x))
}

// Pure caller calling `effect fn apply` & `apply_twice` with pure closures -> MUST COMPILE!
fn pure_hof_caller(x: Int) -> Int {
    let a = apply(fn(n) { n + 10 }, x)
    let b = apply_twice(fn(n) { n * 3 }, a)
    b
}

// Closure inside a generic + const-generic function!
fn scale_array[const N: usize](arr: [Int; N], factor: Int) -> [Int; N] {
    arr.map(fn(x) { x * factor })
}

// User-defined Iterator (`next(mut self) -> [#Next(T) | #Done]`)
type Counter = {
    cur: Int,
    limit: Int,
}

fn next(mut c: Counter) -> [#Next(Int) | #Done] {
    if c.cur < c.limit {
        let v = c.cur
        c.cur = c.cur + 1
        #Next(v)
    } else {
        #Done
    }
}

// User-defined Iterable (`iter(self) -> Iter`)
type StepRange = {
    start: Int,
    end: Int,
    step: Int,
}

type StepIter = {
    cur: Int,
    end: Int,
    step: Int,
}

fn iter(r: StepRange) -> StepIter {
    StepIter { cur: r.start, end: r.end, step: r.step }
}

fn next(mut it: StepIter) -> [#Next(Int) | #Done] {
    if it.cur < it.end {
        let v = it.cur
        it.cur = it.cur + it.step
        #Next(v)
    } else {
        #Done
    }
}

type Handler = {
    name: Str,
    run: fn(Int) -> Int,
}

effect fn test_closures_captures_cow_and_nesting() {
    // 1. Scalar & heap RC string capture
    let prefix = "hi-" + "bf:"
    let offset = 100
    let fmt = fn(x: Int) -> Str { prefix + (x + offset).to_str() }
    testing.assert_eq(fmt(5), "hi-bf:105")?
    testing.assert_eq(fmt(23), "hi-bf:123")?
    testing.assert_eq(fmt.to_str(), "<closure>")?

    // 2. CoW snapshot of outer `mut` scalar & `mut Vec`: later outer mutation does NOT affect closure!
    let mut counter = 10
    let mut nums = Vec.new[Int]()
    nums.push(1)
    nums.push(2)
    let snap_fn = fn() -> Int { counter + nums.len().trunc_to_int() }
    counter = 999
    nums.push(3)
    nums.push(4)
    testing.assert_eq(snap_fn(), 12)?
    testing.assert_eq(counter, 999)?
    testing.assert_eq(nums.len(), 4)?

    // 3. 3-level nested closures capturing heap strings + scalars across all levels
    let s1 = "A" + "1"
    let mk1 = fn(x: Int) {
        let s2 = "B" + "2"
        fn(y: Int) {
            fn(z: Int) -> Str {
                s1 + "-" + s2 + ":" + (x + y + z).to_str()
            }
        }
    }
    let f1 = mk1(10)
    let f2 = f1(20)
    testing.assert_eq(f2(30), "A1-B2:60")?
    testing.assert_eq(f1(5)(7), "A1-B2:22")?

    // 4. First-class named functions (monomorphic, polymorphic, associated) + `to_str`
    let f_dbl: fn(Int) -> Int = double
    testing.assert_eq(f_dbl(21), 42)?
    testing.assert_eq(f_dbl.to_str(), "<fn double>")?

    let f_id: fn(Str) -> Str = id_poly
    testing.assert_eq(f_id("ok"), "ok")?

    let f_mk = Adder.make
    testing.assert_eq(f_mk(7).step, 7)?
    testing.assert_eq(f_mk.to_str(), "<fn Adder.make>")?

    // 5. Tier 1 callable record field (`h.run(x)`) + `Vec[fn(Int) -> Int]`
    let h = Handler { name: "inc", run: fn(n) { n + offset } }
    testing.assert_eq(h.run(5), 105)?

    let mut fns = Vec.new[fn(Int) -> Int]()
    fns.push(double)
    fns.push(fn(x) { x + 3 })
    fns.push(fn(x) { x * offset })
    testing.assert_eq(fns[0](4), 8)?
    testing.assert_eq(fns[1](4), 7)?
    testing.assert_eq(fns[2](4), 400)?

    // 6. `Fn?` null niche (both `null` and capturing closure)
    let mut maybe_fn: (fn(Int) -> Int)? = null
    testing.assert(maybe_fn == null)?
    let cap_tag = "tag" + "!"
    maybe_fn = fn(n: Int) -> Int { n + cap_tag.len().trunc_to_int() }
    testing.assert(maybe_fn != null)?
    if maybe_fn != null {
        testing.assert_eq(maybe_fn(10), 14)?
    }
    let fallback = maybe_fn ?? double
    testing.assert_eq(fallback(1), 5)?
    #Ok(())
}

effect fn test_higher_order_effect_polymorphism_and_combinators() {
    // Pure HOF call succeeds cleanly
    testing.assert_eq(pure_hof_caller(5), 135)?

    // Effectful HOF call with `io` inside effectful test succeeds cleanly
    let mut logged = 0
    let res = apply(effect fn(x: Int) -> Int {
        if x < 0 { io.println("neg") }
        x + 1
    }, 41)
    let _ = logged
    testing.assert_eq(res, 42)?

    // Const-generic array `.map`, `.filter`, `.fold`
    let arr: [Int; 6] = [1, 2, 3, 4, 5, 6]
    let scaled = scale_array(arr, 10)
    testing.assert_eq(scaled.len(), 6)?
    testing.assert_eq(scaled[0], 10)?
    testing.assert_eq(scaled[5], 60)?

    let evens = arr.filter(fn(x) { x % 2 == 0 })
    testing.assert_eq(evens.len(), 3)?
    testing.assert_eq(evens[0], 2)?
    testing.assert_eq(evens[2], 6)?

    let sum = arr.fold(0, fn(acc, x) { acc + x })
    testing.assert_eq(sum, 21)?

    // Empty `[Int; 0]` edge case
    let empty: [Int; 0] = []
    let empty_m = empty.map(fn(x) { x + 1 })
    testing.assert_eq(empty_m.len(), 0)?
    testing.assert_eq(empty.fold(99, fn(acc, x) { acc + x }), 99)?

    // `Vec` & `Bytes` & bounded `Range` combinators
    let mut v = Vec.new[Str]()
    v.push("a" + "1")
    v.push("b" + "22")
    v.push("c" + "333")
    let lens = v.map(fn(s) { s.len() })
    testing.assert_eq(lens[0], 2)?
    testing.assert_eq(lens[1], 3)?
    testing.assert_eq(lens[2], 4)?

    let raw = Bytes.from("abc")
    let zero_i64: Int = 0
    let bsum = raw.fold(zero_i64, fn(acc, b) { acc + b })
    testing.assert_eq(bsum, 97 + 98 + 99)?

    let rsum = (1..=5).map(fn(x) { x * x }).fold(0, fn(a, b) { a + b })
    testing.assert_eq(rsum, 55)?
    #Ok(())
}

effect fn test_iterators_nullable_elements_and_for_patterns() {
    // 1. Built-in `Vec[Int?].iter()` preserves `null` elements via `[#Next(Int?) | #Done]`!
    let mut opts = Vec.new[Int?]()
    opts.push(10)
    opts.push(null)
    opts.push(30)
    opts.push(null)

    let mut it = opts.iter()
    let mut count = 0
    let mut non_null_sum = 0
    let mut null_count = 0
    while let #Next(item) = it.next() {
        count = count + 1
        match item {
            null => { null_count = null_count + 1 }
            v => { non_null_sum = non_null_sum + v }
        }
    }
    testing.assert_eq(count, 4)?
    testing.assert_eq(non_null_sum, 40)?
    testing.assert_eq(null_count, 2)?

    // 2. Chained built-in iterator `.iter().filter().map().fold()`
    let arr: [Int; 5] = [1, 2, 3, 4, 5]
    let pipe = arr.iter().filter(fn(x) { x > 2 }).map(fn(x) { x * 10 }).fold(0, fn(a, b) { a + b })
    testing.assert_eq(pipe, 120)?

    // 3. User-defined `Iterator` (`Counter`) in `for` loop AND combinator chain!
    let mut c_sum = 0
    for n in (Counter { cur: 1, limit: 6 }) {
        c_sum = c_sum + n
    }
    testing.assert_eq(c_sum, 15)?

    let c_pipe = (Counter { cur: 1, limit: 6 })
        .filter(fn(x) { x % 2 == 1 })
        .map(fn(x) { x * 2 })
        .fold(0, fn(a, b) { a + b })
    testing.assert_eq(c_pipe, 18)?

    // 4. User-defined `Iterable` (`StepRange`) in `for` loop
    let sr = StepRange { start: 0, end: 10, step: 3 }
    let mut step_vals = Vec.new[Int]()
    for x in sr {
        step_vals.push(x)
    }
    testing.assert_eq(step_vals.len(), 4)?
    testing.assert_eq(step_vals[0], 0)?
    testing.assert_eq(step_vals[1], 3)?
    testing.assert_eq(step_vals[2], 6)?
    testing.assert_eq(step_vals[3], 9)?

    // 5. Full `for` pattern destructuring (tuples, records, arrays with rest)
    let mut pairs = Vec.new[(Str, Int)]()
    pairs.push(("x" + "1", 10))
    pairs.push(("y" + "2", 20))
    let mut p_total = 0
    let mut p_len: usize = 0
    for (k, v) in pairs {
        p_len = p_len + k.len()
        p_total = p_total + v
    }
    testing.assert_eq(p_len, 4)?
    testing.assert_eq(p_total, 30)?

    let pts = [{ x: 1, y: 2 }, { x: 3, y: 4 }]
    let mut pt_sum = 0
    for { x, y } in pts {
        pt_sum = pt_sum + x * y
    }
    testing.assert_eq(pt_sum, 14)?

    let rows: [[Int; 3]; 2] = [[1, 2, 3], [10, 20, 30]]
    let mut head_sum = 0
    for [h, .._] in rows {
        head_sum = head_sum + h
    }
    testing.assert_eq(head_sum, 11)?
    #Ok(())
}
