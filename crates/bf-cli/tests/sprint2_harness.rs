//! Sprint 2 automated integration and stress-test harness for the `bf` CLI.
//!
//! Exercises the compiled `bf` binary end-to-end against both the committed
//! `tests/sprint2` fixtures and ephemeral temporary programs to verify:
//! 1. Pass-by-pass Perceus IR lowering via
//!    `bf dump perceus --pass=pre-rc|post-borrow|post-rc|post-fbip --json`.
//! 2. Zero-leak RC execution via `bf test tests/sprint2 --check-leaks --json`
//!    (covering strings, bytes, ranges, `Vec`, `Map`, `RawVal` FBIP, CoW
//!    snapshot iteration, in-out `mut` multi-value returns, `expect_exit`, and
//!    RC stress cases).
//! 3. `bf test` worker subprocess isolation (panic exit `101` and assertion
//!    failures do not abort sibling tests), stdout forwarding, and `--filter`.
//! 4. `bf run` handling of variant-returning `main() -> [#Ok(()) | ..]`,
//!    universal `io.println` formatting, and CRLF source normalization.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Returns the path to the compiled `bf` binary provided by Cargo for this
/// integration test target.
fn bf_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bf"))
}

/// Resolves the repository workspace root directory.
///
/// Assumes this crate lives at `<workspace>/crates/bf-cli` and walks two
/// parent directories up from `CARGO_MANIFEST_DIR`.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Invokes the `bf` CLI binary with the given arguments and captures output.
///
/// Runs with `workspace_root()` as the working directory so relative fixture
/// and standard-library paths resolve consistently regardless of where `cargo`
/// was invoked.
///
/// # Panics
///
/// Panics if the `bf` executable cannot be spawned.
fn run_bf(args: &[&str]) -> Output {
    Command::new(bf_bin())
        .args(args)
        .current_dir(workspace_root())
        .output()
        .expect("failed to execute `bf` binary")
}

