//! End-to-end integration test harness for the `bf` CLI (Sprint 10).
//!
//! Exercises fixture programs (`players` and `weather`) and synthetic temporary
//! bundles through the full toolchain pipeline: dependency locking, static
//! effect/capability auditing and baseline checks, leak-checked test execution,
//! compiler IR/assembly dumping (`perceus`, `clif`, `asm`), deterministic `.bfz`
//! packing, standalone native release compilation, and execution across source
//! JIT, archive JIT, and native binary modes.
//!
//! Additional tests validate development-dependency isolation, private-item
//! enforcement across package boundaries, concurrent `BF_CACHE_DIR` reuse and
//! corruption recovery (`effects`, `objects`, `ffi`), invalidation on source,
//! dependency, or flag edits, and non-panicking CLI error handling. All network
//! traffic stays strictly on loopback (`127.0.0.1:0`), and child `bf` processes
//! run with `CARGO_NET_OFFLINE=true`.
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

/// Returns the root directory containing the Sprint 10 test fixture bundles.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/sprint10")
}

/// Writes UTF-8 content `s` to `p.join(file)`, creating parent directories as needed.
///
/// # Panics
/// Panics if creating parent directories or writing the file fails.
fn write(p: &Path, file: &str, s: &str) {
    let f = p.join(file);
    fs::create_dir_all(f.parent().unwrap()).unwrap();
    fs::write(f, s).unwrap()
}

