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

#[test]
fn structural_json_is_opt_in_and_respects_opacity() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("main.bf");
    let path = file.to_str().unwrap();
    fs::write(
        &file,
        "use std::json\nfn main() { let _ = json.parse(\"null\") }\n",
    )
    .unwrap();
    let out = run_bf(&["dump", "hir", path]);
    let hir = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(hir.contains("parse_number"));
    for helper in ["encode_vec", "decode_field", "decode_f64", "to_value"] {
        assert!(!hir.contains(helper), "unused codec emitted: {helper}");
    }

    for (source, code) in [
        (
            "use std::meta\nfn main() { let _ = meta.field_names[Int]() }",
            "E_META",
        ),
        (
            "use std::json\nopaque type Secret = Int\nfn main() { let _ = json.encode({ secret: Secret(7) }) }",
            "E_CODEC_TYPE",
        ),
        (
            "use std::json\nopaque type Secret = Int\nfn main() { let _ = json.decode[Secret](\"1\") }",
            "E_CODEC_TYPE",
        ),
        (
            "use std::json\nfn main() { let _ = json.encode(fn(x: Int) { x }) }",
            "E_CODEC_TYPE",
        ),
    ] {
        fs::write(&file, source).unwrap();
        let out = run_bf(&["run", path]);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && error.contains(code) && error.contains("main.bf:"),
            "{error}"
        );
    }
}

#[test]
fn codec_contract_is_checked_in_the_defining_module() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.bf");
    let module = dir.path().join("wire.bf");
    // A compatible helper in the caller must never satisfy a codec's
    // dependency. Try a missing, mistyped, mutable and effectful definition.
    fs::write(
        &main,
        r#"use wire
fn encode_bool(b: Bool) -> [#Ok(Str) | #WireError(Str)] { #Ok("caller") }
fn main() { let _ = wire.to_value(true) }
"#,
    )
    .unwrap();
    for helper in [
        "",
        "fn encode_bool(b: Int) -> R[Str] { #Ok(\"bad\") }",
        "fn encode_bool(mut b: Bool) -> R[Str] { #Ok(\"bad\") }",
        "effect fn encode_bool(b: Bool) -> R[Str] { #Ok(\"bad\") }",
        "fn encode_bool(b: Bool) -> [#Ok(Str) | #Other(Str)] { #Ok(\"bad\") }",
    ] {
        fs::write(&module, format!("use std::meta\nalias R[T] = [#Ok(T) | #WireError(Str)]\npub fn to_value[T](v: T) -> R[Str] {{ meta.project[Str](v) }}\n{helper}\n")).unwrap();
        let out = run_bf(&["run", main.to_str().unwrap()]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success()
                && err.contains("E_CODEC")
                && err.contains("encode_bool")
                && err.contains("main.bf:3"),
            "{helper}: {err}"
        );
    }
}
