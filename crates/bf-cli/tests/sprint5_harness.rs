//! End-to-end interface tests include failures that only arise after specialization.
use std::path::Path;
use std::process::{Command, Output};

fn bf(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bf"))
        .args(args)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint5"))
        .output()
        .unwrap()
}

fn run(args: &[&str]) -> String {
    let out = bf(args);
    assert!(
        out.status.success(),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().replace("\r\n", "\n")
}

#[test]
fn specialization_and_vtables() {
    assert_eq!(
        run(&["run", "dispatch.bf"]),
        "label admin\nadmin\nadmin\nAda\n"
    );
    assert_eq!(
        run(&["run", "dynamic.bf"]),
        "User\nUser docs\nAda!\n5\nScore\n-\nscore\n42\n"
    );
    assert_eq!(
        run(&["run", "dynamic.bf", "--strip-docs"]),
        "User\n-\nAda!\n5\nScore\n-\nscore\n42\n"
    );
    let ir = run(&["dump", "perceus", "dynamic.bf"]);
    assert!(ir.contains("make_dyn dyn Label") && ir.contains("call_indirect"));
}

#[test]
fn static_metadata() {
    assert_eq!(
        run(&["run", "metadata.bf"]),
        "User\nA user.\nIdentity.\nidentity\n#Alias\nPublic name.\nExample module\n"
    );
    assert_eq!(
        run(&["run", "--strip-docs", "metadata.bf"]),
        "User\n-\n-\nidentity\n#Alias\n-\n-\n"
    );
}

#[test]
fn leak_and_allocation_checks() {
    let report = run(&["test", ".", "--check-leaks", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert!(json["passed"].as_u64().unwrap() >= 18);
    assert_eq!(json["failed"], 0);
}

#[test]
fn reject_invalid_programs() {
    let cases = [
        ("E_DUPLICATE_TYPE", "interface Eq {}"),
        ("E_INTERFACE_CYCLE", "interface A: B {}\ninterface B: A {}"),
        (
            "E_EFFECT_CEILING",
            "interface A { effect<fs> fn write(self) }\nimpl A for Bool { effect fn write(self) { io.println(1) } }",
        ),
        (
            "E_DYN_OBJECT_SAFETY",
            "interface A { fn clone(self) -> Self }\nfn bad(x: dyn A) {}",
        ),
        (
            "E_ASSOC_TYPE",
            "interface A { type Output }\nimpl A for Bool {}",
        ),
        (
            "E_SUPER_INTERFACE",
            "interface A[T] {}\ninterface B: A[Str] {}\nimpl A[Int] for Bool {}\nimpl B for Bool {}",
        ),
        (
            "E_IMMUTABLE_MUT_METHOD",
            "fn bad(v: Vec[Vec[Int]]) { v[0].push(1) }",
        ),
        (
            "E_ORPHAN_IMPL",
            "type Local = Int\nimpl[T] From[Local] for T { fn from(x: Local) -> T { panic(\"never\") } }",
        ),
        (
            "E_ORPHAN_IMPL",
            "impl[r] Display for { x: Int, ..r } { fn to_str(self) -> Str { \"bad\" } }",
        ),
        (
            "E_ORPHAN_IMPL",
            "impl Hashable for Str { fn hash(self) -> u64 { 1 } }",
        ),
        (
            "E_DUPLICATE_IMPL",
            "interface I {}\nimpl[T] I for T {}\nimpl[U] I for U {}",
        ),
        (
            "E_SUPER_INTERFACE",
            "interface Base {}\ninterface Sub: Base {}\nimpl Sub for Int {}",
        ),
        (
            "E_ASSOC_TYPE_OVERRIDE",
            "interface I { type Out }\nimpl[T] I for T { type Out = Int }\nimpl I for Str { type Out = Bool }",
        ),
        (
            "E_IMPL_EFFECT",
            "interface I { fn do_it(self) }\nimpl I for Int { effect fn do_it(self) {} }",
        ),
        (
            "E_IMPL_SIGNATURE",
            "interface I { fn do_it(self) -> Str }\nimpl I for Int { fn do_it(self) -> Int { 4 } }",
        ),
        (
            "E_MISSING_METHOD",
            "interface I { fn do_it(self) }\nimpl I for Int {}",
        ),
        (
            "E_DYN_EFFECT_CEILING",
            "interface I { effect fn do_it(self) }\nfn bad(x: dyn I) {}",
        ),
        (
            "E_EFFECT_IN_PURE_FN",
            "interface I { effect<io> fn log(self) }\nfn bad(x: dyn I) { x.log() }",
        ),
        (
            "E_EFFECT_IN_PURE_FN",
            r#"interface I { effect fn log(self) }
impl[r] I for { x: Int, ..r } { fn log(self) {} }
type A = { x: Int }
impl I for A { effect fn log(self) { io.println("oops") } }
fn helper(x: { x: Int, ..r }) { x.log() }
fn bad() { helper(A { x: 1 }) }"#,
        ),
        (
            "E_UNSATISFIED_BOUND",
            "interface I {}\nfn f[T: I](t: T) {}\nfn bad() { f(true) }",
        ),
        (
            "E_UNKNOWN_METHOD",
            "opaque type Hidden = { x: Int }\ninterface I { fn f(self) }\nimpl[r] I for { x: Int, ..r } { fn f(self) {} }\nfn bad(x: Hidden) { x.f() }",
        ),
        (
            "E_AMBIGUOUS_CALL",
            r#"interface I { fn f(self) }
impl[r] I for { a: Int, b: Int, ..r } { fn f(self) {} }
impl[r] I for { c: Int, ..r } { fn f(self) {} }
fn bad(x: { a: Int, b: Int, c: Int }) { x.f() }"#,
        ),
        (
            "E_AMBIGUOUS_CALL",
            r#"interface I[A] { fn f(self,x:A) }
impl[T] I[Str] for T { fn f(self,x:Str) {} }
impl[T] I[T] for Bool { fn f(self,x:T) {} }
fn bad() { true.f("!") }"#,
        ),
    ];
    let path = std::env::temp_dir().join(format!("bf_impl_check_{}.bf", std::process::id()));
    for (code, src) in cases {
        std::fs::write(&path, src).unwrap();
        let out = bf(&["dump", "hir", path.to_str().unwrap()]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains(code) && !err.contains("panicked"),
            "expected {code} for {src}\n{err}"
        );
    }
    std::fs::remove_file(path).unwrap();
}

/// Every ordering of the same four heads must give the same answer through
/// concrete, open-row, bounded and erased calls.
#[test]
fn declaration_order_does_not_change_dispatch() {
    let implementations = [
        "impl[T] Rank for T { fn rank(self) -> Int { 0 } }",
        "impl[r] Rank for { x: Int, ..r } { fn rank(self) -> Int { 1 } }",
        "impl[r] Rank for { x: Int, y: Int, ..r } { fn rank(self) -> Int { 2 } }",
        "impl Rank for Point { fn rank(self) -> Int { 3 } }",
    ];
    let path = std::env::temp_dir().join(format!("bf_rank_{}.bf", std::process::id()));
    for mut n in 0..24 {
        let mut choices = implementations.to_vec();
        let mut source = String::from(
            "interface Rank { fn rank(self) -> Int }\ntype Point = { x: Int, y: Int }\n",
        );
        while !choices.is_empty() {
            let count = choices.len();
            source.push_str(choices.remove(n % count));
            source.push('\n');
            n /= count;
        }
        source.push_str(
            r#"
fn by_row(p: { x: Int, ..r }) -> Int { p.rank() }
fn by_bound[T: Rank](p: T) -> Int { p.rank() }
fn erased(p: dyn Rank) -> Int { p.rank() }
effect fn main() {
    let p = Point { x: 1, y: 2 }
    io.println(p.rank())
    io.println(by_row(p))
    io.println(by_bound(p))
    io.println(erased(p))
    io.println(by_row({ x: 1, y: 2 }))
    io.println(by_row({ x: 1 }))
    io.println(by_bound(false))
}
"#,
        );
        std::fs::write(&path, &source).unwrap();
        assert_eq!(
            run(&["run", path.to_str().unwrap()]),
            "3\n3\n3\n3\n2\n1\n0\n",
            "{source}"
        );
    }
    std::fs::remove_file(path).unwrap();
}