/// Recursively copies the directory tree rooted at `from` into `to`.
///
/// Assumes `to` already exists for the top-level call; nested subdirectories are
/// created automatically.
///
/// # Panics
/// Panics if reading directory entries, creating directories, or copying files fails.
fn copy(from: &Path, to: &Path) {
    for file in fs::read_dir(from).unwrap() {
        let e = file.unwrap();
        let dest = to.join(e.file_name());
        if e.path().is_dir() {
            fs::create_dir_all(&dest).unwrap();
            copy(&e.path(), &dest)
        } else {
            fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// Constructs a `Command` for the compiled `bf` binary running inside `p`.
///
/// Forces `CARGO_NET_OFFLINE=true` so any underlying Cargo invocations cannot
/// reach external networks during tests.
fn bf(p: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_bf"));
    c.current_dir(p).env("CARGO_NET_OFFLINE", "true");
    c
}

/// Runs `c`, asserts a zero exit status, and returns stdout with CRLF normalized to LF.
///
/// # Panics
/// Panics if spawning `c` fails, the process exits non-zero (printing the command,
/// stdout, and stderr), or stdout is not valid UTF-8.
fn checked(c: &mut Command) -> String {
    let r = c.output().unwrap();
    assert!(
        r.status.success(),
        "{c:?}\n{}\n{}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    String::from_utf8(r.stdout).unwrap().replace("\r\n", "\n")
}

/// Executes `bf` with `args` in directory `p` and returns normalized stdout.
fn run(p: &Path, args: &[&str]) -> String {
    checked(bf(p).args(args))
}

/// Executes `bf` with `args` in directory `p` and parses stdout as JSON.
///
/// # Panics
/// Panics if the command fails or its output is not valid JSON.
fn json_run(p: &Path, args: &[&str]) -> Value {
    serde_json::from_str(&run(p, args)).unwrap()
}

/// Executes `bf` with `args` in directory `p`, asserting exit code `1` and that
/// combined stdout/stderr contains `expected`.
///
/// # Panics
/// Panics if spawning fails, the exit status code is not `Some(1)`, or `expected`
/// does not appear in the process output.
fn fail(p: &Path, args: &[&str], expected: &str) {
    let r = bf(p).args(args).output().unwrap();
    let msg = format!(
        "{}{}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    assert_eq!(r.status.code(), Some(1), "{args:?} {msg}");
    assert!(msg.contains(expected), "{args:?} {msg}")
}

/// Drives a complete lock, audit, test, dump, pack, build, and run workflow for a
/// staged fixture program in `p`.
///
/// Verifies:
/// 1. `lock` and `audit --locked` produce consistent reports matching a saved baseline.
/// 2. `test --check-leaks --locked --json` passes with zero live bytes and balanced allocs/frees.
/// 3. `dump {perceus,clif,asm}` emits valid stats/IR/assembly for `main`.
/// 4. Packing the bundle twice yields identical deterministic archive hashes.
/// 5. Release compilation emits non-empty `.obj` and `.asm` artifacts alongside the binary.
/// 6. Source JIT, archive JIT, and standalone native execution produce matching outputs.
///
/// # Arguments
/// * `p` - Temporary directory containing a copied fixture project.
/// * `weather` - `true` for the multi-bundle networked `weather` fixture (asserts
///   pure bundle classification, effects, 4 bundles, and `out/forecast.txt` output);
///   `false` for the self-contained `players` fixture (additionally asserts Perceus
///   `mark_shared_count > 0` and checks formatted bonus/job stdout lines).
fn end_to_end(p: &Path, weather: bool) {
    run(p, &["lock"]);
    let report = json_run(p, &["audit", "--locked"]);
    run(p, &["audit", "--locked", "-o", "baseline.json"]);
    assert_eq!(
        report,
        json_run(p, &["audit", "--locked", "--check", "baseline.json"])
    );
    if weather {
        assert_eq!(
            report["summary"]["pure_bundles"],
            json!(["acme/json@0.4.0"])
        );
        assert_eq!(
            report["summary"]["effects"],
            json!(["fs", "io", "net", "time"])
        );
        assert_eq!(report["bundles"].as_object().unwrap().len(), 4);
    }
    let suite = json_run(p, &["test", "--check-leaks", "--locked", "--json"]);
    assert_eq!(suite["passed"], 1);
    let stats = &suite["tests"][0]["rc_stats"];
    assert_eq!(stats["live_bytes"], 0);
    assert_eq!(stats["allocs"], stats["frees"]);
    for stage in ["perceus", "clif", "asm"] {
        let dump = json_run(p, &["dump", stage, "--locked", "--fn", "ma*", "--json"]);
        let functions = dump["functions"].as_array().unwrap();
        assert_eq!(functions.len(), 1);
        let main = &functions[0];
        assert_eq!(main["name"], "main");
        match stage {
            "perceus" => {
                assert!(main["stats"]["drop_count"].as_u64().unwrap() > 0);
                // The `players` program exercises shared-value RC transitions.
                if !weather {
                    assert!(main["stats"]["mark_shared_count"].as_u64().unwrap() > 0)
                }
            }
            "clif" => assert!(main["clif_inst_count"].as_u64().unwrap() > 0),
            _ => {
                assert!(main["code_size"].as_u64().unwrap() > 0);
                assert!(main["asm"].as_str().unwrap().contains("ret"))
            }
        }
    }
    // Packing the same locked tree twice must produce identical archive hashes.
    let first = run(p, &["pack", "--locked", "-o", "app.bfz"]);
    assert_eq!(first, run(p, &["pack", "--locked", "-o", "copy.bfz"]));
    let out = format!("program{}", std::env::consts::EXE_SUFFIX);
    run(
        p,
        &[
            "build",
            "app.bfz",
            "--locked",
            "--release",
            "--emit=obj,asm",
            "-o",
            &out,
        ],
    );
    for ext in ["obj", "asm"] {
        assert!(p.join(&out).with_extension(ext).metadata().unwrap().len() > 0)
    }
    // Exercise source JIT (0), archive JIT (1), and standalone native binary (2).
    for mode in 0..3 {
        let path = p.join("out/forecast.txt");
        // Remove any prior output so each mode must regenerate the forecast file.
        if path.exists() {
            fs::remove_file(&path).unwrap()
        }
        let text = match mode {
            0 => run(p, &["run", "--locked"]),
            1 => run(p, &["run", "app.bfz", "--locked"]),
            _ => checked(Command::new(p.join(&out)).current_dir(p)),
        };
        if weather {
            assert!(text.contains("Saved forecast"), "{text}");
            assert_eq!(fs::read_to_string(path).unwrap(), "Sunny");
        } else {
            let mut lines = text.lines();
            for n in [25, 0] {
                let prefix = format!("Bonus: {n} hash=");
                lines
                    .next()
                    .unwrap()
                    .strip_prefix(&prefix)
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
            }
            assert_eq!(lines.next(), Some("Jobs completed: 1"));
        }
    }
}

/// Runs the end-to-end toolchain pipeline against the self-contained `players` fixture.
#[test]
fn players() {
    let d = tempfile::tempdir().unwrap();
    copy(&fixtures().join("players"), d.path());
    end_to_end(d.path(), false)
}

/// Runs the end-to-end pipeline against the multi-bundle `weather` fixture using
/// a local file-based registry and an ephemeral loopback HTTP/1.0 server.
///
/// Packs the `http-client`, `json`, and `weather-api` registry dependencies into a
/// temporary `index/` directory, rewrites `http-client` to target the bound loopback
/// port, and verifies the server handles all 4 expected requests (`bf test` plus the
/// 3 execution modes in [`end_to_end`]).
#[test]
fn weather() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    copy(&fixtures().join("weather"), p);
    fs::create_dir_all(p.join("out")).unwrap();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = server.local_addr().unwrap().to_string();
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(p.join("bundle.json")).unwrap()).unwrap();
    manifest["registries"] = json!({"default":"index"});
    write(p, "bundle.json", &manifest.to_string());
    for package in ["http-client", "json", "weather-api"] {
        let dir = p.join(package);
        fs::create_dir_all(&dir).unwrap();
        copy(&fixtures().join("registry").join(package), &dir);
        let m: Value = serde_json::from_slice(&fs::read(dir.join("bundle.json")).unwrap()).unwrap();
        // Point the packaged client at the ephemeral loopback listener instead of port 8080.
        if package == "http-client" {
            let code = fs::read_to_string(dir.join("src/lib.bf")).unwrap();
            write(&dir, "src/lib.bf", &code.replace("127.0.0.1:8080", &addr));
        }
        let url = format!("{package}.bfz");
        fs::create_dir_all(p.join("index")).unwrap();
        let hash = run(p, &["pack", package, "-o", &format!("index/{url}")]);
        let record = json!({"name":m["name"],"versions":{(m["version"].as_str().unwrap()):{"sha256":hash.trim(),"url":url}}});
        write(
            p,
            &format!("index/acme/{package}.json"),
            &record.to_string(),
        );
    }
    // Poll non-blockingly with a deadline so a failing CLI run cannot hang this thread forever.
    server.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut count = 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        while count < 4 && std::time::Instant::now() < deadline {
            match server.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let req = b"GET /Warsaw HTTP/1.0\r\n\r\n";
                    let mut buf = [0; 24];
                    stream.read_exact(&mut buf[..req.len()]).unwrap();
                    assert_eq!(&buf[..req.len()], req);
                    stream
                        .write_all(b"HTTP/1.0 200 OK\r\n\r\n\"Sunny\"")
                        .unwrap();
                    count += 1
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("{e}"),
            }
        }
        count
    });
    end_to_end(p, true);
    assert_eq!(handle.join().unwrap(), 4)
}

