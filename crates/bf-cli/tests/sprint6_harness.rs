//! Sprint 6 exercises the compiler pipeline and the JIT in isolated test workers.
use bf_ir::IrType;
use std::path::Path;
use std::process::{Command, Output};

fn bf(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bf"))
        .args(args)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint6"))
        .output()
        .unwrap()
}

fn run(args: &[&str]) -> String {
    let output = bf(args);
    assert!(
        output.status.success(),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn weak_layouts_and_null_niches() {
    for (target, bytes) in [
        (IrType::Str, 8),
        (IrType::Vec(Box::new(IrType::Str)), 8),
        (
            IrType::Map(Box::new(IrType::Str), Box::new(IrType::Bytes)),
            8,
        ),
        (IrType::RawVal(Box::new(IrType::Bytes)), 8),
        (IrType::Dyn("Named".into()), 16),
        (IrType::Bytes, 24),
    ] {
        let w = IrType::Weak(Box::new(target));
        assert!(w.is_rc() && w.uses_null_niche() && !w.is_boxed());
        assert_eq!(w.mem_layout(), (bytes, 8));
        assert_eq!(IrType::Nullable(Box::new(w)).mem_layout(), (bytes, 8));
    }
}

#[test]
fn weak_instructions_survive_perceus() {
    let before = run(&["dump", "perceus", "--pass=pre-rc", "ownership_test.bf"]);
    let after = run(&["dump", "perceus", "--pass=post-fbip", "ownership_test.bf"]);
    let dump = run(&["dump", "perceus", "--json", "ownership_test.bf"]);
    let json: serde_json::Value = serde_json::from_str(&dump).unwrap();
    let functions = json["functions"].as_array().unwrap();
    for function in functions {
        let ir = function["ir"].as_str().unwrap();
        let expected = [
            "weak_new ",
            "weak_upgrade ",
            "weak_is_alive ",
            "weak_dup ",
            "weak_drop ",
        ]
        .iter()
        .map(|op| ir.matches(op).count())
        .sum::<usize>();
        assert_eq!(function["stats"]["weak_op_count"], expected);
    }
    for op in ["weak_new ", "weak_upgrade ", "weak_is_alive "] {
        assert!(before.contains(op) && after.contains(op), "{op}");
    }
    for op in ["weak_dup ", "weak_drop ", "drop_reuse_write "] {
        assert!(!before.contains(op) && after.contains(op), "{op}");
    }
}

#[test]
fn weak_leak_and_identity_checks() {
    let report = run(&["test", ".", "--check-leaks", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert!(json["passed"].as_u64().unwrap() >= 17);
    assert_eq!(json["failed"], 0);
}

#[test]
fn invalid_targets_and_argument_lists() {
    let path = std::env::temp_dir().join(format!("bf_weak_check_{}.bf", std::process::id()));
    let mut cases = Vec::new();
    for target in [
        "Int",
        "Bool",
        "Str?",
        "Vec[Int]?",
        "Weak[Bytes]",
        "[Int; 64]",
        "{ x: Str }",
        "fn() -> Int",
        "RawVal[Int]?",
    ] {
        cases.push(("E_WEAK_TARGET", format!("fn bad(x: Weak[{target}]) {{}}")));
    }
    for (error, code) in [
        ("E_WEAK_TARGET", "fn bad() { let x = Weak.new(null) }"),
        ("E_WEAK_TARGET", "fn bad() { let x = Weak.new(5) }"),
        (
            "E_WEAK_TARGET",
            "type Item = { a: Str }\nfn bad(x:Weak[Item]) {}",
        ),
        (
            "E_WEAK_TARGET",
            "fn watch[T](x:T) -> Weak[T] { Weak.new(x) }\nfn main() { let w = watch(1) }",
        ),
        ("E_TYPE_ARITY", "fn bad(w:Weak[Str, Bytes]) {}"),
        (
            "E_ARITY_MISMATCH",
            "fn bad(w:Weak[Str]) { let x=w.upgrade(1) }",
        ),
        (
            "E_TYPE_ARITY",
            "fn bad(w:Weak[Str]) { let x=w.upgrade[Int]() }",
        ),
        (
            "E_TYPE_ARITY",
            "fn bad(w:Weak[Str]) { let x=w.is_alive[Str]() }",
        ),
        ("E_ARITY_MISMATCH", "fn bad() { let x=Weak.new() }"),
        (
            "E_TYPE_ARITY",
            "fn bad(x:Str) { let w=Weak.new[Str,Str](x) }",
        ),
        // OS handle and FFI types have no language definitions in this sprint.
        ("E_", "fn bad(x:Weak[RawPtr[Int]]) {}"),
        ("E_", "fn bad(x:Weak[File]) {}"),
        ("E_", "fn bad(x:Weak[Socket]) {}"),
        ("E_", "fn bad(x:Weak[ChildProcess]) {}"),
    ] {
        cases.push((error, code.to_owned()));
    }
    for (expected, source) in cases {
        std::fs::write(&path, &source).unwrap();
        let out = bf(&["dump", "hir", path.to_str().unwrap()]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains(expected) && !err.contains("panicked"),
            "{source} expected {expected}\n{err}"
        );
    }
    std::fs::remove_file(path).unwrap();
}
