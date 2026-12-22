//! End-to-end verification harness for the Blowfish standard library (`stdlib/*.bf`),
//! compile-time reflection (`std::meta`), structural JSON codecs (`std::json`), and
//! CLI tooling around stdlib resolution and auditing.
//!
//! Each test invokes the compiled `bf` binary as a subprocess—either against the
//! repository's `tests/stdlib` suite or against isolated temporary source files and
//! bundles—to verify runtime semantics, reference-counting leak freedom, HIR
//! specialization output, static diagnostics (`E_PRIVATE_ITEM`, `E_META`), and
//! capability audit reports.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Returns the path to the compiled `bf` CLI binary built by Cargo for this test crate.
fn bf_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bf"))
}

/// Resolves the repository workspace root from `crates/bf-cli`.
///
/// Running `bf` from the workspace root keeps relative test paths such as
/// `tests/stdlib` independent of the caller's working directory.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Executes the `bf` CLI with `args` using [`workspace_root`] as the working directory.
///
/// Captures both stdout and stderr in the returned [`Output`] without asserting exit status
/// so callers can test both successful runs and expected compiler/runtime diagnostics.
///
/// # Panics
///
/// Panics if the `bf` binary cannot be spawned.
fn run_bf(args: &[&str]) -> Output {
    Command::new(bf_bin())
        .args(args)
        .current_dir(workspace_root())
        .output()
        .expect("failed to execute `bf` binary")
}

/// Runs the repository's Blowfish-written stdlib test suite with leak checking enabled.
///
/// Asserts that `bf test tests/stdlib --check-leaks --json` exits cleanly, executes at
/// least the baseline core and JSON tests, reports zero failures, and finishes every test
/// case with balanced reference-counted allocations and zero live bytes.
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

/// Verifies that internal `std::__os` primitives cannot be imported or called by user code.
///
/// Both `use std::__os` and a qualified `std::__os::time_now()` call from a temporary
/// source file outside the stdlib must fail with `E_PRIVATE_ITEM`.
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

/// Verifies that the `BF_STDLIB_DIR` environment variable overrides `std::*` resolution.
///
/// Places a synthetic `math.bf` module in a temporary directory, runs `bf` directly with
/// `BF_STDLIB_DIR` pointing at it (avoiding [`run_bf`]'s workspace working directory),
/// and confirms the program prints the overridden module's return value.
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

/// Verifies that structural `std::json` derivation is opt-in and enforces type opacity.
///
/// First dumps HIR for a program that only calls `json.parse("null")` to confirm unused
/// encode/decode helpers are never materialized. Then checks that reflection and JSON
/// codec calls on primitives, `opaque type` wrappers, and function values fail with
/// `E_META` diagnostics anchored at `main.bf`.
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
    // Parsing requires numeric decoding helpers, while structural codec helpers stay unemitted.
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
            "E_META",
        ),
        (
            "use std::json\nopaque type Secret = Int\nfn main() { let _ = json.decode[Secret](\"1\") }",
            "E_META",
        ),
        (
            "use std::json\nfn main() { let _ = json.encode(fn(x: Int) { x }) }",
            "E_META",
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

/// Verifies that `meta.dispatch` specializes only the matching generic visitor in HIR.
///
/// Calls `choose(false)` with distinct `bool` and `i64` visitors and checks that the
/// emitted HIR retains the `Bool`-specialized `yes` function while completely dropping
/// both the `dispatch` call and the unreachable `no` branch.
#[test]
fn reflection_specializes_only_the_selected_generic_visitor() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("main.bf");
    fs::write(
        &file,
        r#"use std::meta as m
fn yes[T](x: T) -> Str { "chosen" }
fn no[T](x: T) -> Str { "unreachable" }
fn choose[T](x: T) -> Str {
    m.dispatch[T](x, { bool: yes, i64: no })
}
fn main() { let _ = choose(false) }
"#,
    )
    .unwrap();
    let out = run_bf(&["dump", "hir", file.to_str().unwrap(), "--strip-docs"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hir = String::from_utf8_lossy(&out.stdout);
    assert!(hir.contains("fn yes(") && hir.contains("Bool"), "{hir}");
    assert!(
        !hir.contains("unreachable") && !hir.contains("dispatch"),
        "{hir}"
    );
}

/// Verifies that flat record arity uses a separate budget from recursion depth limits.
///
/// A 512-field record succeeds under `meta.arity`, while a 1024-field record is rejected
/// with a `"type size limit"` diagnostic because total type nodes remain bounded.
#[test]
fn flat_records_have_a_separate_budget_from_recursion() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("arity.bf");
    for width in [512, 1024] {
        let fields = (0..width)
            .map(|i| format!("k{i}: Bool"))
            .collect::<Vec<_>>()
            .join(", ");
        fs::write(&file, format!("use std::{{meta, io}}\nalias Wide = {{ {fields} }}\nfn width[T]() -> usize {{ meta.arity[T]() }}\neffect fn main() {{ io.println(width[Wide]()) }}")).unwrap();
        let out = run_bf(&["run", file.to_str().unwrap()]);
        let err = String::from_utf8_lossy(&out.stderr);
        if width == 512 {
            assert!(out.status.success(), "{err}");
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "512");
        } else {
            // The product itself consumes one node in addition to its fields.
            assert!(
                !out.status.success() && err.contains("type size limit"),
                "{err}"
            );
        }
    }
}

