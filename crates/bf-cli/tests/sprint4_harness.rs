//! Sprint 4 automated integration, leak-check, module encapsulation, and Perceus IR dump harness.
//!
//! This integration test suite exercises the compiled `bf` CLI binary against the Sprint 4
//! fixtures in `tests/sprint4` and isolated temporary multi-module projects. It verifies:
//! - End-to-end execution of the Sprint 4 test suite with `--check-leaks --json`, confirming
//!   balanced reference-counting statistics and that dependency-module `test_*` functions are
//!   never discovered or run as root tests.
//! - Perceus IR emission and pass verification (`pre-rc`, `post-borrow`, `post-rc`, `post-fbip`)
//!   for immortal `.rodata` constants, repeat/sliced array lowering, and closure invocation.
//! - Cross-module visibility, `pub use` opacity preservation, import diagnostics, and shadowing
//!   warnings reported by `bf dump hir`.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Returns the path to the `bf` CLI binary compiled by Cargo for this integration test crate.
fn bf_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bf"))
}

/// Resolves the repository workspace root directory.
///
/// Cargo sets `CARGO_MANIFEST_DIR` to `crates/bf-cli`, so walking up two parent directories
/// yields the workspace root where relative fixture paths like `tests/sprint4` live.
///
/// # Panics
///
/// Panics if `CARGO_MANIFEST_DIR` does not have at least two parent directories.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Executes the `bf` CLI binary with the given arguments from [`workspace_root`].
///
/// # Arguments
///
/// * `args` - Command-line arguments forwarded verbatim to `bf`.
///
/// # Returns
///
/// The captured process [`Output`], including exit status, stdout, and stderr.
///
/// # Panics
///
/// Panics if the `bf` executable fails to spawn.
fn run_bf(args: &[&str]) -> Output {
    Command::new(bf_bin())
        .args(args)
        .current_dir(workspace_root())
        .output()
        .expect("failed to execute `bf` binary")
}