/// Normalizes Windows CRLF (`\r\n`) line endings to Unix LF (`\n`).
///
/// Used before comparing captured stdout strings so assertions remain portable
/// across platforms.
fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// Verifies Perceus IR and JSON statistics across all four compiler passes on
/// `tests/sprint2/perceus_passes_fixture.bf`.
///
/// Confirms that:
/// - `pre-rc` leaves RC parameters `owned` with zero dup/drop operations.
/// - `post-borrow` infers read-only `str_byte_len` as `borrowed` while keeping
///   escaping `identity_str` as `owned`.
/// - `post-rc` inserts explicit `drop` instructions in `inc_rawval` without
///   FBIP reuse yet.
/// - `post-fbip` pairs the `drop` and allocation into `drop_reuse` +
///   `alloc_reuse` and reports `fbip_reuse_count >= 1`.
#[test]
fn perceus_pass_by_pass_dump_and_fbip_stats() {
    let fixture = workspace_root()
        .join("tests")
        .join("sprint2")
        .join("perceus_passes_fixture.bf");
    let path_str = fixture.to_str().unwrap();

    // 1. `pre-rc`: zero dup/drop/fbip_reuse, RC params default `owned`.
    let pre = run_bf(&["dump", "perceus", "--pass=pre-rc", "--json", path_str]);
    assert!(
        pre.status.success(),
        "pre-rc dump failed:\n{}",
        String::from_utf8_lossy(&pre.stderr)
    );
    let pre_json: serde_json::Value = serde_json::from_slice(&pre.stdout).unwrap();
    assert_eq!(pre_json["pass"], "pre-rc");
    let pre_fns = pre_json["functions"].as_array().unwrap();
    let pre_len = pre_fns
        .iter()
        .find(|f| f["name"] == "str_byte_len")
        .unwrap();
    assert!(pre_len["ir"].as_str().unwrap().contains("owned %v0: str"));
    assert_eq!(pre_len["stats"]["dup_count"], 0);
    assert_eq!(pre_len["stats"]["drop_count"], 0);

    // 2. `post-borrow`: `str_byte_len` inferred `borrowed`, `identity_str` stays `owned`.
    let post_b = run_bf(&["dump", "perceus", "--pass=post-borrow", "--json", path_str]);
    assert!(post_b.status.success());
    let pb_json: serde_json::Value = serde_json::from_slice(&post_b.stdout).unwrap();
    assert_eq!(pb_json["pass"], "post-borrow");
    let pb_fns = pb_json["functions"].as_array().unwrap();
    let pb_len = pb_fns.iter().find(|f| f["name"] == "str_byte_len").unwrap();
    let pb_id = pb_fns.iter().find(|f| f["name"] == "identity_str").unwrap();
    assert!(
        pb_len["ir"].as_str().unwrap().contains("borrowed %v0: str"),
        "expected read-only param to be inferred `borrowed`, got:\n{}",
        pb_len["ir"]
    );
    assert!(
        pb_id["ir"].as_str().unwrap().contains("owned %v0: str"),
        "expected escaping param to stay `owned`, got:\n{}",
        pb_id["ir"]
    );

    // 3. `post-rc`: `inc_rawval` has explicit `drop` before `alloc_box`, zero `fbip_reuse`.
    let post_rc = run_bf(&["dump", "perceus", "--pass=post-rc", "--json", path_str]);
    assert!(
        post_rc.status.success(),
        "post-rc dump failed:\n{}",
        String::from_utf8_lossy(&post_rc.stderr)
    );
    let prc_json: serde_json::Value = serde_json::from_slice(&post_rc.stdout).unwrap();
    let prc_fns = prc_json["functions"].as_array().unwrap();
    let prc_inc = prc_fns.iter().find(|f| f["name"] == "inc_rawval").unwrap();
    assert!(
        prc_inc["stats"]["drop_count"].as_u64().unwrap() >= 1,
        "expected drop in post-rc `inc_rawval`, got:\n{}",
        prc_inc["ir"]
    );
    assert_eq!(prc_inc["stats"]["fbip_reuse_count"], 0);

    // 4. `post-fbip`: `drop` + `alloc_box` paired into `drop_reuse` + `alloc_reuse`!
    let post_fbip = run_bf(&["dump", "perceus", "--pass=post-fbip", "--json", path_str]);
    assert!(
        post_fbip.status.success(),
        "post-fbip dump failed:\n{}",
        String::from_utf8_lossy(&post_fbip.stderr)
    );
    let pf_json: serde_json::Value = serde_json::from_slice(&post_fbip.stdout).unwrap();
    let pf_fns = pf_json["functions"].as_array().unwrap();
    let pf_inc = pf_fns.iter().find(|f| f["name"] == "inc_rawval").unwrap();
    let pf_ir = pf_inc["ir"].as_str().unwrap();
    assert!(
        pf_ir.contains("drop_reuse") && pf_ir.contains("alloc_reuse"),
        "expected FBIP `drop_reuse` + `alloc_reuse` in `inc_rawval`, got:\n{pf_ir}"
    );
    assert!(
        pf_inc["stats"]["fbip_reuse_count"].as_u64().unwrap() >= 1,
        "expected fbip_reuse_count >= 1 in JSON stats"
    );
}

