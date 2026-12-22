//! Sprint 6 integration test harness for `Weak[T]` references and Perceus lowering.
//!
//! Exercises the `bf` compiler pipeline and JIT runtime in isolated subprocess workers
//! against the `tests/sprint6` fixture suite, covering:
//! - [`bf_ir::IrType`] memory layouts, RC classification, and null-niche optimizations for `Weak[T]`.
//! - Survival of weak-reference IR instructions and accuracy of `weak_op_count` telemetry
//!   across Perceus RC insertion and FBIP reuse passes.
//! - End-to-end runtime weak-identity and leak-checking tests (`bf test --check-leaks`).
//! - Front-end HIR diagnostics rejecting invalid `Weak[T]` targets, generics, and arities
//!   without compiler panics.

use bf_ir::IrType;
use std::path::Path;
use std::process::{Command, Output};

/// Invokes the compiled `bf` CLI binary with its working directory set to `tests/sprint6`.
///
/// Running from the fixture directory allows tests to pass relative `.bf` filenames and
/// discover the entire Sprint 6 test suite via `"."`.
///
/// # Arguments
/// * `args` - Command-line arguments forwarded verbatim to the `bf` binary.
///
/// # Returns
/// The captured [`Output`] (exit status, stdout, and stderr) from the child process.
///
/// # Panics
/// Panics if spawning the `bf` binary fails or waiting for its output returns an I/O error.
fn bf(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bf"))
        .args(args)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint6"))
        .output()
        .unwrap()
}

/// Executes the `bf` CLI via [`bf`], asserts a zero exit status, and returns UTF-8 stdout.
///
/// On failure, the panic message includes the invoked arguments along with both stdout
/// and stderr (lossily decoded) to simplify test debugging.
///
/// # Arguments
/// * `args` - Command-line arguments forwarded to the `bf` binary.
///
/// # Returns
/// The captured standard output decoded as UTF-8.
///
/// # Panics
/// Panics if the subprocess fails to run, exits non-zero, or emits non-UTF-8 stdout.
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

/// Verifies `IrType::Weak` layout, RC tracking, boxing, and null-niche properties.
///
/// Confirms that a weak handle inherits the exact `(size, align)` of its target—8 bytes
/// for single-word RC pointers (`Str`, `Vec`, `Map`, `RawVal`), 16 bytes for fat trait
/// objects (`Dyn`), and 24 bytes for `Bytes` slices—and that wrapping it in
/// `IrType::Nullable` adds zero overhead because `Weak[T]` uses the `0x0` null-pointer niche.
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
        // Weak handles are unboxed RC values that reserve null as their `T?` niche.
        assert!(w.is_rc() && w.uses_null_niche() && !w.is_boxed());
        assert_eq!(w.mem_layout(), (bytes, 8));
        assert_eq!(IrType::Nullable(Box::new(w)).mem_layout(), (bytes, 8));
    }
}

/// Checks that Perceus RC insertion and FBIP lowering preserve and accurately count weak ops.
///
/// Compares the `pre-rc`, `post-fbip`, and `--json` IR dumps for `ownership_test.bf` to
/// ensure that:
/// - `PerceusFnStats::weak_op_count` matches the exact count of weak opcodes in each
///   function's formatted IR.
/// - Source-level weak instructions (`weak_new`, `weak_upgrade`, `weak_is_alive`) survive
///   both passes.
/// - Pass-synthesized RC and reuse instructions (`weak_dup`, `weak_drop`, `drop_reuse_write`)
///   are absent before RC insertion and present after FBIP lowering.
#[test]
fn weak_instructions_survive_perceus() {
    let before = run(&["dump", "perceus", "--pass=pre-rc", "ownership_test.bf"]);
    let after = run(&["dump", "perceus", "--pass=post-fbip", "ownership_test.bf"]);
    let dump = run(&["dump", "perceus", "--json", "ownership_test.bf"]);
    let json: serde_json::Value = serde_json::from_str(&dump).unwrap();
    let functions = json["functions"].as_array().unwrap();
    for function in functions {
        let ir = function["ir"].as_str().unwrap();
        // Trailing spaces anchor each opcode name so substring counts cannot collide.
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
    // User-authored weak ops must remain intact across RC insertion and FBIP passes.
    for op in ["weak_new ", "weak_upgrade ", "weak_is_alive "] {
        assert!(before.contains(op) && after.contains(op), "{op}");
    }
    // RC management and in-place reuse writes are introduced only by Perceus/FBIP lowering.
    for op in ["weak_dup ", "weak_drop ", "drop_reuse_write "] {
        assert!(!before.contains(op) && after.contains(op), "{op}");
    }
}

/// Runs the full `tests/sprint6` suite under `--check-leaks` and asserts clean execution.
///
/// Validates at least 17 passing tests (covering weak identity, collection detachment,
/// sidecar reuse, and closures) with zero failures or RC/sidecar leaks in the JSON report.
#[test]
fn weak_leak_and_identity_checks() {
    let report = run(&["test", ".", "--check-leaks", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert!(json["passed"].as_u64().unwrap() >= 17);
    assert_eq!(json["failed"], 0);
}

/// Verifies that invalid `Weak[T]` targets and call signatures produce structured HIR errors.
///
/// Writes each negative snippet to a PID-scoped temporary `.bf` file and invokes
/// `bf dump hir`, asserting a non-zero exit status, the expected error-code substring on
/// stderr, and the absence of compiler panics. Cases cover:
/// - Scalar, nullable, nested `Weak`, fixed array, anonymous record, and function targets.
/// - Invalid `Weak.new` operands, unboxed nominal records, and failing generic instantiations.
/// - Type-argument and value-argument arity mismatches on `Weak`, `Weak.new`, `upgrade`,
///   and `is_alive`.
/// - OS handle and FFI types that are undefined in Sprint 6.
#[test]
fn invalid_targets_and_argument_lists() {
    // Include the PID so parallel test binaries or processes do not overwrite the temp file.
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
        // OS handle and FFI types have no language definitions in this sprint, so match
        // any structured diagnostic prefix rather than a `Weak`-specific error code.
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
