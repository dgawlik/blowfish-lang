//! Sprint 3 Row-Polymorphic Records, Explicit Lacks (`r \ {f}`), Optional Fields (`f?: T`),
//! Non-Opaque Nominal Row Interop, Functional Updates, Nested CoW Field Mutation, and FBIP Reuse.

use std::testing

type ServerCfg = {
    host: Str,
    port: Int,
    tls: Bool,
}

type SmallUser = {
    name: Str,
    score: Int,
}

// > 32B (6 x 8B = 48B) -> Perceus-boxed nominal record eligible for FBIP reuse
type BigState = {
    a: Int,
    b: Int,
    c: Int,
    d: Int,
    e: Int,
    label: Str,
}

type IntList = [#Nil | #Cons(Int, IntList)]

fn get_host(cfg: { host: Str, ..r }) -> Str {
    cfg.host
}

fn endpoint(cfg: { host: Str, port?: Int, ..r }) -> Str {
    let p = cfg.port ?? 8080
    "{cfg.host}:{p}"
}

fn add_tag[r \ {tag}](x: { ..r }) -> { tag: Str, ..r } {
    { ..x, tag: "v1" }
}

fn bump_big_state(s: BigState, delta: Int) -> BigState {
    BigState { ..s, a: s.a + delta }
}

fn set_list_head(xs: IntList, v: Int) -> IntList {
    match xs {
        IntList(#Nil) => IntList(#Nil),
        IntList(#Cons(_, tail)) => IntList(#Cons(v, tail)),
    }
}

fn test_row_polymorphism_lacks_and_optional_fields() {
    // Same row-polymorphic fn called on anonymous records + non-opaque nominal record
    let nom = ServerCfg { host: "prod.local", port: 443, tls: true }
    let anon1 = { host: "dev.local", port: 3000 }
    let anon2 = { host: "minimal.local", debug: true }
    let opt_port_null: Int? = null
    let opt_port_some: Int? = 9090
    let anon3 = { host: "opt-null", port: opt_port_null }
    let anon4 = { host: "opt-some", port: opt_port_some }

    testing.assert_eq(get_host(nom), "prod.local")?
    testing.assert_eq(get_host(anon1), "dev.local")?
    testing.assert_eq(get_host(anon2), "minimal.local")?

    testing.assert_eq(endpoint(nom), "prod.local:443")?
    testing.assert_eq(endpoint(anon1), "dev.local:3000")?
    testing.assert_eq(endpoint(anon2), "minimal.local:8080")?
    testing.assert_eq(endpoint(anon3), "opt-null:8080")?
    testing.assert_eq(endpoint(anon4), "opt-some:9090")?

    // Row extension with explicit lacks constraint `r \ {tag}`
    let t1 = add_tag({ x: 1, y: 2 })
    let t2 = add_tag({ name: "fish" })
    let t3 = add_tag(SmallUser { name: "Ada", score: 50 })
    testing.assert_eq(t1.tag, "v1")?
    testing.assert_eq(t1.x + t1.y, 3)?
    testing.assert_eq(t2.tag, "v1")?
    testing.assert_eq(t2.name, "fish")?
    testing.assert_eq(t3.tag, "v1")?
    testing.assert_eq(t3.name, "Ada")?
    testing.assert_eq(t3.score, 50)?
    #Ok(())
}

fn test_nested_field_and_tuple_cow_mutation() {
    let mut nested = {
        outer: 1,
        inner: { x: 10, pair: ("hello", 20) },
    }
    let snap = nested
    nested.inner.x = 99
    nested.inner.pair.0 = "world"
    nested.inner.pair.1 = 77

    // CoW isolation: `snap` is untouched!
    testing.assert_eq(snap.inner.x, 10)?
    testing.assert_eq(snap.inner.pair.0, "hello")?
    testing.assert_eq(snap.inner.pair.1, 20)?

    testing.assert_eq(nested.inner.x, 99)?
    testing.assert_eq(nested.inner.pair.0, "world")?
    testing.assert_eq(nested.inner.pair.1, 77)?
    #Ok(())
}

fn test_fbip_boxed_record_zero_alloc_functional_update() {
    let mut s = BigState { a: 0, b: 1, c: 2, d: 3, e: 4, label: "state" }
    let stats = testing.rc_stats(fn() {
        let mut i = 0
        while i < 100 {
            s = bump_big_state(s, 1)
            i = i + 1
        }
    })
    testing.assert_eq(s.a, 100)?
    testing.assert_eq(s.label, "state")?
    testing.assert_eq(stats.allocs, 0)?
    testing.assert_eq(stats.frees, 0)?
    testing.assert(stats.fbip_reuses >= 100)?

    // When aliased (shared), FBIP falls back to CoW allocation without mutating alias!
    let alias_snap = s
    s = bump_big_state(s, 50)
    testing.assert_eq(alias_snap.a, 100)?
    testing.assert_eq(s.a, 150)?
    #Ok(())
}

fn test_fbip_recursive_adt_in_place_reuse() {
    let mut xs = IntList(#Cons(1, IntList(#Cons(2, IntList(#Nil)))))
    let stats = testing.rc_stats(fn() {
        let mut i = 0
        while i < 50 {
            xs = set_list_head(xs, i + 10)
            i = i + 1
        }
    })
    testing.assert_eq(stats.allocs, 0)?
    testing.assert_eq(stats.frees, 0)?
    testing.assert(stats.fbip_reuses >= 50)?

    let head_val = match xs {
        IntList(#Nil) => -1,
        IntList(#Cons(h, _)) => h,
    }
    testing.assert_eq(head_val, 59)?
    #Ok(())
}