/// Verifies dev-dependency scoping, archive exclusion, visibility enforcement, and
/// targeted lockfile/baseline staleness checks.
///
/// Confirms that:
/// - Custom test directories and transitive `dev_dependencies` work under `test --locked`.
/// - Packed `.bfz` archives exclude test config, dev dependencies, and test files when
///   resolved with `dev = false, locked = true` via [`bf_bundle::Graph::resolve`].
/// - Tests cannot import private items (`E_PRIVATE_ITEM`) from either the root or dev packages.
/// - Dev-dependency manifest changes make `test --locked` stale without blocking `run --locked`.
/// - Root source edits mark `build`, `audit`, `test`, and `pack` stale under `--locked` and
///   cause `audit --check` to report a `direct_effects` mismatch.
#[test]
fn development_scope() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    let mut manifest = json!({"schema_version":1,"name":"ac/app","kind":"app","main":"src/main.bf","version":"1.0.0","test":{"dir":"cases","dev_dependencies":{"ac/helper":{"source":{"path":"helper"}}}}});
    write(p, "bundle.json", &manifest.to_string());
    write(
        p,
        "src/main.bf",
        "pub fn answer(){ 42 }\nfn secret(){ 42 }\neffect fn main(){io.println(answer())}",
    );
    write(p,"helper/bundle.json",&json!({"schema_version":1,"name":"ac/helper","kind":"lib","version":"1.0.0","dependencies":{"ac/base":{"source":{"path":"../base"}}}}).to_string());
    write(
        p,
        "base/bundle.json",
        &json!({"schema_version":1,"name":"ac/base","kind":"lib","version":"1.0.0"}).to_string(),
    );
    write(
        p,
        "helper/src/lib.bf",
        "use base::number\npub fn expected(){number()}\nfn hidden(){1}",
    );
    write(p, "base/src/lib.bf", "pub fn number(){42}");
    let test = "cases/nested/api_test.bf";
    write(
        p,
        test,
        "use app::answer\nuse helper::expected\nfn test_public(){testing.assert_eq(answer(),expected())}",
    );
    run(p, &["lock"]);
    let suite = json_run(p, &["test", "--locked", "--json", "--check-leaks"]);
    assert_eq!(suite["tests"][0]["file"], test);
    let hash = run(p, &["pack", "-o", "app.bfz"]);
    // Resolve the archive without dev dependencies to confirm only runtime files are packaged.
    let g = bf_bundle::Graph::resolve(&p.join("app.bfz"), false, true).unwrap();
    let files = &g.packages[&g.root].files;
    assert_eq!(files.len(), 3);
    assert!(!String::from_utf8_lossy(&files["bundle.json"]).contains("test"));
    assert!(!String::from_utf8_lossy(&files["bundle.lock"]).contains("helper"));
    for name in ["app::secret", "helper::hidden"] {
        write(p, test, &format!("use {name}\nfn test_private(){{}}"));
        fail(p, &["test", "--locked"], "E_PRIVATE_ITEM");
    }
    // Edits restricted to test files must not alter the packed runtime archive hash.
    assert_eq!(hash, run(p, &["pack", "-o", "app.bfz"]));
    manifest["test"]["dev_dependencies"]["ac/helper"]["alias"] = json!("alternate");
    write(p, "bundle.json", &manifest.to_string());
    // Dev-scope manifest edits invalidate `test --locked` while leaving `run --locked` intact.
    fail(p, &["test", "--locked"], "stale");
    assert_eq!(run(p, &["run", "--locked"]), "42\n");
    run(p, &["audit", "--locked", "-o", "previous.json"]);
    write(p, "src/main.bf", "fn main(){}");
    for cmd in ["build", "audit", "test", "pack"] {
        fail(p, &[cmd, "--locked"], "stale")
    }
    fail(p, &["audit", "--check", "previous.json"], "direct_effects");
}

