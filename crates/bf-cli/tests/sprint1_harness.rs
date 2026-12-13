//! Sprint 1 Automated Test Harnesses:
//! 1. `// @error` compile-fail directive runner (`tests/compile_fail/*.bf`).
//! 2. Golden `.perceus` & `.clif` IR snapshot runner (`tests/golden/*.bf`).
//! 3. `bf dump` (`ast`, `hir`, `perceus`, `clif`, `--fn`, `--pass`, `--json`) & `--emit` tests.
//! 4. End-to-end Cranelift JIT execution, trap exit-code (`101`), and SSA stress tests (`tests/run/*.bf`).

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

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// Parses `// @error <expected>` directives from a compile-fail `.bf` file.
fn parse_error_directives(src: &str) -> Vec<String> {
    src.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix("// @error")
                .map(|rest| rest.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .collect()
}

#[test]
fn compile_fail_directive_suite() {
    let dir = workspace_root().join("tests").join("compile_fail");
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("tests/compile_fail directory must exist")
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.extension().and_then(|x| x.to_str()) == Some("bf")).then_some(p)
        })
        .collect();
    entries.sort();
    assert!(!entries.is_empty(), "expected compile_fail .bf fixtures");

    for path in entries {
        let src = fs::read_to_string(&path).unwrap();
        let expected = parse_error_directives(&src);
        assert!(
            !expected.is_empty(),
            "compile_fail test `{}` must contain at least one `// @error <CODE>` directive",
            path.display()
        );

        let out = run_bf(&["dump", "perceus", path.to_str().unwrap()]);
        assert!(
            !out.status.success(),
            "expected compile failure for `{}`, but compilation succeeded!\nstdout:\n{}",
            path.display(),
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        for directive in &expected {
            assert!(
                stderr.contains(directive),
                "compile_fail `{}` did not emit expected `{directive}`.\nActual stderr:\n{stderr}",
                path.display()
            );
        }
    }
}

#[test]
fn golden_ir_snapshots() {
    let dir = workspace_root().join("tests").join("golden");
    let update = std::env::var("UPDATE_GOLDENS").is_ok_and(|v| v == "1");

    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("tests/golden directory must exist")
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.extension().and_then(|x| x.to_str()) == Some("bf")).then_some(p)
        })
        .collect();
    entries.sort();
    assert!(!entries.is_empty(), "expected golden .bf fixtures");

    for bf_path in entries {
        // 1. Golden Perceus SSA IR snapshot (`.perceus`)
        let perceus_out = run_bf(&["dump", "perceus", bf_path.to_str().unwrap()]);
        assert!(
            perceus_out.status.success(),
            "bf dump perceus failed for `{}`:\n{}",
            bf_path.display(),
            String::from_utf8_lossy(&perceus_out.stderr)
        );
        let actual_perceus = normalize_newlines(&String::from_utf8(perceus_out.stdout).unwrap());
        let perceus_golden = bf_path.with_extension("perceus");
        if update {
            fs::write(&perceus_golden, &actual_perceus).unwrap();
        } else {
            let expected = normalize_newlines(
                &fs::read_to_string(&perceus_golden).unwrap_or_else(|_| {
                    panic!(
                        "missing golden snapshot `{}` (run with UPDATE_GOLDENS=1 to generate)",
                        perceus_golden.display()
                    )
                }),
            );
            assert_eq!(
                actual_perceus, expected,
                "Perceus IR golden mismatch for `{}`",
                bf_path.display()
            );
        }

        // 2. Golden Cranelift CLIF snapshot (`.clif`, pre-opt for target-independent determinism)
        let clif_out = run_bf(&[
            "dump",
            "clif",
            "--pass",
            "pre-opt",
            bf_path.to_str().unwrap(),
        ]);
        assert!(
            clif_out.status.success(),
            "bf dump clif failed for `{}`:\n{}",
            bf_path.display(),
            String::from_utf8_lossy(&clif_out.stderr)
        );
        let actual_clif = normalize_newlines(&String::from_utf8(clif_out.stdout).unwrap());
        let clif_golden = bf_path.with_extension("clif");
        if update {
            fs::write(&clif_golden, &actual_clif).unwrap();
        } else {
            let expected = normalize_newlines(
                &fs::read_to_string(&clif_golden).unwrap_or_else(|_| {
                    panic!(
                        "missing golden snapshot `{}` (run with UPDATE_GOLDENS=1 to generate)",
                        clif_golden.display()
                    )
                }),
            );
            assert_eq!(
                actual_clif, expected,
                "CLIF IR golden mismatch for `{}`",
                bf_path.display()
            );
        }
    }
}

