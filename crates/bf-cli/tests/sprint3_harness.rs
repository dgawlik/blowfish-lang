//! Sprint 3 automated integration test harness for the `bf` CLI.
//!
//! Exercises the compiled `bf` binary end-to-end as a subprocess to verify four
//! Sprint 3 compiler and runtime guarantees:
//! - **Memory safety & FBIP runtime reuse**: runs `tests/sprint3` under
//!   `--check-leaks --json` and verifies zero leaked bytes plus expected reuse
//!   counts for boxed records and recursive ADTs.
//! - **Perceus FBIP IR lowering**: inspects `bf dump perceus --pass=post-fbip`
//!   JSON output to confirm `drop_reuse` pairs with `alloc_reuse_record` and
//!   `alloc_reuse_variant`.
//! - **Cross-module opaque encapsulation**: checks all six `fail_*.bf` fixtures
//!   in `tests/compile_fail/opaque_cases` fail compilation with their declared
//!   `// @error` diagnostics.
//! - **Non-fatal compiler warnings**: verifies `W_UNREACHABLE_PATTERN` and
//!   `W_UNMATCHED_TAG` are emitted to stderr without blocking execution.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Returns the path to the `bf` binary built by Cargo for this integration test crate.
fn bf_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bf"))
}

/// Resolves the repository workspace root directory from `CARGO_MANIFEST_DIR`.
///
/// Assumes this crate resides two levels below the workspace root
/// (`<root>/crates/bf-cli`).
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Executes the `bf` CLI with the given arguments and returns its captured output.
///
/// Runs with the working directory set to [`workspace_root`] so relative fixture
/// paths (such as `tests/sprint3`) resolve consistently regardless of where
/// `cargo test` is invoked.
///
/// # Panics
///
/// Panics if spawning or waiting for the `bf` subprocess fails.
fn run_bf(args: &[&str]) -> Output {
    Command::new(bf_bin())
        .args(args)
        .current_dir(workspace_root())
        .output()
        .expect("failed to execute `bf` binary")
}