/// Lists all entry paths under `<p>/cache/<kind>`.
///
/// # Panics
/// Panics if the cache subdirectory cannot be read.
fn entries(p: &Path, kind: &str) -> Vec<PathBuf> {
    fs::read_dir(p.join("cache").join(kind))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect()
}

/// Executes `bf` in `p` with `BF_CACHE_DIR` isolated to `<p>/cache`, asserting success.
fn cached(p: &Path, args: &[&str]) -> String {
    checked(bf(p).env("BF_CACHE_DIR", p.join("cache")).args(args))
}

/// Verifies thread-safe reuse, corruption recovery, and selective invalidation of the
/// `effects` and `objects` caches under `BF_CACHE_DIR`.
///
/// Races 8 scoped threads against cold and corrupted cache files, asserts mtimes remain
/// unchanged on cache hits, verifies `--no-checked-overflow` creates a new object entry
/// without perturbing `effects`, confirms source edits invalidate both caches, and checks
/// `run --emit=asm` writes `out.asm`.
#[test]
fn parallel_cache_and_invalidation() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    copy(&fixtures().join("players"), p);
    let dump = || cached(p, &["dump", "asm", "--locked", "--json", "--fn", "main"]);
    let race = || {
        thread::scope(|s| {
            let workers: Vec<_> = (0..8).map(|_| s.spawn(dump)).collect();
            let all: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
            assert!(all.iter().all(|v| v == &all[0]));
        })
    };
    race();
    let original = dump();
    for kind in ["effects", "objects"] {
        let files = entries(p, kind);
        assert_eq!(files.len(), 1, "{kind}");
        let path = &files[0];
        let ts = fs::metadata(path).unwrap().modified().unwrap();
        // A warm cache hit must reuse the existing entry without rewriting it.
        assert_eq!(dump(), original);
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), ts);
        // Corrupt the entry and race concurrent callers to verify safe regeneration.
        fs::write(path, b"truncated").unwrap();
        race();
        assert!(fs::metadata(path).unwrap().len() > 32);
    }
    // Overflow checking affects codegen only, so `objects` grows while `effects` stays at 1.
    cached(p, &["dump", "asm", "--locked", "--no-checked-overflow"]);
    assert_eq!(entries(p, "objects").len(), 2);
    let src = fs::read_to_string(p.join("src/main.bf")).unwrap();
    write(p, "src/main.bf", &src.replace("Jobs completed", "Finished"));
    dump();
    assert_eq!(entries(p, "objects").len(), 3);
    assert_eq!(entries(p, "effects").len(), 2);
    assert!(run(p, &["run", "--emit=asm", "--locked"]).contains("Finished: 1"));
    assert!(
        fs::read_to_string(p.join("out.asm"))
            .unwrap()
            .contains("ret")
    );
}

