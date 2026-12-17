use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};
fn bf(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bf"));
    cmd.current_dir(dir);
    cmd
}
fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn run(dir: &Path, args: &[&str]) -> String {
    ok(bf(dir).args(args).output().unwrap())
}
fn fixtures() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/sprint8"))
}
fn write(dir: &Path, path: &str, s: &str) {
    let f = dir.join(path);
    fs::create_dir_all(f.parent().unwrap()).unwrap();
    fs::write(f, s).unwrap();
}
fn app(dir: &Path, source: &str) {
    write(dir,"bundle.json",&json!({"schema_version":1,"name":"ex/app","kind":"app","main":"src/main.bf","version":"0.1.0"}).to_string());
    write(dir, "src/main.bf", source);
}
#[test]
fn operating_system() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(
        dir.path(),
        &["test", fixtures().to_str().unwrap(), "--check-leaks"],
    );
    assert!(out.contains("10 passed"));
    let fail = bf(fixtures()).args(["run", "aliased.bf"]).output().unwrap();
    assert!(String::from_utf8_lossy(&fail.stderr).contains("E_ALIASED_HANDLE"));
    let mut child = bf(fixtures())
        .args(["run", "args.bf", "--", "two words", "--strip-docs"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"input\n").unwrap();
    assert_eq!(
        ok(child.wait_with_output().unwrap())
            .lines()
            .collect::<Vec<_>>(),
        ["2", "two words", "--strip-docs", "input"]
    );
    write(
        dir.path(),
        "child.bf",
        "use std::proc\neffect fn main(args: Vec[Str]) {\n let mut a = Vec.new[Str]()\n a.push(\"--help\")\n let p = proc.spawn(args[0], a)?\n let status = p.wait()?\n io.println(status)\n #Ok(())\n}",
    );
    assert_eq!(
        run(
            dir.path(),
            &["run", "child.bf", "--", env!("CARGO_BIN_EXE_bf")]
        )
        .trim(),
        "0"
    );
    for (n, status) in [(0, 0), (99, 99), (100, 101), (-1, 101)] {
        write(
            dir.path(),
            "exit.bf",
            &format!("effect fn main(){{ io.exit({n}) }}"),
        );
        let o = bf(dir.path()).args(["run", "exit.bf"]).output().unwrap();
        assert_eq!(o.status.code(), Some(status));
        if status == 101 {
            assert!(String::from_utf8_lossy(&o.stderr).contains("InvalidExitCode"))
        }
    }
}
#[test]
fn audit_surface_and_drift() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let lib = "fn apply(f, x) { f(x) }\npub extern \"C\" fn exported(x: i32) -> i32 { x }";
    app(d, "effect fn main(){ io.println(1) }");
    write(d,"bundle.json",&json!({"schema_version":1,"name":"ex/app","kind":"app","main":"src/main.bf","version":"0.1.0","dependencies":{"ex/base":{"source":{"path":"base"}}}}).to_string());
    write(
        d,
        "base/bundle.json",
        &json!({"schema_version":1,"name":"ex/base","kind":"lib","version":"1.0.0"}).to_string(),
    );
    write(d, "base/src/lib.bf", lib);
    run(d, &["lock"]);
    run(d, &["audit", "--locked", "-o", "base.json"]);
    let old = fs::read_to_string(d.join("base.json")).unwrap();
    assert_eq!(old, run(d, &["audit"]));
    let v: Value = serde_json::from_str(&old).unwrap();
    assert_eq!(v["summary"]["pure_bundles"], json!(["ex/base@1.0.0"]));
    write(d, "src/main.bf", "\n\neffect fn main(){ io.println(1) }");
    run(d, &["audit", "--check", "base.json"]);
    write(
        d,
        "base/src/hidden.bf",
        r#"use std::net as network
use std::fs::{read_text as read}
use std::proc
extern "C" { fn foreign(x: i32) -> i32 }
fn hidden() { effect fn() { network.connect("example.test:443") } }
fn first_class() { read }
effect fn foreign_call() { foreign(1) }
effect fn tool(cmd) { proc.spawn(cmd) }
effect fn go() { let t = spawn(q, cap: 9) { q.recv() } }
"#,
    );
    let check = bf(d)
        .args(["audit", "--check", "base.json"])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&check.stderr).contains("transitive_effects"));
    assert!(
        !bf(d)
            .args(["audit", "--locked"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let r: Value = serde_json::from_str(&run(d, &["audit"])).unwrap();
    let id = "ex/base@1.0.0";
    let caps = &r["bundles"][id]["capabilities"];
    assert_eq!(caps["conc"]["max_requested_cap"], 9);
    assert_eq!(caps["net"]["hosts"], json!(["example.test:443"]));
    assert_eq!(caps["fs"]["paths"], json!(["<dynamic>"]));
    assert_eq!(caps["ffi"]["extern_c_symbols"], json!(["foreign"]));
    assert_eq!(caps["proc"]["cmds"], json!(["<dynamic>"]));
    assert_eq!(r["summary"]["proc_bundles"], json!([id]));
    assert_eq!(r["summary"]["ffi_bundles"], json!([id]));
    assert_eq!(
        r["bundles"]["ex/app@0.1.0"]["direct_effects"],
        json!(["io"])
    );
    assert!(
        r["bundles"][id]["sites"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["fn"] == "hidden" && s["loc"] == "src/hidden.bf:5")
    );
}
#[test]
fn bridge_digest_and_build_script() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(d,"bundle.json",&json!({"schema_version":1,"name":"ex/base","kind":"lib","version":"1.0.0","ffi":{"rust_bridge":"ffi/bridge.rs","rust_crates":{"example":{"version":"1","features":["fast"]}},"c_libs":["z"]}}).to_string());
    write(d, "src/lib.bf", "pub fn pure(){ 1 }");
    write(d, "ffi/bridge.rs", "pub fn bridge() {}");
    write(d, "ffi/build.rs", "fn main(){ panic!() }");
    run(d, &["audit", "-o", "audit.json"]);
    let r: Value = serde_json::from_slice(&fs::read(d.join("audit.json")).unwrap()).unwrap();
    let ffi = &r["bundles"]["ex/base@1.0.0"]["capabilities"]["ffi"];
    assert_eq!(ffi["rust_bridge"]["sha256"].as_str().unwrap().len(), 64);
    assert!(!ffi["build_scripts"]["ffi/build.rs"].is_null());
    write(d, "ffi/bridge.rs", "pub fn changed() {}");
    assert_eq!(
        bf(d)
            .args(["audit", "--check", "audit.json"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(1)
    );
}
#[test]
fn run_archive_and_module_alias() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    app(d, "effect fn main(){ io.println(42) }");
    run(d, &["pack", "-o", "app.bfz"]);
    assert_eq!(run(d, &["run", "app.bfz"]).trim(), "42");
    write(d,"bundle.json",&json!({"schema_version":1,"name":"ex/app","kind":"app","main":"src/main.bf","version":"0.1.0","dependencies":{"ex/thing":{"alias":"answer","source":{"path":"thing"}}},"test":{"dir":"cases"}}).to_string());
    write(
        d,
        "thing/bundle.json",
        &json!({"schema_version":1,"name":"ex/thing","kind":"lib","version":"1.0.0"}).to_string(),
    );
    write(d, "thing/src/lib.bf", "pub fn value(){ 42 }");
    write(
        d,
        "src/main.bf",
        "use answer\neffect fn main(){ io.println(answer.value()) }",
    );
    write(
        d,
        "cases/answer_test.bf",
        "use answer::value\neffect fn test_answer(){ testing.assert_eq(value(),42) }",
    );
    run(d, &["lock"]);
    assert_eq!(run(d, &["run", "--locked"]).trim(), "42");
    assert!(run(d, &["test", "--locked"]).contains("1 passed"));
}
#[test]
fn typed_targets_and_receiver_resolution() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    app(
        d,
        r#"use std::{net as sockets, io as console}
effect fn main(){
 let socket = sockets.udp_bind("127.0.0.1:0")?
 socket.send_to("localhost:1234", Bytes.from("hello"))?
 socket.close()?
 let value = console.env_get("PORT")
 #Ok(())
}"#,
    );
    let report: Value = serde_json::from_str(&run(d, &["audit"])).unwrap();
    let caps = &report["bundles"]["ex/app@0.1.0"]["capabilities"];
    assert_eq!(caps["io"]["env_keys"], json!(["PORT"]));
    assert_eq!(
        caps["net"]["addrs"],
        json!(["127.0.0.1:0", "localhost:1234"])
    );
    assert!(caps["conc"].is_null(), "{caps}");
}
#[test]
fn cargo_lock_digest() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    write(d,"bundle.json",&json!({"schema_version":1,"name":"ex/base","kind":"lib","version":"1.0.0","ffi":{"rust_crates":{"serde":{"version":"1","default_features":false}}}}).to_string());
    write(d, "src/lib.bf", "pub fn pure(){ 1 }");
    ok(bf(d)
        .env("CARGO_NET_OFFLINE", "true")
        .arg("lock")
        .output()
        .unwrap());
    run(d, &["audit", "--locked"]);
    let mut lock: Value =
        serde_json::from_slice(&fs::read(d.join("bundle.lock")).unwrap()).unwrap();
    let ffi = &mut lock["ffi_lock"]["ex/base@1.0.0"];
    assert_eq!(ffi["cargo_lock_sha256"].as_str().unwrap().len(), 64);
    ffi["cargo_lock"] = json!("tampered");
    write(d, "bundle.lock", &lock.to_string());
    assert!(
        !bf(d)
            .args(["audit", "--locked"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn unknown_operations_are_diagnostics() {
    let t = tempfile::tempdir().unwrap();
    for code in [
        "effect fn main(){ std::net::unknown(3) }",
        "use std::fs\nfn main(){ let f=fs.unknown }",
    ] {
        write(t.path(), "invalid.bf", code);
        let output = bf(t.path()).args(["run", "invalid.bf"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("E_UNKNOWN_STD_OP"));
    }
}

#[test]
fn nominal_identity_across_a_diamond() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    write(dir,"bundle.json",&json!({"schema_version":1,"name":"ex/root","version":"1.0.0","kind":"app","main":"src/main.bf","dependencies":{"ex/left":{"source":{"path":"left"}},"ex/right":{"source":{"path":"right"}}}}).to_string());
    write(
        dir,
        "src/main.bf",
        "use left::source\nuse right::sink\neffect fn main(){io.println(sink(source()))}",
    );
    for ver in [1, 2] {
        let d = dir.join(format!("v{ver}"));
        write(&d,"bundle.json",&json!({"schema_version":1,"name":"ex/model","version":format!("{ver}.0.0"),"kind":"lib"}).to_string());
        write(
            &d,
            "src/lib.bf",
            "pub type Item = { number: Int }\npub fn make(){Item { number:42 }}\npub fn read(x:Item){x.number}",
        );
    }
    let branch = |name: &str, ver| {
        write(&dir.join(name),"bundle.json",&json!({"schema_version":1,"name":format!("ex/{name}"),"version":"1.0.0","kind":"lib","dependencies":{"ex/model":{"source":{"path":format!("../v{ver}")}}}}).to_string())
    };
    write(
        dir,
        "left/src/lib.bf",
        "use model::make\npub fn source(){make()}",
    );
    write(
        dir,
        "right/src/lib.bf",
        "use model::{Item,read}\npub fn sink(x: Item){read(x)}",
    );
    branch("left", 1);
    branch("right", 1);
    assert_eq!(run(dir, &["run"]).trim(), "42");
    branch("right", 2);
    let out = bf(dir).arg("run").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("E_TYPE_MISMATCH"));
}
