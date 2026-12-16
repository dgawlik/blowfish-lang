//! Sprint 3 Nominal Types (`type`), Cross-Module `opaque type`, Transparent `alias`,
//! Generic Nominal Types, and Recursive Nominal ADTs / Records.

use std::testing
use auth_mod::{ApiKey, SessionId, new_api_key, api_key_id, api_key_matches, rotate_api_key, new_session, session_raw, session_eq}

type User = { name: Str, score: Int }
type UserId = u64
type Shape = [#Circle(Float) | #Rect(Float, Float)]

alias Pair[T] = (T, T)
alias Result[T] = [#Ok(T) | #Err(Str)]

type Wrapper[T] = { value: T, tag: Str }

type List[T] = [#Nil | #Cons(T, List[T])]

type Expr = [
    #Lit(Int)
    | #Neg(Expr)
    | #Add(Expr, Expr)
    | #Mul(Expr, Expr)
]

fn list_len[T](xs: List[T]) -> Int {
    match xs {
        List(#Nil) => 0,
        List(#Cons(_, tail)) => 1 + list_len(tail),
    }
}

fn list_sum(xs: List[Int]) -> Int {
    match xs {
        List(#Nil) => 0,
        List(#Cons(h, tail)) => h + list_sum(tail),
    }
}

fn eval_expr(e: Expr) -> Int {
    match e {
        Expr(#Lit(n)) => n,
        Expr(#Neg(inner)) => -eval_expr(inner),
        Expr(#Add(l, r)) => eval_expr(l) + eval_expr(r),
        Expr(#Mul(l, r)) => eval_expr(l) * eval_expr(r),
    }
}

fn make_pair[T](x: T) -> Pair[T] {
    (x, x)
}

fn divide_res(a: Int, b: Int) -> Result[Int] {
    if b == 0 {
        #Err("div by zero")
    } else {
        #Ok(a / b)
    }
}

fn test_nominal_record_newtype_and_adt() {
    let u = User { name: "Ada", score: 10 }
    let u2 = User { ..u, score: 25 }
    testing.assert_eq(u.name, "Ada")?
    testing.assert_eq(u2.name, "Ada")?
    testing.assert_eq(u2.score, 25)?
    testing.assert_ne(u, u2)?
    testing.assert_eq(to_str(u2), "User \{ name: Ada, score: 25 }")?

    let uid = UserId(42)
    let uid2 = UserId(42)
    testing.assert_eq(uid, uid2)?
    testing.assert_eq(uid.inner(), 42)?
    testing.assert_eq(hash(uid), hash(uid2))?
    testing.assert_eq(to_str(uid), "UserId(42)")?

    let c = Shape(#Circle(3.0))
    let r = Shape(#Rect(4.0, 5.0))
    testing.assert_ne(c, r)?
    testing.assert_eq(to_str(c), "Shape(#Circle(3))")?
    testing.assert_eq(to_str(r), "Shape(#Rect(4, 5))")?

    let area = match r {
        Shape(#Circle(rad)) => 3.0 * rad * rad,
        Shape(#Rect(w, h)) => w * h,
    }
    testing.assert_eq(area, 20.0)?
    #Ok(())
}

fn test_cross_module_opaque_encapsulation_and_to_str() {
    let k1 = new_api_key(7, "super-secret-xyz")
    testing.assert_eq(api_key_id(k1), 7)?
    testing.assert(api_key_matches(k1, "super-secret-xyz"))?
    // External `to_str` NEVER leaks internal fields!
    testing.assert_eq(to_str(k1), "<auth_mod::ApiKey>")?

    let k2 = rotate_api_key(k1, "rotated-secret")
    testing.assert_eq(api_key_id(k2), 7)?
    testing.assert(api_key_matches(k2, "rotated-secret"))?
    testing.assert_eq(to_str(k2), "<auth_mod::ApiKey>")?

    let s1 = new_session(9001)
    let s2 = new_session(9001)
    testing.assert_eq(session_raw(s1), 9001)?
    testing.assert(session_eq(s1, s2))?
    testing.assert_eq(to_str(s1), "<auth_mod::SessionId>")?

    // Store opaque handles inside collections and drop cleanly
    let mut keys: Vec[ApiKey] = Vec.new()
    keys.push(k2)
    keys.push(new_api_key(8, "another"))
    testing.assert_eq(keys.len(), 2)?
    #Ok(())
}

fn test_transparent_alias_and_generic_nominals() {
    let p: Pair[Int] = make_pair(11)
    testing.assert_eq(p.0 + p.1, 22)?

    let ps: Pair[Str] = make_pair("hi")
    testing.assert_eq(ps.0 + ps.1, "hihi")?

    let ok_r = divide_res(20, 4)
    let err_r = divide_res(20, 0)
    match ok_r {
        #Ok(v) => testing.assert_eq(v, 5)?,
        #Err(_) => testing.fail("expected #Ok")?,
    }
    match err_r {
        #Ok(_) => testing.fail("expected #Err")?,
        #Err(msg) => testing.assert_eq(msg, "div by zero")?,
    }

    let wi = Wrapper { value: 99, tag: "int" }
    let ws = Wrapper { value: "hello", tag: "str" }
    testing.assert_eq(wi.value, 99)?
    testing.assert_eq(ws.value, "hello")?
    #Ok(())
}

fn test_recursive_adts_list_and_expr() {
    let xs: List[Int] = List(#Cons(10, List(#Cons(20, List(#Cons(30, List(#Nil)))))))
    testing.assert_eq(list_len(xs), 3)?
    testing.assert_eq(list_sum(xs), 60)?

    let ys: List[Str] = List(#Cons("a", List(#Cons("b", List(#Nil)))))
    testing.assert_eq(list_len(ys), 2)?
    testing.assert_eq(to_str(ys), "List[Str](#Cons(a, List[Str](#Cons(b, List[Str](#Nil)))))")?

    // (2 + 3) * -(4 + 1) == -25
    let ast = Expr(#Mul(
        Expr(#Add(Expr(#Lit(2)), Expr(#Lit(3)))),
        Expr(#Neg(Expr(#Add(Expr(#Lit(4)), Expr(#Lit(1)))))),
    ))
    testing.assert_eq(eval_expr(ast), -25)?
    #Ok(())
}
