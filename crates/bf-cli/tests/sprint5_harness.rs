//! End-to-end CLI integration tests for Sprint 5 interface, dispatch, and
//! metadata features.
//!
//! Invokes the compiled `bf` binary against fixtures in `tests/sprint5/` and
//! generated temporary programs to verify behavior that only emerges after
//! type checking, specialization, dynamic vtable construction, and Perceus IR
//! lowering.

use std::path::Path;
use std::process::{Command, Output};

/// Invokes the compiled `bf` binary with `args`, using `tests/sprint5/` as the
/// working directory so relative fixture filenames resolve directly.
///
/// # Arguments
/// * `args` - Command-line arguments forwarded verbatim to `bf`.
///
/// # Returns
/// The captured process [`Output`] (exit status, stdout, and stderr).
///
/// # Panics
/// Panics if the `bf` binary cannot be spawned.
fn bf(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bf"))
        .args(args)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint5"))
        .output()
        .unwrap()
}

/// Runs `bf` with `args`, asserts that it exits successfully, and returns
/// stdout with CRLF line endings normalized to LF.
///
/// # Arguments
/// * `args` - Command-line arguments forwarded verbatim to `bf`.
///
/// # Returns
/// Standard output decoded as UTF-8 with `\r\n` replaced by `\n` for
/// cross-platform assertion stability.
///
/// # Panics
/// Panics if spawning fails, the command exits non-zero (printing `args`,
/// stdout, and stderr), or stdout is not valid UTF-8.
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

/// Verifies static interface specialization, dynamic `dyn` dispatch, and vtable
/// lowering across `dispatch.bf` and `dynamic.bf`.
///
/// Checks that:
/// - `dispatch.bf` resolves default interface methods, open-row generics,
///   bounded generics, and `From[Admin] for Str` conversions to the most
///   specific `Admin` implementation.
/// - `dynamic.bf` dispatches `dyn Label` values across both struct (`User`) and
///   newtype (`Score`) representations, preserving docstrings by default and
///   omitting them under `--strip-docs`.
/// - Perceus IR for `dynamic.bf` lowers trait-object creation and method calls
///   to `make_dyn dyn Label` and `call_indirect`.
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

/// Verifies compile-time reflection metadata (`std::meta`) in `metadata.bf`
/// both with docstrings retained and with `--strip-docs` enabled.
///
/// Ensures type names, field docs, generic function names/docs, type alias
/// kinds (`#Alias`), and module docs are reported accurately, and that
/// `--strip-docs` replaces only documentation text with `-` while preserving
/// structural metadata.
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

/// Runs the `tests/sprint5/` suite under `bf test --check-leaks --json` to
/// verify that specialized and dynamically dispatched programs pass without
/// reference-counting leaks or failures.
#[test]
fn leak_and_allocation_checks() {
    let report = run(&["test", ".", "--check-leaks", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert!(json["passed"].as_u64().unwrap() >= 18);
    assert_eq!(json["failed"], 0);
}

/// Verifies that invalid interface, `impl`, effect, coherence, and dispatch
/// programs are rejected cleanly with the expected diagnostic code and without
/// panicking the compiler.
///
/// Covers duplicate types, super-interface cycles and missing/mismatched super
/// impls, effect ceilings and pure-function effect leaks (including through
/// specialization and `dyn` erasure), object safety, missing methods,
/// associated type rules, orphan and duplicate impls, immutable mutating calls,
/// unsatisfied bounds, opaque-type method resolution, and ambiguous dispatch.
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
    // Include the process ID so concurrent test processes do not clobber the
    // same scratch file. `dump hir` drives the pipeline through impl checking
    // and specialization without running codegen or execution.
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

/// Verifies that impl specificity precedence is independent of source
/// declaration order.
///
/// Exhaustively tests all 4! = 24 permutations of four overlapping `Rank` impls
/// (blanket `T` -> `0`, single-field open row -> `1`, two-field open row ->
/// `2`, concrete `Point` -> `3`) and asserts identical dispatch results through
/// concrete, open-row, bounded-generic, and `dyn Rank` erased call sites.
#[test]
fn declaration_order_does_not_change_dispatch() {
    let implementations = [
        "impl[T] Rank for T { fn rank(self) -> Int { 0 } }",
        "impl[r] Rank for { x: Int, ..r } { fn rank(self) -> Int { 1 } }",
        "impl[r] Rank for { x: Int, y: Int, ..r } { fn rank(self) -> Int { 2 } }",
        "impl Rank for Point { fn rank(self) -> Int { 3 } }",
    ];
    let path = std::env::temp_dir().join(format!("bf_rank_{}.bf", std::process::id()));
    // Decode `n` in factoradic base to enumerate every permutation of the four
    // impl declarations without pulling in extra dependencies.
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
        // `Point` always selects rank 3 across all four call forms; anonymous
        // records and `false` fall back to ranks 2, 1, and 0 respectively.
        assert_eq!(
            run(&["run", path.to_str().unwrap()]),
            "3\n3\n3\n3\n2\n1\n0\n",
            "{source}"
        );
    }
    std::fs::remove_file(path).unwrap();
}