/// Stress-tests wide-record reflection and JSON round-tripping across field orderings.
///
/// Constructs a 128-field record with fields specified in reverse declaration order
/// across 64 loop iterations, asserting equality after `json.try_encode`/`json.decode`
/// and confirming `meta.fold_fields` visits all 128 fields.
#[test]
fn wide_record_reflection_preserves_every_field() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("wide.bf");
    let fields = (0..128)
        .map(|i| format!("f{i:03}: Str"))
        .collect::<Vec<_>>()
        .join(", ");
    // Reverse field initialization order so canonical record ordering is exercised.
    let values = (0..128)
        .rev()
        .map(|i| format!("f{i:03}: \"v{i}-{{j}}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let source = r#"use std::{json, meta, testing}
alias Row = { FIELDS }
fn count[T](n: Int, key: Str, i: usize, v: T) -> Int { n + 1 }
effect fn main() {
    for j in 0..64 {
        let row: Row = { VALUES }
        let copy = json.decode[Row](json.try_encode(row)?)?
        testing.assert_eq(copy, row)?
        testing.assert_eq(meta.fold_fields[Int](copy, 0, count), 128)?
    }
    #Ok(())
}
"#
    .replace("FIELDS", &fields)
    .replace("VALUES", &values);
    fs::write(&file, source).unwrap();
    let out = run_bf(&["run", file.to_str().unwrap(), "--strip-docs"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Ensures invalid static reflection arguments and opaque-type accesses report `E_META`.
///
/// Exercises mismatched field types, missing or non-literal field names, primitive arity,
/// malformed `dispatch` tables, missing visitors, non-closed `try_map_fields` results,
/// invalid tuple construction, opaque type introspection, and bad visitor signatures,
/// verifying each emits the expected message without panicking the compiler.
#[test]
fn reflection_rejects_bad_static_inputs_and_opaque_access() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("bad.bf");
    for (decl, body, expected) in [
        ("", "meta.field[Bool]({x: 1}, \"x\")", "has type"),
        ("", "meta.field[Int]({x: 1}, \"y\")", "missing field"),
        ("", "meta.field[Int]({x: 1}, key)", "literal field"),
        ("", "meta.arity[Bool]()", "arity"),
        (
            "",
            "meta.dispatch[Bool, Int](true, { i64: missing })",
            "no reflection case",
        ),
        (
            "",
            "meta.dispatch[Bool, Int](true, { typo: missing })",
            "unknown reflection case",
        ),
        (
            "",
            "meta.dispatch[Bool, Int](true, { bool: a, bool: b })",
            "duplicate",
        ),
        (
            "",
            "meta.map_fields[Int]({ x: 1 }, missing)",
            "missing reflection visitor",
        ),
        (
            "",
            "meta.try_map_fields[Int]({ x: 1 }, missing)",
            "closed function result",
        ),
        ("", "meta.build_tuple[Int](1, missing)", "tuple"),
        (
            "opaque type Hidden = { x: Int }",
            "meta.field[Int](Hidden { x: 1 }, \"x\")",
            "transparent record",
        ),
        (
            "opaque type Hidden = Int",
            "meta.visit_inner[Int](Hidden(1), read)",
            "opaque",
        ),
        (
            "opaque type Hidden = { x: Int }",
            "meta.build_fields[Hidden](1, read)",
            "transparent record",
        ),
        (
            "fn bad(name: Str, i: usize, n: Int) -> Bool { true }",
            "meta.map_fields[Str]({x: 1}, bad)",
            "invalid signature",
        ),
    ] {
        fs::write(
            &file,
            format!("use std::meta\n{decl}\nfn main() {{ let key = \"x\"\nlet _ = {body} }}\n"),
        )
        .unwrap();
        let out = run_bf(&["run", file.to_str().unwrap()]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success()
                && err.contains("E_META")
                && err.contains(expected)
                && !err.contains("panicked"),
            "{body}: {err}"
        );
    }
}

/// Verifies that reflection visitors resolve and type-check in their defining module.
///
/// Even when the caller (`main.bf`) provides a compatible `encode_bool`, invoking
/// `wire.to_value` must fail with `E_META` pointing at the call site (`main.bf:3`) when
/// `wire.bf`'s own `encode_bool` is missing, mistyped, mutable, effectful, or returns an
/// incompatible variant type.
#[test]
fn reflection_visitors_are_checked_in_the_defining_module() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.bf");
    let module = dir.path().join("wire.bf");
    // A compatible helper in the caller must never satisfy a visitor's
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
        fs::write(&module, format!("use std::meta\nalias R[T] = [#Ok(T) | #WireError(Str)]\npub fn to_value[T](v: T) -> R[Str] {{ meta.dispatch[T](v, {{ bool: encode_bool }}) }}\n{helper}\n")).unwrap();
        let out = run_bf(&["run", main.to_str().unwrap()]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success()
                && err.contains("E_META")
                && err.contains("encode_bool")
                && err.contains("main.bf:3"),
            "{helper}: {err}"
        );
    }
}

/// Verifies that `bf audit` extracts network endpoints while redacting URL query strings.
///
/// Builds a synthetic app bundle exercising aliased and direct `std::http` methods plus
/// `std::net::connect_tls` across HTTP, HTTPS (case-insensitive), IPv6 literals, explicit
/// ports, and dynamic parameters. Asserts the JSON capability report lists normalized
/// `host:port` entries and `<dynamic>`, records only real ports (excluding non-port TLS
/// arguments like `5555`), and omits sensitive query data (`private`).
#[test]
fn http_audit_reports_endpoints_without_query_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    fs::create_dir(path.join("src")).unwrap();
    fs::write(path.join("bundle.json"), r#"{"schema_version":1,"name":"lab/http-test","kind":"app","version":"0.1.0","main":"src/main.bf"}"#).unwrap();
    fs::write(
        path.join("src/main.bf"),
        r#"use std::http as web
use std::http::{post}
use std::net
effect fn fetch(url: Str) { let _ = web.get(url) }
effect fn secure(addr: Str) { let _ = net.connect_tls(addr, 5555, b"") }
effect fn main() {
    let _ = net.connect_tls("tls.test:8443", 5555, b"")
    let _ = web.get("http://example.test/items?key=private")
    let _ = web.request("DELETE", "http://[::1]:8099/abc", web.headers(), Bytes.new())
    let _ = post("http://localhost:9000/x", "text/plain", b"x")
    let _ = web.get("HTTPS://secure.test/path?key=private")
    let _ = web.request_with_ca("GET", "https://[::1]:9443/", web.headers(), Bytes.new(), b"pem")
    let _ = web.head("http://head.test/")
    let _ = web.options("http://options.test/")
    let _ = web.put("http://put.test/", "text/plain", b"x")
    let _ = web.patch("http://patch.test/", "text/plain", b"y")
    let _ = web.delete("http://delete.test/")
}
"#,
    )
    .unwrap();
    let out = run_bf(&["audit", path.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let net = &report["bundles"]["lab/http-test@0.1.0"]["capabilities"]["net"];
    for target in [
        "<dynamic>",
        "example.test:80",
        "[::1]:8099",
        "localhost:9000",
        "secure.test:443",
        "tls.test:8443",
        "[::1]:9443",
        "head.test:80",
        "options.test:80",
        "put.test:80",
        "patch.test:80",
        "delete.test:80",
    ] {
        assert!(
            net["hosts"]
                .as_array()
                .unwrap()
                .contains(&Value::from(target)),
            "{report}"
        );
    }
    assert!(net["ports"].as_array().unwrap().contains(&Value::from(80)));
    let ports = net["ports"].as_array().unwrap();
    assert!(ports.contains(&Value::from(8443)));
    // `5555` is the TLS timeout argument rather than a destination port.
    assert!(!ports.contains(&Value::from(5555)));
    assert!(!report.to_string().contains("private"));
}
