//! End-to-end FFI, ABI, and native codegen integration tests for the `bf` CLI.
//!
//! Tests execute compiled artifacts and `bf` commands in separate host
//! processes so an incorrect calling convention, crash, or unwinding panic
//! cannot masquerade as a passing test. Coverage spans Rust bridges (including
//! external crates and per-package isolation), C ABI imports and staticlib
//! exports, `repr(C)` layout validation and diagnostics, leak-checked nested
//! inline arrays, and native integer overflow behavior.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Returns the root directory containing the Sprint 9 test fixtures.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint9")
}

/// Constructs a `bf` CLI command targeting `path` with offline mode enabled.
///
/// # Arguments
/// * `cmd` - Subcommand to invoke (e.g., `"run"`, `"build"`, `"test"`, `"pack"`, `"lock"`).
/// * `path` - Source file, bundle directory, or `.bfz` archive passed to the subcommand.
///
/// # Returns
/// A configured [`Command`] ready for additional arguments and execution.
fn bf(cmd: &str, path: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_bf"));
    // Force offline Cargo resolution so bridge builds stay deterministic in tests.
    c.env("CARGO_NET_OFFLINE", "true").arg(cmd).arg(path);
    c
}

/// Executes `c`, asserts its exit status matches `code`, and returns normalized stdout.
///
/// # Arguments
/// * `c` - Command to execute.
/// * `code` - Expected process exit code.
///
/// # Returns
/// UTF-8 stdout with `\r\n` line endings normalized to `\n` for cross-platform assertions.
///
/// # Panics
/// Panics if spawning fails, the exit code differs from `code` (including stderr in the
/// failure message), or stdout is not valid UTF-8.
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

/// Returns the path to a platform-named `app` executable inside `dir`.
fn exe(dir: &Path) -> PathBuf {
    dir.join(format!("app{}", std::env::consts::EXE_SUFFIX))
}

/// Exercises the full Rust bridge workflow across interpretation, testing, packaging,
/// and release compilation.
///
/// Using the `tests/sprint9/bridge` fixture (which calls both a local `ffi/bridge.rs`
/// module and the `unicode-ident` crate), verifies:
/// - Marshaling of `Str`, `Bytes`, `Result`-like variants, `Option`, `Char`, and `Bool`.
/// - Propagation of a bridge panic as exit code `101` under both `bf run` and native execution.
/// - Leak-checked test execution via `bf test --locked --check-leaks`.
/// - Packing to a `.bfz` archive and building a stripped release binary that also emits
///   non-empty `.obj` and `.clif` (Cranelift IR) artifacts.
#[test]
fn rust_bridge() {
    let d = tempfile::tempdir().unwrap();
    let p = fixtures().join("bridge");
    let expected = "Hello world\n[99, 98, 97]\n#Ok(HELLO)\n#Err(empty)\n42\n7\ntrue\n";
    assert_eq!(run(bf("run", &p).arg("--locked"), 0), expected);
    // Exit code 101 confirms the Rust panic aborts/exits as expected instead of corrupting state.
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
    // Verify auxiliary codegen outputs were written alongside the linked executable.
    for ext in ["obj", "clif"] {
        assert!(out.with_extension(ext).metadata().unwrap().len() > 0)
    }
    assert_eq!(run(&mut Command::new(&out), 0), expected);
    run(Command::new(out).arg("panic"), 101);
}

/// Verifies importing C ABI functions from an externally compiled static library.
///
/// Compiles `tests/sprint9/provider.rs` as a `staticlib` and links it into a temporary
/// bundle alongside `imports.bf`. Confirms identical output between `bf run --locked` and
/// a natively compiled binary for by-value and mutable `repr(C)` structs (`Point`, `Matrix`),
/// boolean normalization, and nullable/non-null opaque `RawPtr` handles.
#[test]
fn c_imports() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    for dir in ["src", "ffi"] {
        fs::create_dir(p.join(dir)).unwrap()
    }
    fs::copy(fixtures().join("imports.bf"), p.join("src/main.bf")).unwrap();
    // Match platform linker naming conventions for static archives.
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

/// Verifies exporting `extern "C"` functions from `bf` as a static library consumed by Rust.
///
/// Builds `tests/sprint9/exports.bf` with `--staticlib`, links it into `tests/sprint9/host.rs`
/// via `rustc`, and runs the host executable to validate `bf_rt_init`, `repr(C)` struct
/// passing/mutation/return (`Point`, `Matrix`), and `Bool` ABI normalization.
#[test]
fn rust_host() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    // Match platform linker naming conventions for `-l static=geometry` in host.rs.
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

/// Ensures invalid `repr(C)` and foreign-function declarations produce expected compiler
/// diagnostics rather than succeeding or panicking.
///
/// Covers non-FFI-safe field types and recursion (`E_REPR_C`), disallowed parameter/return
/// types in `extern "C"` (`E_FFI_TYPE`), invalid `ref` parameters on non-foreign functions
/// (`E_FFI_REF`), and calling an `effect fn` foreign import from a pure function
/// (`E_EFFECT_IN_PURE_FN`).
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
        // Guard against compiler ICEs masquerading as a matching error substring.
        assert!(
            !out.status.success() && msg.contains(expected) && !msg.contains("panicked"),
            "{source}: {msg}"
        );
    }
}

/// Runs `tests/sprint9/layout_test.bf` under `--check-leaks` to validate memory safety
/// and field alignment of nested inline `repr(C)` struct arrays.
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

/// Verifies release-mode `u8` arithmetic wraps by default and traps when
/// `--checked-overflow` is enabled.
///
/// Confirms `255u8 + 1` prints `0` with default release flags and exits with status `101`
/// when compiled with `--checked-overflow`.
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
    // Checked overflow traps with the runtime panic exit code (101).
    run(&mut Command::new(&out), 101);
}

/// Verifies that dependency packages with identically named Rust bridges are isolated and
/// protected by lockfile integrity checks.
///
/// Creates two path dependencies (`ex/left` and `ex/right`) that each define a
/// `value() -> i64` function in `ffi/bridge.rs` returning distinct constants (`17` and `42`).
/// Confirms both `bf run --locked` and the native binary resolve each package's bridge without
/// symbol collisions, and that modifying `left/ffi/bridge.rs` causes `bf build --locked` to
/// fail.
#[test]
fn isolated_bridges() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    fs::create_dir(p.join("src")).unwrap();
    fs::write(p.join("bundle.json"),serde_json::json!({"schema_version":1,"name":"ex/root","version":"1.0.0","kind":"app","main":"src/main.bf","dependencies":{"ex/left":{"source":{"path":"left"}},"ex/right":{"source":{"path":"right"}}}}).to_string()).unwrap();
    fs::write(p.join("src/main.bf"),"use left::first\nuse right::second\neffect fn main(){io.println(first())\n io.println(second())}").unwrap();
    // Both dependencies intentionally export the same foreign symbol name (`value`) from
    // `"bridge"` to catch namespace or linker symbol collisions between packages.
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
    // Tampering with a locked bridge source must be rejected by `--locked`.
    fs::write(p.join("left/ffi/bridge.rs"), "pub fn value()->i64{0}").unwrap();
    run(bf("build", p).arg("--locked"), 1);
}
