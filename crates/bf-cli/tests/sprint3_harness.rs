//! Sprint 3 Automated Integration, Leak-Check, FBIP, Warning & Opaque Encapsulation Harness.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bf_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bf"))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run_bf(args: &[&str]) -> Output {
    Command::new(bf_bin())
        .args(args)
        .current_dir(workspace_root())
        .output()
        .expect("failed to execute `bf` binary")
}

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
    assert!(
        ir2.contains("drop_reuse") && ir2.contains("alloc_reuse_variant"),
        "expected drop_reuse + alloc_reuse_variant in set_list_head:\n{ir2}"
    );
}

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
    entries.sort();
    assert_eq!(entries.len(), 6, "expected 6 opaque compile-fail fixtures");

    for path in entries {
        let src = fs::read_to_string(&path).unwrap();
        let expected: Vec<String> = src
            .lines()
            .filter_map(|l| l.trim().strip_prefix("// @error").map(|r| r.trim().to_string()))
            .collect();
        assert!(!expected.is_empty());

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
    let _ = fs::remove_file(&tmp);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "warning-only program should still run!\nstderr:\n{stderr}"
    );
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
