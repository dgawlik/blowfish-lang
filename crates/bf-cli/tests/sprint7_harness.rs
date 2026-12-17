//! End-to-end tests for the concurrency front end, transfer IR, and OS workers.
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bf"));
    cmd.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint7"));
    cmd
}

fn run(args: &[&str]) -> String {
    let result = command().args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

// A self-join regression must fail the test instead of wedging the suite.
fn bounded_run(name: &str) -> Output {
    let mut child = command()
        .args(["run", name])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{name} hung");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn language_hasher_and_publication_ir() {
    let out = bounded_run("hasher.bf");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("Hash of 3 bytes = ") && text.trim_end().ends_with("Processed: 1"));
    let pre = run(&["dump", "perceus", "--pass=pre-rc", "hasher.bf"]);
    assert!(!pre.contains("mark_shared "));
    let post = run(&["dump", "perceus", "--pass=post-fbip", "--json", "hasher.bf"]);
    let json: serde_json::Value = serde_json::from_str(&post).unwrap();
    let mut count = 0;
    for f in json["functions"].as_array().unwrap() {
        let ir = f["ir"].as_str().unwrap();
        let marks = ir.matches("mark_shared ").count();
        assert_eq!(f["stats"]["mark_shared_count"], marks);
        count += marks;
    }
    assert!(count >= 3 && post.contains("reply_new") && post.contains("Reply[u64]"));
}

#[test]
fn join_and_ask_traps() {
    for (name, expected) in [
        ("self_join.bf", "DeadlockError"),
        ("self_ask.bf", "DeadlockError"),
        ("double_join.bf", "AlreadyJoinedError"),
    ] {
        let out = bounded_run(name);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "{name}: {err}");
        assert!(err.contains(expected), "{name}: {err}");
    }
}

#[test]
fn mailbox_lifetimes_and_contention() {
    let out = run(&["test", ".", "--check-leaks", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["failed"], 0);
    assert!(json["passed"].as_u64().unwrap() >= 26);
}

#[test]
fn reject_invalid_programs() {
    let path = std::env::temp_dir().join(format!("bf_conc_check_{}.bf", std::process::id()));
    for (diagnostic, source) in [
        (
            "E_INBOX_ESCAPE",
            "effect fn main(){let w=spawn(i){i}\nw.close()}",
        ),
        (
            "E_INBOX_ESCAPE",
            "effect fn main(){let w=spawn(i){let z=spawn { i.recv() }\nz.join()}\nw.close()}",
        ),
        (
            "E_INBOX_ESCAPE",
            "effect fn main(){let w=spawn(i){let f=effect fn(){i.recv()}\n()}\nw.close()}",
        ),
        (
            "E_INBOX_ESCAPE",
            "effect fn main(){let w=spawn(i){let s=spawn(j){let _=j.recv()}\nlet _=s.send(i)}\nw.close()}",
        ),
        (
            "E_INBOX_ESCAPE",
            "effect fn main(){let w=spawn(i){#Hidden(i)}\nw.close()}",
        ),
        ("E_EFFECT_IN_PURE_FN", "fn bad(){let t=spawn { 1 }}"),
        (
            "E_EFFECT_IN_PURE_FN",
            "fn bad(w:Thread[Int,Int]) {let _=w.join()}",
        ),
        (
            "E_EFFECT_CEILING",
            "effect<conc> fn bad(){let w=spawn {io.println(1)}}",
        ),
        (
            "E_NO_MAILBOX",
            "effect fn main(){let w=spawn { 1 }\nlet _=w.send(2)}",
        ),
        (
            "E_TYPE_MISMATCH",
            "effect fn main(){let t:Thread[Str,Unit]=spawn(i){()}\nlet _=t.send(1)}",
        ),
        (
            "E_TYPE_MISMATCH",
            "effect fn main(){let t=spawn(i){match i.recv(){#Msg(#Go(n))=>n\n#Closed=>0}}\nlet _=t.send(#Other)}",
        ),
        (
            "E_TYPE_MISMATCH",
            "effect fn bad(r:Reply[Str]){let _=r.send(1)}",
        ),
        ("E_TYPE_ARITY", "fn bad(w:Thread[Int]){}"),
        (
            "E_ARITY_MISMATCH",
            "effect fn bad(w:Thread[Int,Unit]){let _=w.try_join(3)}",
        ),
        ("E_SPAWN_CAP", "effect fn main(){let w=spawn(i, size:2){1}}"),
        (
            "E_MUT_CLOSURE_CAPTURE",
            "effect fn main(){let mut n=1\nlet w=spawn {n=2}\nw.join()}",
        ),
        ("E_WEAK_TARGET", "fn bad(w:Weak[Reply[Str]]){}"),
        ("E_WEAK_TARGET", "fn bad(w:Weak[Inbox[Str]]){}"),
    ] {
        std::fs::write(&path, source).unwrap();
        let out = command()
            .args(["dump", "hir", path.to_str().unwrap()])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && stderr.contains(diagnostic) && !stderr.contains("panicked"),
            "{source} expected {diagnostic}\n{stderr}"
        );
    }
    std::fs::remove_file(path).unwrap();
}