/// Verifies compilation caching, corruption recovery, and transitive invalidation for
/// Rust FFI bridges under `cache/ffi`.
///
/// Confirms repeated runs reuse the cached artifact (unchanged mtime), corrupted artifacts
/// are rebuilt transparently, and editing a sibling Rust module (`ffi/helper.rs`) marks
/// the lockfile stale until re-locked, after which a second cache entry is produced.
#[test]
fn bridge_cache() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    write(
        p,
        "bundle.json",
        r#"{"schema_version":1,"name":"ex/cache","version":"0.1.0","kind":"app","main":"src/main.bf","ffi":{"rust_bridge":"ffi/bridge.rs"}}"#,
    );
    write(
        p,
        "src/main.bf",
        "extern \"rust\" from \"bridge\" { effect fn value()->Int }\neffect fn main(){ io.println(value()) }",
    );
    write(
        p,
        "ffi/bridge.rs",
        "mod helper; pub fn value()->i64{helper::VALUE}",
    );
    write(p, "ffi/helper.rs", "pub const VALUE:i64=11;");
    cached(p, &["lock"]);
    let call = || cached(p, &["run", "--locked"]);
    assert_eq!(call(), "11\n");
    let files = entries(p, "ffi");
    assert_eq!(files.len(), 1);
    let ts = fs::metadata(&files[0]).unwrap().modified().unwrap();
    assert_eq!(call(), "11\n");
    assert_eq!(fs::metadata(&files[0]).unwrap().modified().unwrap(), ts);
    // Corrupting the cached bridge artifact must trigger transparent rebuilding.
    fs::write(&files[0], b"bad").unwrap();
    assert_eq!(call(), "11\n");
    // Transitive `mod helper;` edits must invalidate the lockfile.
    write(p, "ffi/helper.rs", "pub const VALUE:i64=12;");
    fail(p, &["run", "--locked"], "stale");
    cached(p, &["lock"]);
    assert_eq!(call(), "12\n");
    assert_eq!(entries(p, "ffi").len(), 2);
}

/// Verifies cache invalidation across path dependencies and ensures malformed CLI flag
/// combinations fail cleanly without panicking.
///
/// Checks that modifying a dependency's pure function invalidates cached object code and
/// assembly output, adding an effect (`time`) makes `audit --locked` fail as stale while
/// unlocked `audit` reports the updated effect set, and invalid CLI argument lists exit
/// non-zero with no panic message on stderr.
#[test]
fn cached_dependency_and_cli_errors() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    write(
        p,
        "bundle.json",
        r#"{"schema_version":1,"name":"ex/demo","kind":"app","version":"1.0.0","main":"src/main.bf","dependencies":{"ex/base":{"source":{"path":"base"}}}}"#,
    );
    write(
        p,
        "base/bundle.json",
        r#"{"schema_version":1,"name":"ex/base","kind":"lib","version":"1.0.0"}"#,
    );
    write(
        p,
        "src/main.bf",
        "use base::answer\neffect fn main(){io.println(answer())}",
    );
    write(p, "base/src/lib.bf", "pub fn answer(){1}");
    cached(p, &["lock"]);
    let dump = || cached(p, &["dump", "asm", "--locked", "--fn", "answer"]);
    let first = dump();
    // Changing a dependency body must bypass the previous cached object entry.
    write(p, "base/src/lib.bf", "pub fn answer(){42}");
    assert_ne!(dump(), first);
    assert_eq!(entries(p, "objects").len(), 2);
    assert_eq!(cached(p, &["run", "--locked"]), "42\n");
    write(
        p,
        "base/src/lib.bf",
        "pub fn answer(){42}\nuse std::time\neffect fn now(){time.now()}",
    );
    let out = bf(p)
        .env("BF_CACHE_DIR", p.join("cache"))
        .args(["audit", "--locked"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("stale"));
    let report: Value = serde_json::from_str(&cached(p, &["audit"])).unwrap();
    assert_eq!(report["summary"]["effects"], json!(["io", "time"]));
    for args in [
        vec!["dump", "asm", "--pass", "pre-rc"],
        vec!["dump", "hir", "--fn"],
        vec!["run", "--emit="],
        vec!["test", "--filter"],
        vec!["build", "-o", "--locked"],
    ] {
        let out = bf(p).args(&args).output().unwrap();
        assert!(
            !out.status.success() && !String::from_utf8_lossy(&out.stderr).contains("panicked"),
            "{args:?}"
        );
    }
}