/// Runs the full `tests/sprint2` suite with `--check-leaks --json` and asserts
/// that every discovered test passes with balanced reference-counting stats.
///
/// Requires at least 15 discovered tests to guard against accidental fixture
/// skipping, and checks that every test finishes with `live_bytes == 0` and
/// `allocs == frees`.
#[test]
fn sprint2_bf_test_suite_check_leaks() {
    let dir = workspace_root().join("tests").join("sprint2");
    let out = run_bf(&["test", dir.to_str().unwrap(), "--check-leaks", "--json"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "`bf test tests/sprint2 --check-leaks --json` failed!\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let report: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("invalid JSON from `bf test --json`: {e}\nraw:\n{stdout}"));
    assert_eq!(report["check_leaks"], true);
    assert_eq!(report["failed"], 0, "expected 0 failures:\n{stdout}");
    let total = report["total"].as_u64().unwrap();
    assert!(
        total >= 15,
        "expected at least 15 Sprint 2 tests discovered, found {total}"
    );

    for t in report["tests"].as_array().unwrap() {
        assert_eq!(t["status"], "passed", "test failed: {t}");
        let stats = &t["rc_stats"];
        assert_eq!(stats["live_bytes"], 0, "live_bytes != 0 for {}", t["name"]);
        assert_eq!(
            stats["allocs"], stats["frees"],
            "allocs != frees for {}",
            t["name"]
        );
    }
}

/// Verifies `bf test` subprocess isolation, stdout capture/printing, and
/// `--filter` selection using a temporary generated test file.
///
/// Ensures that a panicking test (expected exit status `101`) and an assertion
/// failure are each reported as failures without preventing subsequent sibling
/// tests from running and passing, that human output prints captured stdout by
/// default, and that `--filter` can isolate a passing subset with exit code `0`.
#[test]
fn bf_test_worker_isolation_and_filter() {
    // Key the scratch directory by PID to avoid collisions across parallel test binaries.
    let tmp = std::env::temp_dir().join(format!("bf_sprint2_iso_{}", std::process::id()));
    let _ = fs::create_dir_all(&tmp);
    let test_file = tmp.join("isolation_test.bf");
    fs::write(
        &test_file,
        r#"
use std::testing

effect fn test_a_panics() {
    panic("isolated crash")
}

fn test_b_fails_assert() {
    testing.assert_eq(1, 2)?
    #Ok(())
}

fn test_c_passes_after_crash() {
    testing.assert_eq("ok", "ok")?
    #Ok(())
}

effect fn test_d_prints_stdout() {
    io.println("hello from test")
}
"#,
    )
    .unwrap();

    // Full run: panic & assert failure are isolated; `test_c_passes_after_crash` still passes!
    let out = run_bf(&["test", test_file.to_str().unwrap(), "--json"]);
    assert!(
        !out.status.success(),
        "suite with failing tests must exit 1"
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["total"], 4);
    assert_eq!(report["passed"], 2);
    assert_eq!(report["failed"], 2);
    let tests = report["tests"].as_array().unwrap();
    assert_eq!(tests[0]["name"], "test_a_panics");
    assert_eq!(tests[0]["status"], "failed");
    assert!(tests[0]["message"].as_str().unwrap().contains("101"));
    assert_eq!(tests[1]["name"], "test_b_fails_assert");
    assert_eq!(tests[1]["status"], "failed");
    assert!(
        tests[1]["message"]
            .as_str()
            .unwrap()
            .contains("actual `1` != expected `2`")
    );
    assert_eq!(tests[2]["name"], "test_c_passes_after_crash");
    assert_eq!(tests[2]["status"], "passed");
    assert_eq!(tests[3]["name"], "test_d_prints_stdout");
    assert_eq!(tests[3]["status"], "passed");
    assert_eq!(
        normalize_newlines(tests[3]["stdout"].as_str().unwrap()),
        "hello from test\n"
    );

    // Default (non-JSON) mode prints test stdout directly after the test result line!
    let human = run_bf(&[
        "test",
        test_file.to_str().unwrap(),
        "--filter",
        "prints_stdout",
    ]);
    assert!(human.status.success());
    let human_out = normalize_newlines(&String::from_utf8_lossy(&human.stdout));
    assert!(
        human_out.contains("hello from test\n"),
        "expected test stdout to be printed by default, got:\n{human_out}"
    );

    // `--filter passes` runs only the passing test and exits 0!
    let filtered = run_bf(&[
        "test",
        test_file.to_str().unwrap(),
        "--filter",
        "passes",
        "--check-leaks",
        "--json",
    ]);
    assert!(filtered.status.success());
    let f_report: serde_json::Value = serde_json::from_slice(&filtered.stdout).unwrap();
    assert_eq!(f_report["total"], 1);
    assert_eq!(f_report["passed"], 1);

    let _ = fs::remove_dir_all(&tmp);
}

/// Verifies variant-returning `main` behavior, universal `io.println`
/// formatting, and CRLF source normalization across regular and interpolated
/// string literals.
///
/// Exercises three temporary programs:
/// 1. `main` returning `#Ok(())` while printing a `Vec`, a byte literal with
///    an escaped null byte, and a nullable `Str?` (`null`).
/// 2. `main` propagating `#Boom("kaboom")`, which must exit with code `1` and
///    write the formatted variant to stderr.
/// 3. A CRLF-encoded test file verifying raw `\r\n` inside regular and
///    interpolated string literals normalizes to `\n`.
#[test]
fn main_variant_return_and_universal_println() {
    // Key the scratch directory by PID to avoid collisions across parallel test binaries.
    let tmp = std::env::temp_dir().join(format!("bf_sprint2_main_{}", std::process::id()));
    let _ = fs::create_dir_all(&tmp);

    // 1. `main` returning `#Ok(())` + universal `io.println` on Sprint 2 types
    let ok_file = tmp.join("main_ok.bf");
    fs::write(
        &ok_file,
        r#"
effect fn main() {
    let mut v = Vec.new[Int]()
    v.push(1)
    v.push(2)
    io.println(v)
    io.println(b"AB\x00")
    let n: Str? = null
    io.println(n)
    #Ok(())
}
"#,
    )
    .unwrap();
    let ok_out = run_bf(&["run", ok_file.to_str().unwrap()]);
    assert!(
        ok_out.status.success(),
        "main_ok failed:\n{}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    assert_eq!(
        normalize_newlines(&String::from_utf8(ok_out.stdout).unwrap()),
        "[1, 2]\nb\"AB\\x00\"\nnull\n"
    );

    // 2. `main` returning `#Boom("kaboom")` exits with code 1 and prints formatted error to stderr
    let err_file = tmp.join("main_err.bf");
    fs::write(
        &err_file,
        r#"
fn fail_me() -> [#Ok(()) | #Boom(Str)] {
    #Boom("kaboom")
}

effect fn main() {
    fail_me()?
    #Ok(())
}
"#,
    )
    .unwrap();
    let err_out = run_bf(&["run", err_file.to_str().unwrap()]);
    assert_eq!(err_out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&err_out.stderr).contains("#Boom(kaboom)"),
        "expected formatted error on stderr, got:\n{}",
        String::from_utf8_lossy(&err_out.stderr)
    );

    // 3. Explicit CRLF (`\r\n`) source normalization inside regular & interpolated strings.
    // Written as raw bytes so `\r\n` is preserved verbatim regardless of host line endings.
    let crlf_file = tmp.join("crlf_strings_test.bf");
    fs::write(
        &crlf_file,
        b"use std::testing\r\nfn test_crlf_norm() {\r\n    let x = 7\r\n    let s1 = \"a\r\nb\"\r\n    let s2 = \"a\r\n{x}\r\nb\"\r\n    testing.assert_eq(s1, \"a\\nb\")?\r\n    testing.assert_eq(s2, \"a\\n7\\nb\")?\r\n    #Ok(())\r\n}\r\n",
    )
    .unwrap();
    let crlf_out = run_bf(&[
        "test",
        crlf_file.to_str().unwrap(),
        "--check-leaks",
        "--json",
    ]);
    assert!(
        crlf_out.status.success(),
        "CRLF normalization test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&crlf_out.stdout),
        String::from_utf8_lossy(&crlf_out.stderr)
    );

    let _ = fs::remove_dir_all(&tmp);
}
