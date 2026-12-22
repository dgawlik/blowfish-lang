//! End-to-end integration tests for the concurrency front end, transfer IR, and OS workers.
//!
//! This harness invokes the compiled `bf` CLI binary (`CARGO_BIN_EXE_bf`) with its working
//! directory set to `tests/sprint7` so fixture paths resolve relative to that directory.
//! Together, the tests verify:
//! - Zero-copy worker request/reply execution and Perceus publication lowering
//!   (`mark_shared` and `reply_new`).
//! - Runtime deadlock and lifecycle traps (`DeadlockError`, `AlreadyJoinedError`) under a
//!   bounded wall-clock timeout.
//! - Leak-checked mailbox lifetime and contention tests via `bf test --check-leaks --json`.
//! - Front-end static rejection diagnostics without compiler panics via `bf dump hir`.
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Builds a [`Command`] targeting the `bf` CLI binary rooted at `tests/sprint7`.
///
/// # Returns
/// A configured [`Command`] whose current working directory is `<workspace>/tests/sprint7`.
fn command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bf"));
    cmd.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint7"));
    cmd
}

/// Runs the `bf` CLI with `args` and returns its captured UTF-8 standard output.
///
/// # Arguments
/// - `args`: CLI arguments passed directly to the `bf` binary.
///
/// # Returns
/// The process stdout decoded as a UTF-8 [`String`].
///
/// # Panics
/// Panics if spawning fails, the process exits with a non-zero status (printing both stdout
/// and stderr for diagnosis), or stdout is not valid UTF-8.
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

/// Runs `bf run <name>` with piped output and a 15-second wall-clock timeout.
///
/// A self-join or self-ask regression must fail the test promptly instead of wedging the
/// test suite indefinitely.
///
/// # Arguments
/// - `name`: Path to the `.bf` fixture relative to `tests/sprint7`.
///
/// # Returns
/// The completed child [`Output`] (stdout, stderr, and exit status).
///
/// # Panics
/// Panics if spawning/waiting fails or if the process does not terminate within 15 seconds.
/// On timeout, the child process is killed and reaped before panicking so no worker leaks.
fn bounded_run(name: &str) -> Output {
    let mut child = command()
        .args(["run", name])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    // Poll with a short sleep so timeout handling can kill and reap a wedged process.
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

/// Verifies `hasher.bf` runtime output and Perceus publication/reply IR lowering.
///
/// Executes the `hasher.bf` fixture (which sends a `Bytes` payload over `worker.ask` and
/// shuts down via `#Stop` + `join`) and asserts expected summary output. It then compares
/// Perceus IR dumps across passes:
/// - `pre-rc`: confirms no `mark_shared ` instructions exist before transfer lowering.
/// - `post-fbip` (`--json`): checks that each function's textual `mark_shared ` count
///   matches `stats.mark_shared_count`, at least 3 publication barriers were emitted in
///   total, and request/reply lowering includes `reply_new` and `Reply[u64]`.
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
    // Publication barriers are inserted after initial RC setup, never in the pre-RC dump.
    let pre = run(&["dump", "perceus", "--pass=pre-rc", "hasher.bf"]);
    assert!(!pre.contains("mark_shared "));
    let post = run(&["dump", "perceus", "--pass=post-fbip", "--json", "hasher.bf"]);
    let json: serde_json::Value = serde_json::from_str(&post).unwrap();
    let mut count = 0;
    for f in json["functions"].as_array().unwrap() {
        let ir = f["ir"].as_str().unwrap();
        let marks = ir.matches("mark_shared ").count();
        // Keep serialized IR stats consistent with the emitted instruction text.
        assert_eq!(f["stats"]["mark_shared_count"], marks);
        count += marks;
    }
    assert!(count >= 3 && post.contains("reply_new") && post.contains("Reply[u64]"));
}

/// Verifies that invalid worker self-synchronization and double joins trap cleanly.
///
/// Runs `self_join.bf` (`DeadlockError`), `self_ask.bf` (`DeadlockError`), and
/// `double_join.bf` (`AlreadyJoinedError`) via [`bounded_run`], asserting exit code `101`
/// and the expected error name on stderr.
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

/// Runs the `tests/sprint7` suite with leak checking enabled and verifies all tests pass.
///
/// Asserts that `bf test . --check-leaks --json` reports zero failures and at least 26
/// passing tests covering mailbox lifetimes and contention.
#[test]
fn mailbox_lifetimes_and_contention() {
    let out = run(&["test", ".", "--check-leaks", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["failed"], 0);
    assert!(json["passed"].as_u64().unwrap() >= 26);
}

/// Verifies that invalid concurrent programs are rejected with the expected diagnostics.
///
/// Writes each negative snippet to a PID-scoped temporary file and runs `bf dump hir` to
/// exercise front-end checking without running codegen or execution. Asserts every case
/// exits non-zero, reports its expected diagnostic code, and does not panic the compiler.
/// Covered categories include:
/// - `E_INBOX_ESCAPE` (returning, capturing, sending, or wrapping a worker's `Inbox`)
/// - `E_EFFECT_IN_PURE_FN` and `E_EFFECT_CEILING`
/// - `E_NO_MAILBOX`
/// - `E_TYPE_MISMATCH`, `E_TYPE_ARITY`, and `E_ARITY_MISMATCH`
/// - `E_SPAWN_CAP`
/// - `E_MUT_CLOSURE_CAPTURE`
/// - `E_WEAK_TARGET` (`Weak[Reply[...]]` and `Weak[Inbox[...]]`)
#[test]
fn reject_invalid_programs() {
    // Include the process ID so concurrent test processes cannot collide on the temp file.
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
        // `dump hir` stops right after front-end validation, avoiding unnecessary codegen.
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