/// Verifies that the Sprint 4 `.bf` test suite passes with zero reference-counting leaks.
///
/// Runs `bf test tests/sprint4 --check-leaks --json` and enforces that:
/// - The command exits successfully and emits valid JSON matching the expected summary schema.
/// - At least 12 tests execute and every test passes (`failed == 0`, `passed == total`).
/// - Dependency module test functions (specifically `test_dep_module_should_not_run`) are
///   excluded from root test execution.
/// - Every test finishes with both `live_bytes == 0` and `allocs == frees`.
#[test]
fn sprint4_bf_test_suite_check_leaks() {
    let out = run_bf(&["test", "tests/sprint4", "--check-leaks", "--json"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "`bf test tests/sprint4 --check-leaks --json` failed!\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let json: Value = serde_json::from_str(&stdout).expect("valid JSON test report");
    let passed = json["passed"].as_u64().unwrap();
    let failed = json["failed"].as_u64().unwrap();
    let total = json["total"].as_u64().unwrap();
    assert_eq!(failed, 0, "expected 0 failed tests, got:\n{stdout}");
    assert!(
        passed >= 12 && passed == total,
        "expected >= 12 passing Sprint 4 tests, got {passed}/{total}:\n{stdout}"
    );

    let tests = json["tests"].as_array().unwrap();
    for t in tests {
        let name = t["name"].as_str().unwrap();
        assert_ne!(
            name, "test_dep_module_should_not_run",
            "dependency module test_* must never be executed as a root test"
        );
        let rc = &t["rc_stats"];
        // Assert both zero live bytes and balanced alloc/free counts to catch retained allocations
        // as well as mismatched RC bookkeeping.
        assert_eq!(
            rc["live_bytes"].as_u64().unwrap(),
            0,
            "test `{name}` leaked memory: {rc}"
        );
        assert_eq!(
            rc["allocs"].as_u64().unwrap(),
            rc["frees"].as_u64().unwrap(),
            "test `{name}` has mismatched allocs/frees: {rc}"
        );
    }
}

/// Verifies Perceus IR lowering and pass verification for Sprint 4 language features.
///
/// Invokes `bf dump perceus` on representative Sprint 4 test fixtures to confirm:
/// 1. All passes (`pre-rc`, `post-borrow`, `post-rc`, `post-fbip`) succeed on
///    `const_generics_and_rodata_test.bf` and `post-fbip` emits `const.rodata` for immortal
///    `.rodata` constants.
/// 2. `large_arrays_and_cow_test.bf` lowers repeat array literals and rest-pattern slicing to
///    `make_array_repeat` and `array_slice`.
/// 3. `closures_and_iterators_test.bf` lowers closures to `make_closure`, `call_indirect`, and
///    `fn_value`.
#[test]
fn sprint4_perceus_dump_emits_closures_const_data_and_boxed_arrays() {
    // 1. Verify `.rodata` `const_data` emission and all Perceus passes verify cleanly.
    for pass in ["pre-rc", "post-borrow", "post-rc", "post-fbip"] {
        let out = run_bf(&[
            "dump",
            "perceus",
            "tests/sprint4/const_generics_and_rodata_test.bf",
            &format!("--pass={pass}"),
            "--fn=test_rodata_consts_zero_allocs_and_cow",
        ]);
        assert!(
            out.status.success(),
            "bf dump perceus --pass={pass} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        if pass == "post-fbip" {
            let ir = String::from_utf8_lossy(&out.stdout);
            assert!(
                ir.contains("const.rodata"),
                "expected `const.rodata` instruction for immortal .rodata const:\n{ir}"
            );
        }
    }

    // 2. Verify repeat array literal & rest-pattern array slicing in Perceus IR.
    let out_arr = run_bf(&[
        "dump",
        "perceus",
        "tests/sprint4/large_arrays_and_cow_test.bf",
        "--pass=post-fbip",
        "--fn=test_nested_mixed_places_and_slicing",
    ]);
    assert!(
        out_arr.status.success(),
        "bf dump perceus on arrays test failed:\n{}",
        String::from_utf8_lossy(&out_arr.stderr)
    );
    let ir_arr = String::from_utf8_lossy(&out_arr.stdout);
    assert!(
        ir_arr.contains("make_array_repeat") && ir_arr.contains("array_slice"),
        "expected make_array_repeat and array_slice in IR:\n{ir_arr}"
    );

    // 3. Verify closure creation & indirect calls in Perceus IR.
    let out = run_bf(&[
        "dump",
        "perceus",
        "tests/sprint4/closures_and_iterators_test.bf",
        "--pass=post-fbip",
        "--fn=test_closures_captures_cow_and_nesting",
    ]);
    assert!(
        out.status.success(),
        "bf dump perceus on closures test failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ir = String::from_utf8_lossy(&out.stdout);
    assert!(
        ir.contains("make_closure") && ir.contains("call_indirect") && ir.contains("fn_value"),
        "expected make_closure, call_indirect, and fn_value in IR:\n{ir}"
    );
}

/// Verifies cross-module import diagnostics, opaque re-export encapsulation, and shadow warnings.
///
/// Builds a self-contained temporary project (`lib_a.bf`, `lib_b.bf`, `reexp.bf`) under the OS
/// temp directory and runs `bf dump hir` on five entry files to check:
/// - `E_PRIVATE_ITEM` when importing a non-`pub` function.
/// - `E_UNKNOWN_IMPORT` when importing a nonexistent item.
/// - `E_IMPORT_COLLISION` when two modules import the same bare symbol name.
/// - `E_OPAQUE_ACCESS` when accessing fields of an opaque type re-exported via `pub use`.
/// - `W_SHADOW_IMPORT` emitted as a warning (exit code 0) when a local binding shadows an
///   imported module alias.
#[test]
fn sprint4_cross_module_errors_opaque_pub_use_and_shadow_import_warning() {
    // Namespace the temp project by PID and clear any leftover directory from an aborted prior run.
    let tmp_root = std::env::temp_dir().join(format!("bf_s4_mod_err_{}", std::process::id()));
    let src_dir = tmp_root.join("src");
    let _ = fs::remove_dir_all(&tmp_root);
    fs::create_dir_all(&src_dir).unwrap();

    fs::write(
        src_dir.join("lib_a.bf"),
        r#"
fn secret() -> Int { 1 }
pub fn collide(x: Int) -> Int { x + 1 }
pub opaque type Vault = { code: Int }
pub fn Vault.new(c: Int) -> Vault { Vault { code: c } }
"#,
    )
    .unwrap();

    fs::write(
        src_dir.join("lib_b.bf"),
        r#"
pub fn collide(x: Int) -> Int { x + 2 }
"#,
    )
    .unwrap();

    fs::write(
        src_dir.join("reexp.bf"),
        r#"
pub use lib_a::Vault
"#,
    )
    .unwrap();

    // Case 1: `E_PRIVATE_ITEM`
    let f_priv = src_dir.join("bad_priv.bf");
    fs::write(&f_priv, "use lib_a::secret\nfn main() -> Int { secret() }\n").unwrap();
    let out_priv = run_bf(&["dump", "hir", f_priv.to_str().unwrap()]);
    assert!(!out_priv.status.success());
    assert!(
        String::from_utf8_lossy(&out_priv.stderr).contains("E_PRIVATE_ITEM"),
        "expected E_PRIVATE_ITEM, got:\n{}",
        String::from_utf8_lossy(&out_priv.stderr)
    );

    // Case 2: `E_UNKNOWN_IMPORT`
    let f_unk = src_dir.join("bad_unk.bf");
    fs::write(&f_unk, "use lib_a::does_not_exist\nfn main() -> Int { 0 }\n").unwrap();
    let out_unk = run_bf(&["dump", "hir", f_unk.to_str().unwrap()]);
    assert!(!out_unk.status.success());
    assert!(
        String::from_utf8_lossy(&out_unk.stderr).contains("E_UNKNOWN_IMPORT"),
        "expected E_UNKNOWN_IMPORT, got:\n{}",
        String::from_utf8_lossy(&out_unk.stderr)
    );

    // Case 3: `E_IMPORT_COLLISION`
    let f_col = src_dir.join("bad_col.bf");
    fs::write(
        &f_col,
        "use lib_a::collide\nuse lib_b::collide\nfn main() -> Int { collide(1) }\n",
    )
    .unwrap();
    let out_col = run_bf(&["dump", "hir", f_col.to_str().unwrap()]);
    assert!(!out_col.status.success());
    assert!(
        String::from_utf8_lossy(&out_col.stderr).contains("E_IMPORT_COLLISION"),
        "expected E_IMPORT_COLLISION, got:\n{}",
        String::from_utf8_lossy(&out_col.stderr)
    );

    // Case 4: `E_OPAQUE_ACCESS` preserved through `pub use` re-export
    let f_opaq = src_dir.join("bad_opaq.bf");
    fs::write(
        &f_opaq,
        "use reexp::Vault\nfn main() -> Int { let v = Vault.new(7); v.code }\n",
    )
    .unwrap();
    let out_opaq = run_bf(&["dump", "hir", f_opaq.to_str().unwrap()]);
    assert!(!out_opaq.status.success());
    assert!(
        String::from_utf8_lossy(&out_opaq.stderr).contains("E_OPAQUE_ACCESS"),
        "expected E_OPAQUE_ACCESS, got:\n{}",
        String::from_utf8_lossy(&out_opaq.stderr)
    );

    // Case 5: `W_SHADOW_IMPORT` warning when local binding shadows imported module alias
    let f_warn = src_dir.join("warn_shadow.bf");
    fs::write(
        &f_warn,
        "use lib_a\nfn main() -> Int { let lib_a = 42; lib_a }\n",
    )
    .unwrap();
    let out_warn = run_bf(&["dump", "hir", f_warn.to_str().unwrap()]);
    assert!(
        out_warn.status.success(),
        "W_SHADOW_IMPORT must be a warning, not an error:\n{}",
        String::from_utf8_lossy(&out_warn.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out_warn.stderr).contains("W_SHADOW_IMPORT"),
        "expected W_SHADOW_IMPORT warning, got:\n{}",
        String::from_utf8_lossy(&out_warn.stderr)
    );

    let _ = fs::remove_dir_all(&tmp_root);
}
