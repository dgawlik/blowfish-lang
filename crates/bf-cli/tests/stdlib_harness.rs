//! Verification harness for Blowfish-written standard library (`stdlib/*.bf`).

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
fn stdlib_bf_test_suite_check_leaks() {
    let out = run_bf(&["test", "tests/stdlib", "--check-leaks", "--json"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "`bf test tests/stdlib --check-leaks --json` failed!\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let json: Value = serde_json::from_str(&stdout).expect("valid JSON test report");
    assert_eq!(json["failed"].as_u64().unwrap(), 0, "{stdout}");
    assert!(
        json["passed"].as_u64().unwrap() >= 9,
        "expected >= 9 stdlib tests (5 core + 4 json), got:\n{stdout}"
    );
    for t in json["tests"].as_array().unwrap() {
        let rc = &t["rc_stats"];
        assert_eq!(rc["live_bytes"].as_u64().unwrap(), 0, "leak in {t}");
        assert_eq!(
            rc["allocs"].as_u64().unwrap(),
            rc["frees"].as_u64().unwrap(),
            "alloc/free mismatch in {t}"
        );
    }
}

#[test]
fn std_internal_os_primitives_are_private_to_stdlib() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, src) in [
        (
            "use_internal.bf",
            "use std::__os\neffect fn main() { let _ = __os.time_now() }\n",
        ),
        (
            "call_internal.bf",
            "effect fn main() { let _ = std::__os::time_now() }\n",
        ),
    ] {
        let file = tmp.path().join(name);
        fs::write(&file, src).unwrap();
        let out = run_bf(&["run", file.to_str().unwrap()]);
        assert!(!out.status.success(), "{name} should fail");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("E_PRIVATE_ITEM"),
            "expected E_PRIVATE_ITEM for {name}, got:\n{stderr}"
        );
    }
}

#[test]
fn bf_stdlib_dir_override_works() {
    let tmp = tempfile::tempdir().unwrap();
    let custom_std = tmp.path().join("custom_std");
    fs::create_dir(&custom_std).unwrap();
    fs::write(
        custom_std.join("math.bf"),
        "pub fn magic() -> Int { 777 }\n",
    )
    .unwrap();
    let app = tmp.path().join("app.bf");
    fs::write(
        &app,
        "use std::math\nuse std::io\neffect fn main() { io.println(math.magic()) }\n",
    )
    .unwrap();
    let out = Command::new(bf_bin())
        .args(["run", app.to_str().unwrap()])
        .env("BF_STDLIB_DIR", &custom_std)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "777");
}