#[test]
fn bf_dump_flags_and_json_output() {
    let sample = workspace_root()
        .join("tests")
        .join("golden")
        .join("fib_and_loop.bf");
    let sample_str = sample.to_str().unwrap();

    // `bf dump ast` & `bf dump hir` with `--fn` glob filter
    let ast_out = run_bf(&["dump", "ast", "--fn", "fib*", sample_str]);
    assert!(ast_out.status.success());
    let ast_txt = String::from_utf8(ast_out.stdout).unwrap();
    assert!(ast_txt.contains("fn fib("));
    assert!(!ast_txt.contains("fn sum_to("));

    let hir_out = run_bf(&["dump", "hir", "--fn", "sum_*", sample_str]);
    assert!(hir_out.status.success());
    let hir_txt = String::from_utf8(hir_out.stdout).unwrap();
    assert!(hir_txt.contains("fn sum_to("));
    assert!(!hir_txt.contains("fn fib("));

    // `bf dump perceus --json --fn fib`
    let p_json = run_bf(&["dump", "perceus", "--json", "--fn", "fib", sample_str]);
    assert!(p_json.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&p_json.stdout).unwrap();
    assert_eq!(parsed["stage"], "perceus");
    assert_eq!(parsed["functions"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["functions"][0]["name"], "fib");
    assert!(parsed["functions"][0]["stats"]["block_count"].as_u64().unwrap() >= 3);

    // `bf dump clif --pass=post-opt --json --fn fib`
    let c_json = run_bf(&[
        "dump",
        "clif",
        "--pass=post-opt",
        "--json",
        "--fn",
        "fib",
        sample_str,
    ]);
    assert!(c_json.status.success());
    let parsed_c: serde_json::Value = serde_json::from_slice(&c_json.stdout).unwrap();
    assert_eq!(parsed_c["stage"], "clif");
    assert_eq!(parsed_c["pass"], "post-opt");
    assert!(parsed_c["functions"][0]["clif_inst_count"].as_u64().unwrap() > 0);
}

#[test]
fn jit_core_vertical_slice_execution() {
    let path = workspace_root()
        .join("tests")
        .join("run")
        .join("core_vertical_slice.bf");
    let out = run_bf(&["run", path.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "core_vertical_slice.bf failed (code {:?}):\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = normalize_newlines(&String::from_utf8(out.stdout).unwrap());
    let expected = "\
10
0
144
28
25
77
42
42
true
59900
-128
2
255
99
42
-999
1234567890123456789012345
15
255
85
32
8
\u{2764}
L1
L2
L3
6
";
    assert_eq!(stdout, expected);
}

#[test]
fn jit_stress_ssa_control_flow() {
    let path = workspace_root()
        .join("tests")
        .join("run")
        .join("stress_ssa_control_flow.bf");
    let out = run_bf(&["run", path.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "stress_ssa_control_flow.bf failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = normalize_newlines(&String::from_utf8(out.stdout).unwrap());
    // ackermann(3, 4) = 125
    // nested_mut_matrix(4, 5): for r in 0..4, c in {0,1,3,4}: sum(r*10 + c + 1)
    //   c sums: (1+2+4+5)=12 per row -> 4*12 = 48; r sums: 4*(0+10+20+30) = 240 -> total = 288
    let expected = "125\n288\n100\n200\n300\n70\n";
    assert_eq!(stdout, expected);
}

#[test]
fn jit_exit_codes_and_traps() {
    let run_dir = workspace_root().join("tests").join("run");

    // main() -> i32 returning 42
    let out = run_bf(&["run", run_dir.join("exit_code_i32.bf").to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(42));

    // io.eprintln + io.exit(17)
    let out = run_bf(&["run", run_dir.join("exit_code_io_exit.bf").to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(17));
    assert_eq!(
        normalize_newlines(&String::from_utf8_lossy(&out.stderr)),
        "error line\n"
    );

    // Every trap/panic must exit with standard code 101 (RUNTIME.md §7.3).
    let traps = [
        ("trap_overflow_add.bf", "overflow"),
        ("trap_overflow_mul_i8.bf", "overflow"),
        ("trap_overflow_i128.bf", "overflow"),
        ("trap_div_zero.bf", "division"),
        ("trap_div_min_neg1.bf", "overflow"),
        ("trap_neg_min.bf", "overflow"),
        ("trap_invalid_exit_code.bf", "InvalidExitCode"),
        ("trap_panic.bf", "intentional fail-fast panic"),
    ];
    for (file, expected_msg) in traps {
        let out = run_bf(&["run", run_dir.join(file).to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(101),
            "expected exit 101 for `{file}`, got {:?}\nstderr:\n{stderr}",
            out.status.code()
        );
        assert!(
            stderr.contains(expected_msg),
            "expected stderr of `{file}` to contain `{expected_msg}`, got:\n{stderr}"
        );
    }

    // `--no-checked-overflow` allows wrapping arithmetic without trapping.
    let wrap_out = run_bf(&[
        "run",
        "--no-checked-overflow",
        run_dir.join("trap_overflow_mul_i8.bf").to_str().unwrap(),
    ]);
    // 100i8.wrapping_mul(2) = -56i8 -> invalid exit code (-56) -> 101 InvalidExitCode (not overflow!)
    let wrap_err = String::from_utf8_lossy(&wrap_out.stderr);
    assert_eq!(wrap_out.status.code(), Some(101));
    assert!(wrap_err.contains("InvalidExitCode"));
}

#[test]
fn jit_run_with_emit_flag() {
    let tmp = std::env::temp_dir().join("bf_sprint1_emit_test");
    let _ = fs::create_dir_all(&tmp);
    let src = tmp.join("emit_demo.bf");
    fs::write(&src, "effect fn main() { io.println(2 + 2) }\n").unwrap();

    let out = Command::new(bf_bin())
        .args(["run", "--emit=perceus,clif", src.to_str().unwrap()])
        .current_dir(&tmp)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(normalize_newlines(&String::from_utf8_lossy(&out.stdout)), "4\n");
    assert!(tmp.join("emit_demo.perceus").exists());
    assert!(tmp.join("emit_demo.clif").exists());

    let _ = fs::remove_dir_all(&tmp);
}
