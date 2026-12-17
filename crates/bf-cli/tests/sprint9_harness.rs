//! End-to-end ABI tests use separate host processes so an incorrect calling
//! convention, crash or unwinding panic cannot masquerade as a passing test.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint9")
}
fn bf(cmd: &str, path: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_bf"));
    c.env("CARGO_NET_OFFLINE", "true").arg(cmd).arg(path);
    c
}
fn run(c: &mut Command, code: i32) -> String {
    let r = c.output().unwrap();
    assert_eq!(
        r.status.code(),
        Some(code),
        "{c:?}\n{}",
        String::from_utf8_lossy(&r.stderr)
    );
    String::from_utf8(r.stdout).unwrap().replace("\r\n", "\n")
}
fn exe(dir: &Path) -> PathBuf {
    dir.join(format!("app{}", std::env::consts::EXE_SUFFIX))
}
#[test]
fn rust_bridge() {
    let d = tempfile::tempdir().unwrap();
    let p = fixtures().join("bridge");
    let expected = "Hello world\nb\"cba\"\n#Ok(HELLO)\n#Err(empty)\n42\n7\ntrue\n";
    assert_eq!(run(bf("run", &p).arg("--locked"), 0), expected);
    run(bf("run", &p).args(["--locked", "--", "panic"]), 101);
    assert!(run(bf("test", &p).args(["--locked", "--check-leaks"]), 0).contains("1 passed"));
    let archive = d.path().join("app.bfz");
    run(bf("pack", &p).arg("-o").arg(&archive), 0);
    let out = exe(d.path());
    run(
        bf("build", &archive)
            .args([
                "--locked",
                "--release",
                "--strip-docs",
                "--emit=obj,clif",
                "-o",
            ])
            .arg(&out),
        0,
    );
    for ext in ["obj", "clif"] {
        assert!(out.with_extension(ext).metadata().unwrap().len() > 0)
    }
    assert_eq!(run(&mut Command::new(&out), 0), expected);
    run(Command::new(out).arg("panic"), 101);
}
#[test]
fn c_imports() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    for dir in ["src", "ffi"] {
        fs::create_dir(p.join(dir)).unwrap()
    }
    fs::copy(fixtures().join("imports.bf"), p.join("src/main.bf")).unwrap();
    let lib = if cfg!(windows) {
        "ffi/provider.lib"
    } else {
        "ffi/libprovider.a"
    };
    run(
        Command::new("rustc")
            .args(["--edition", "2024", "--crate-type", "staticlib"])
            .arg(fixtures().join("provider.rs"))
            .arg("-o")
            .arg(p.join(lib)),
        0,
    );
    fs::write(p.join("bundle.json"),serde_json::json!({"schema_version":1,"kind":"app","name":"demo/geometry","version":"0.1.0","main":"src/main.bf","ffi":{"c_libs":[lib]}}).to_string()).unwrap();
    run(&mut bf("lock", p), 0);
    let expected = "3\n10007\n7\n10007\ntrue\nfalse\ntrue\n";
    assert_eq!(run(bf("run", p).arg("--locked"), 0), expected);
    let out = exe(p);
    run(bf("build", p).args(["--locked", "-o"]).arg(&out), 0);
    assert_eq!(run(&mut Command::new(out), 0), expected);
}
#[test]
fn rust_host() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let lib = if cfg!(windows) {
        "geometry.lib"
    } else {
        "libgeometry.a"
    };
    run(
        bf("build", &fixtures().join("exports.bf"))
            .args(["--staticlib", "-o"])
            .arg(p.join(lib)),
        0,
    );
    let out = exe(p);
    run(
        Command::new("rustc")
            .args(["--edition", "2024"])
            .arg(fixtures().join("host.rs"))
            .arg("-L")
            .arg(format!("native={}", p.display()))
            .arg("-o")
            .arg(&out),
        0,
    );
    assert_eq!(run(&mut Command::new(out), 0), "host passed\n");
}
#[test]
fn reject_invalid_foreign_declarations() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("bad.bf");
    for (source, expected) in [
        ("repr(C) type Bad = { data: Str }", "E_REPR_C"),
        ("repr(C) type Bad = { next: Bad }", "E_REPR_C"),
        (
            "pub extern \"C\" fn bad(x: Bytes) -> Bytes { x }",
            "E_FFI_TYPE",
        ),
        ("extern \"C\" { effect fn bad(x: Char) }", "E_FFI_TYPE"),
        ("extern \"C\" { effect fn bad(x: Int?) }", "E_FFI_TYPE"),
        ("fn bad(ref x: Int) -> Int { x }", "E_FFI_REF"),
        (
            "extern \"C\" { effect fn side() }\nfn bad() { side() }",
            "E_EFFECT_IN_PURE_FN",
        ),
    ] {
        fs::write(&p, format!("{source}\nfn main() {{}}\n")).unwrap();
        let out = bf("run", &p).output().unwrap();
        let msg = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && msg.contains(expected) && !msg.contains("panicked"),
            "{source}: {msg}"
        );
    }
}

#[test]
fn nested_layout() {
    assert!(
        run(
            bf("test", &fixtures().join("layout_test.bf")).arg("--check-leaks"),
            0
        )
        .contains("1 passed")
    );
}
#[test]
fn native_overflow() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("overflow.bf");
    fs::write(
        &p,
        "fn add(x: u8) -> u8 { x + 1 }\neffect fn main() { io.println(add(255)) }",
    )
    .unwrap();
    let out = exe(d.path());
    run(bf("build", &p).args(["--release", "-o"]).arg(&out), 0);
    assert_eq!(run(&mut Command::new(&out), 0), "0\n");
    run(
        bf("build", &p)
            .args(["--release", "--checked-overflow", "-o"])
            .arg(&out),
        0,
    );
    run(&mut Command::new(&out), 101);
}

#[test]
fn isolated_bridges() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    fs::create_dir(p.join("src")).unwrap();
    fs::write(p.join("bundle.json"),serde_json::json!({"schema_version":1,"name":"ex/root","version":"1.0.0","kind":"app","main":"src/main.bf","dependencies":{"ex/left":{"source":{"path":"left"}},"ex/right":{"source":{"path":"right"}}}}).to_string()).unwrap();
    fs::write(p.join("src/main.bf"),"use left::first\nuse right::second\neffect fn main(){io.println(first())\n io.println(second())}").unwrap();
    for (name, func, value) in [("left", "first", 17), ("right", "second", 42)] {
        let root = p.join(name);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir(root.join("ffi")).unwrap();
        fs::write(root.join("bundle.json"),serde_json::json!({"schema_version":1,"name":format!("ex/{name}"),"version":"1.0.0","kind":"lib","ffi":{"rust_bridge":"ffi/bridge.rs"}}).to_string()).unwrap();
        fs::write(root.join("src/lib.bf"),format!("extern \"rust\" from \"bridge\" {{ effect fn value() -> Int }}\npub effect fn {func}() -> Int {{ value() }}")).unwrap();
        fs::write(
            root.join("ffi/bridge.rs"),
            format!("pub fn value()->i64{{{value}}}"),
        )
        .unwrap();
    }
    run(&mut bf("lock", p), 0);
    assert_eq!(run(bf("run", p).arg("--locked"), 0), "17\n42\n");
    let out = exe(p);
    run(bf("build", p).args(["--locked", "-o"]).arg(&out), 0);
    assert_eq!(run(&mut Command::new(out), 0), "17\n42\n");
    fs::write(p.join("left/ffi/bridge.rs"), "pub fn value()->i64{0}").unwrap();
    run(bf("build", p).arg("--locked"), 1);
}