/// Verifies the Sprint 3 Blowfish test suite passes with zero memory leaks and
/// active FBIP in-place reuse.
///
/// Runs `bf test tests/sprint3 --check-leaks --json`, asserts at least 20
/// passing tests with no failures, enforces `rc_stats.live_bytes == 0` for
/// every reported test, and confirms minimum `fbip_reuses` thresholds for both
/// the boxed-record and recursive-ADT reuse tests.
#[test]
fn sprint3_bf_test_suite_check_leaks() {
    let out = run_bf(&["test", "tests/sprint3", "--check-leaks", "--json"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "`bf test tests/sprint3 --check-leaks --json` failed!\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let json: Value = serde_json::from_str(&stdout).expect("valid JSON test report");
    let passed = json["passed"].as_u64().unwrap();
    let failed = json["failed"].as_u64().unwrap();
    let total = json["total"].as_u64().unwrap();
    assert_eq!(failed, 0, "expected 0 failed tests, got:\n{stdout}");
    assert!(
        passed >= 20 && passed == total,
        "expected >= 20 passing Sprint 3 tests, got {passed}/{total}:\n{stdout}"
    );

    let tests = json["tests"].as_array().unwrap();
    let mut saw_record_fbip = false;
    let mut saw_adt_fbip = false;
    for t in tests {
        let name = t["name"].as_str().unwrap();
        let rc = &t["rc_stats"];
        assert_eq!(
            rc["live_bytes"].as_u64().unwrap(),
            0,
            "test `{name}` leaked memory: {rc}"
        );
        // The fixture loops 100 iterations over a >32B boxed `BigState` record
        // and 50 iterations over `IntList`, so each must reuse its cell per iteration.
        if name == "test_fbip_boxed_record_zero_alloc_functional_update" {
            assert!(
                rc["fbip_reuses"].as_u64().unwrap() >= 100,
                "expected >= 100 boxed record FBIP reuses, got: {rc}"
            );
            saw_record_fbip = true;
        }
        if name == "test_fbip_recursive_adt_in_place_reuse" {
            assert!(
                rc["fbip_reuses"].as_u64().unwrap() >= 50,
                "expected >= 50 recursive ADT FBIP reuses, got: {rc}"
            );
            saw_adt_fbip = true;
        }
    }
    assert!(saw_record_fbip, "missing boxed record FBIP test");
    assert!(saw_adt_fbip, "missing recursive ADT FBIP test");
}

/// Verifies the post-FBIP Perceus IR pass emits reuse tokens and specialized
/// reuse allocations for both boxed records and recursive ADT variants.
///
/// Queries `bf dump perceus --pass=post-fbip --json` for:
/// - `bump_big_state`: expects `drop_reuse`, `alloc_reuse_record`, and
///   `stats.fbip_reuse_count >= 1` (`PerceusFnStats`).
/// - `set_list_head`: expects `drop_reuse` and `alloc_reuse_variant`.
#[test]
fn sprint3_perceus_fbip_dump_emits_record_and_variant_reuse() {
    let out = run_bf(&[
        "dump",
        "perceus",
        "tests/sprint3/row_polymorphism_and_fbip_test.bf",
        "--pass=post-fbip",
        "--fn=bump_big_state",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "bf dump perceus failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let fns = json["functions"].as_array().unwrap();
    assert_eq!(fns.len(), 1);
    let ir = fns[0]["ir"].as_str().unwrap();
    // `BigState` exceeds 32 bytes (6 x 8B = 48B), so it is Perceus-boxed and
    // eligible for in-place record cell reuse.
    assert!(
        ir.contains("drop_reuse") && ir.contains("alloc_reuse_record"),
        "expected drop_reuse + alloc_reuse_record in bump_big_state:\n{ir}"
    );
    assert!(
        fns[0]["stats"]["fbip_reuse_count"].as_u64().unwrap() >= 1,
        "expected fbip_reuse_count >= 1 for bump_big_state"
    );

    let out2 = run_bf(&[
        "dump",
        "perceus",
        "tests/sprint3/row_polymorphism_and_fbip_test.bf",
        "--pass=post-fbip",
        "--fn=set_list_head",
        "--json",
    ]);
    assert!(
        out2.status.success(),
        "bf dump perceus failed:\n{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let json2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    let fns2 = json2["functions"].as_array().unwrap();
    assert_eq!(fns2.len(), 1);
    let ir2 = fns2[0]["ir"].as_str().unwrap();
    // `IntList` is a recursive ADT, so matching `#Cons` reuses its variant cell.
    assert!(
        ir2.contains("drop_reuse") && ir2.contains("alloc_reuse_variant"),
        "expected drop_reuse + alloc_reuse_variant in set_list_head:\n{ir2}"
    );
}

/// Verifies all cross-module opaque encapsulation compile-fail fixtures are
/// rejected with their expected diagnostic codes.
///
/// Discovers the six `fail_*.bf` fixtures under
/// `tests/compile_fail/opaque_cases`, parses every `// @error <code>` directive
/// from each fixture, runs `bf dump perceus` on it, and asserts both a
/// non-zero exit status and the presence of each declared error code on stderr.
#[test]
fn sprint3_cross_module_opaque_encapsulation_compile_fail() {
    let dir = workspace_root()
        .join("tests")
        .join("compile_fail")
        .join("opaque_cases");
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("tests/compile_fail/opaque_cases must exist")
        .filter_map(|e| {
            let p = e.ok()?.path();
            let name = p.file_name()?.to_str()?;
            (name.starts_with("fail_") && name.ends_with(".bf")).then_some(p)
        })
        .collect();
    // Sort for deterministic iteration order across filesystems.
    entries.sort();
    assert_eq!(entries.len(), 6, "expected 6 opaque compile-fail fixtures");

    for path in entries {
        let src = fs::read_to_string(&path).unwrap();
        let expected: Vec<String> = src
            .lines()
            .filter_map(|l| l.trim().strip_prefix("// @error").map(|r| r.trim().to_string()))
            .collect();
        assert!(!expected.is_empty());

        // `dump perceus` exercises parsing, module resolution, type checking,
        // and IR lowering without executing the program.
        let out = run_bf(&["dump", "perceus", path.to_str().unwrap()]);
        assert!(
            !out.status.success(),
            "expected opaque encapsulation failure for `{}`, but succeeded!",
            path.display()
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        for code in &expected {
            assert!(
                stderr.contains(code),
                "opaque fixture `{}` missing expected `{code}`.\nActual stderr:\n{stderr}",
                path.display()
            );
        }
    }
}

/// Verifies that unreachable pattern arms and unmatched variant tags produce
/// compiler warnings without preventing the program from running.
///
/// Writes a temporary Blowfish program containing a redundant wildcard arm on a
/// closed polymorphic variant (`W_UNREACHABLE_PATTERN`) and a typoed tag
/// (`#NotFoud` matched against `#NotFound`, triggering `W_UNMATCHED_TAG`),
/// executes it via `bf run`, and asserts expected stdout (`"42\n1\n"`) along
/// with both warning codes on stderr.
#[test]
fn sprint3_compiler_warnings_unreachable_and_unmatched_tag() {
    let tmp = std::env::temp_dir().join("bf_sprint3_warnings_test.bf");
    fs::write(
        &tmp,
        r#"
fn check_warn(v: [#Ok(Int) | #Err(Str)]) -> Int {
    match v {
        #Ok(n) => n,
        #Err(_) => 0,
        _ => -1,
    }
}

fn make_typo(b: Bool) {
    if b { #Ok(1) } else { #NotFoud }
}

fn typo_warn(v: [#Ok(Int) | #NotFound | ..r]) -> Int {
    match v {
        #Ok(n) => n,
        #NotFound => 0,
        _ => 1,
    }
}

effect fn main() {
    io.println(check_warn(#Ok(42)))
    io.println(typo_warn(make_typo(false)))
}
"#,
    )
    .unwrap();

    let out = run_bf(&["run", tmp.to_str().unwrap()]);
    // Remove the temp file before asserting so test failures do not leave it behind.
    let _ = fs::remove_file(&tmp);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "warning-only program should still run!\nstderr:\n{stderr}"
    );
    // Normalize CRLF line endings for cross-platform stdout comparison.
    assert_eq!(stdout.replace("\r\n", "\n"), "42\n1\n");
    assert!(
        stderr.contains("W_UNREACHABLE_PATTERN"),
        "expected W_UNREACHABLE_PATTERN in stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("W_UNMATCHED_TAG"),
        "expected W_UNMATCHED_TAG in stderr:\n{stderr}"
    );
}
