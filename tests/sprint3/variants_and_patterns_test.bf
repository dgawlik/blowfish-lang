//! Sprint 3 `#Tag` Multi-Payload & Open Variants, Full Pattern Matching (nested records/tuples/
//! arrays/variants/nominals, negative ints/floats, `const`, `null`, or-patterns, guards),
//! Open-Variant Row Narrowing, `if let`, `while let`, `let` Destructuring, and `?` Propagation.

use std::testing

const MAGIC: Int = 777
const GREET: Str = "hello"

type BoxVal = Int
type Point = { x: Int, y: Int }

fn step_one(mode: Int) {
    if mode == 1 {
        return #NotFound("missing.txt", 404)
    }
    #Ok(10)
}

fn step_two(mode: Int) {
    if mode == 2 {
        return #Timeout(3000)
    }
    #Ok(20)
}

fn pipeline(mode: Int) {
    let a = step_one(mode)?
    let b = step_two(mode)?
    #Ok(a + b)
}

fn handle_rest(v: [#B(Str) | #C]) -> Str {
    match v {
        #B(s) => "B:" + s,
        #C => "C",
    }
}

fn dispatch_open(v: [#A(Int) | #B(Str) | #C]) -> Str {
    match v {
        #A(n) => "A:{n}",
        other => handle_rest(other),
    }
}

fn test_multi_payload_variants_and_try_propagation() {
    let p = #Rect(3.0, 4.0)
    let q = #Rect(3.0, 4.0)
    let r = #Rect(3.0, 5.0)
    testing.assert_eq(p, q)?
    testing.assert_ne(p, r)?
    testing.assert_eq(hash(p), hash(q))?
    testing.assert_eq(to_str(p), "#Rect(3, 4)")?

    match pipeline(0) {
        #Ok(v) => testing.assert_eq(v, 30)?,
        _ => testing.fail("expected #Ok(30)")?,
    }
    match pipeline(1) {
        #NotFound(path, code) => {
            testing.assert_eq(path, "missing.txt")?
            testing.assert_eq(code, 404)?
        }
        _ => testing.fail("expected #NotFound")?,
    }
    match pipeline(2) {
        #Timeout(ms) => testing.assert_eq(ms, 3000)?,
        _ => testing.fail("expected #Timeout")?,
    }
    #Ok(())
}

fn test_full_match_patterns_consts_neg_or_and_guards() {
    // Negative ints, consts, and guards
    let classify = fn_classify(-10)
    testing.assert_eq(classify, "neg10")?
    testing.assert_eq(fn_classify(777), "magic")?
    testing.assert_eq(fn_classify(15), "pos_big")?
    testing.assert_eq(fn_classify(3), "other")?

    // Float literals including negative
    let f = -2.5
    let flabel = match f {
        0.0 => "zero",
        -2.5 => "neg_two_half",
        _ => "other",
    }
    testing.assert_eq(flabel, "neg_two_half")?

    // Const Str pattern
    let slabel = match "hello" {
        GREET => 1,
        _ => 0,
    }
    testing.assert_eq(slabel, 1)?

    // Or-patterns with RC `Str` bindings!
    let v1: [#Left(Str) | #Right(Str) | #None] = #Left("alpha" + "!")
    let v2: [#Left(Str) | #Right(Str) | #None] = #Right("beta" + "!")
    let v3: [#Left(Str) | #Right(Str) | #None] = #None
    testing.assert_eq(extract_or_str(v1), "alpha!")?
    testing.assert_eq(extract_or_str(v2), "beta!")?
    testing.assert_eq(extract_or_str(v3), "empty")?

    // Nested tuple + record + array with `..rest` + nominal newtype
    let payload = (Point { x: 1, y: 2 }, [10, 20, 30, 40], BoxVal(99))
    let sum = match payload {
        (Point { x, y }, [first, second, ..rest], BoxVal(b)) => {
            x + y + first + second + rest[0] + rest[1] + b
        }
    }
    testing.assert_eq(sum, 1 + 2 + 10 + 20 + 30 + 40 + 99)?
    #Ok(())
}

fn fn_classify(n: Int) -> Str {
    match n {
        -10 => "neg10",
        MAGIC => "magic",
        x if x > 10 => "pos_big",
        _ => "other",
    }
}

fn extract_or_str(v: [#Left(Str) | #Right(Str) | #None]) -> Str {
    match v {
        #Left(s) | #Right(s) => s,
        #None => "empty",
    }
}

fn test_open_variant_row_narrowing() {
    testing.assert_eq(dispatch_open(#A(42)), "A:42")?
    testing.assert_eq(dispatch_open(#B("ok")), "B:ok")?
    testing.assert_eq(dispatch_open(#C), "C")?
    #Ok(())
}

fn pop_tag(mut s: Vec[Str]) -> [#Ok(Str) | #Empty] {
    match s.pop() {
        null => #Empty,
        v => #Ok(v),
    }
}

fn test_if_let_while_let_and_let_destructuring() {
    // Irrefutable `let` destructuring (tuple, record, array with `..rest`, `mut`)
    let (mut a, b) = (10, "hi")
    a = a + 5
    testing.assert_eq(a, 15)?
    testing.assert_eq(b, "hi")?

    let Point { x, y } = Point { x: 3, y: 4 }
    testing.assert_eq(x * x + y * y, 25)?

    let [head, ..tail] = ["one", "two", "three"]
    testing.assert_eq(head, "one")?
    testing.assert_eq(tail[0], "two")?
    testing.assert_eq(tail[1], "three")?

    // `if let` with nullable & variant
    let opt: Int? = 88
    let mut found = 0
    if let v = opt {
        // Note: `v` matches `Int?` unless we test against non-null literal or variant;
        // use `if let #Ok(n)` for refutable destructuring:
        found = v ?? 0
    }
    testing.assert_eq(found, 88)?

    let res: [#Ok(Str) | #Err(Int)] = #Ok("yay" + "!")
    if let #Ok(msg) = res {
        testing.assert_eq(msg, "yay!")?
    } else {
        testing.fail("expected #Ok")?
    }

    // `while let` draining a `Vec[Str]` via `pop()` (mutating scrutinee!)
    let mut stack: Vec[Str] = Vec.new()
    stack.push("first")
    stack.push("second")
    stack.push("third")
    let mut acc = ""
    while let #Ok(item) = pop_tag(mut stack) {
        acc = acc + item + ","
    }
    testing.assert_eq(acc, "third,second,first,")?
    testing.assert_eq(stack.len(), 0)?
    #Ok(())
}
