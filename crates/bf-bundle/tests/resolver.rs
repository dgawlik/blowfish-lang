//! Integration tests for [`bf_bundle`]'s dependency resolver, lockfile
//! persistence, and deterministic `.bfz` archive packaging.
//!
//! Exercises the end-to-end public API ([`Graph::resolve`], [`Graph::save`],
//! and [`pack`]) against temporary on-disk bundles, local sparse registries,
//! and crafted ZIP archives:
//! - Name validation, import-alias collision detection, and cycle rejection.
//! - Sparse-registry SemVer diamond convergence, yanked-version filtering,
//!   incompatible major coexistence, and source-based effect auditing.
//! - Separation of production (`bundles`) and test-only (`dev_bundles`)
//!   lockfile sections under locked and unlocked resolution.
//! - Deterministic archive packing (excluding `*_test.bf` files) and rejection
//!   of unsafe or disallowed ZIP entry paths.

use bf_bundle::*;
use serde_json::{Value, json};
use std::{fs, path::Path};

/// Creates or overwrites a minimal valid library bundle at `dir`.
///
/// Writes a schema-version-1 `bundle.json` with `kind: "lib"` and the given
/// `name`, `v` (version), and `deps` table, paired with a pure identity
/// function in `src/lib.bf`.
///
/// # Arguments
/// * `dir` - Target bundle root directory (created along with `src/` if absent).
/// * `name` - Bundle name written to `bundle.json`.
/// * `v` - SemVer version string written to `bundle.json`.
/// * `deps` - JSON object for the manifest's `dependencies` field.
///
/// # Panics
/// Panics if directory creation or writing `bundle.json` / `src/lib.bf` fails.
fn source(dir: &Path, name: &str, v: &str, deps: Value) {
    fs::create_dir_all(dir.join("src")).unwrap();
    let m = json!({"schema_version":1,"name":name,"kind":"lib","version":v,"dependencies":deps});
    fs::write(dir.join("bundle.json"), m.to_string()).unwrap();
    fs::write(dir.join("src/lib.bf"), "pub fn id(x){ x }").unwrap();
}

/// Asserts that unlocked resolution of `dir` fails with an error containing `needle`.
///
/// # Arguments
/// * `dir` - Bundle directory to pass to [`Graph::resolve`].
/// * `needle` - Expected substring in the returned error message.
///
/// # Panics
/// Panics if [`Graph::resolve`] succeeds or its error message does not contain
/// `needle`.
fn reject(dir: &Path, needle: &str) {
    let e = Graph::resolve(dir, false, false)
        .err()
        .expect("expected failure");
    assert!(e.contains(needle), "{e}")
}

/// Verifies rejection of invalid bundle names, colliding import aliases, and
/// dependency cycles.
///
/// Tests Windows reserved device names (`con`, `lpt9`, `com1`), short namespace
/// segments, uppercase characters, path traversal segments, and leading digits
/// in bundle names; confirms two dependencies sharing the short alias `json`
/// are rejected; and checks that a two-node local path cycle reports
/// `E_DEP_CYCLE`.
#[test]
fn cycles_names_and_aliases() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    for n in [
        "ac/con",
        "ac/lpt9",
        "ac/com1",
        "a/bb",
        "ab/CD",
        "ac/../lib",
        "ac/0x",
    ] {
        source(d, n, "1.0.0", json!({}));
        reject(d, "invalid")
    }
    // Two distinct namespaces sharing the same terminal name collide on the
    // derived short import alias `json`.
    source(
        d,
        "ac/root",
        "1.0.0",
        json!({"ac/json":{"source":{"path":"aa"}},"ex/json":{"source":{"path":"bb"}}}),
    );
    reject(d, "alias");
    // Construct a direct cycle: ac/root -> ac/base -> ac/root.
    source(
        d,
        "ac/root",
        "1.0.0",
        json!({"ac/base":{"source":{"path":"base"}}}),
    );
    source(
        &d.join("base"),
        "ac/base",
        "1.0.0",
        json!({"ac/root":{"source":{"path":".."}}}),
    );
    reject(d, "E_DEP_CYCLE");
}

/// Verifies sparse-registry resolution across a SemVer diamond with an
/// incompatible major branch, yanked-version exclusion, offline lockfile reuse,
/// and SHA-256 tamper detection.
///
/// Publishes `ac/json` at `1.2.0`, `1.4.3`, yanked `1.9.9`, and `2.0.1` in a
/// local registry whose metadata falsely claims `inferred_effects: ["net"]`,
/// then checks that:
/// 1. `^1.2` and `^1.4` converge on `1.4.3` (skipping yanked `1.9.9`) while
///    `^2` coexists on `2.0.1`.
/// 2. The audit summary reports no effects because effects are derived from
///    bundle source rather than trusted registry metadata.
/// 3. Locked resolution succeeds and matches the saved lockfile even after the
///    registry index JSON is deleted.
/// 4. Narrowing one diamond edge to `~1.2` pulls the shared `1.x` pin back to
///    `1.2.0`.
/// 5. Corrupting a cached `.bfz` archive triggers a `SHA-256` verification error
///    in locked mode.
#[test]
fn sparse_diamond_and_incompatible_majors() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    fs::create_dir_all(d.join("index/ac")).unwrap();
    let mut index = json!({"name":"ac/json","versions":{}});
    for version in ["1.2.0", "1.4.3", "1.9.9", "2.0.1"] {
        let dir = d.join("json");
        source(&dir, "ac/json", version, json!({}));
        let url = format!("{version}.bfz");
        let digest = pack(&dir, &d.join("index").join(&url)).unwrap();
        // Deliberately advertise a yanked 1.9.9 and bogus `net` effects to
        // ensure resolution filters yanks and recomputes effects from source.
        index["versions"][version] =
            json!({"url":url,"sha256":digest,"yanked":version=="1.9.9","inferred_effects":["net"]});
    }
    fs::write(d.join("index/ac/json.json"), index.to_string()).unwrap();
    let mut deps = json!({});
    for (name, version) in [("aa", "^1.2"), ("bb", "^1.4"), ("cc", "^2")] {
        let id = format!("ac/{name}");
        deps[&id] = json!({"source":{"path":name}});
        source(
            &d.join(name),
            &id,
            "1.0.0",
            json!({"ac/json":{"source":{"registry":"default","version":version}}}),
        );
    }
    source(d, "ac/root", "1.0.0", deps);
    let file = d.join("bundle.json");
    let mut m: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["registries"] = json!({"default":"index"});
    fs::write(file, m.to_string()).unwrap();
    let g = Graph::resolve(d, false, false).unwrap();
    // root + aa + bb + cc + json@1.4.3 + json@2.0.1.
    assert_eq!(g.packages.len(), 6);
    assert_eq!(g.packages["ac/aa@1.0.0"].deps["json"], "ac/json@1.4.3");
    assert_eq!(g.packages["ac/bb@1.0.0"].deps["json"], "ac/json@1.4.3");
    assert_eq!(g.packages["ac/cc@1.0.0"].deps["json"], "ac/json@2.0.1");
    assert_eq!(g.report["summary"]["effects"], json!([]));
    g.save(d).unwrap();
    // Remove the index metadata so locked mode must rely solely on bundle.lock.
    fs::remove_file(d.join("index/ac/json.json")).unwrap();
    assert_eq!(g.lock, Graph::resolve(d, false, true).unwrap().lock);
    // Restore the index and tighten bb to ~1.2 so fixed-point convergence pulls
    // aa down from 1.4.3 to 1.2.0 to satisfy both edges in the 1.x family.
    fs::write(d.join("index/ac/json.json"), index.to_string()).unwrap();
    source(
        &d.join("bb"),
        "ac/bb",
        "1.0.0",
        json!({"ac/json":{"source":{"registry":"default","version":"~1.2"}}}),
    );
    let narrowed = Graph::resolve(d, false, false).unwrap();
    assert_eq!(
        narrowed.packages["ac/aa@1.0.0"].deps["json"],
        "ac/json@1.2.0"
    );
    // Restore bb to ^1.4 to match the saved bundle.lock, then tamper with the
    // archive bytes to verify locked integrity checking rejects the mismatch.
    source(
        &d.join("bb"),
        "ac/bb",
        "1.0.0",
        json!({"ac/json":{"source":{"registry":"default","version":"^1.4"}}}),
    );
    fs::write(d.join("index/1.4.3.bfz"), "bad").unwrap();
    assert!(
        Graph::resolve(d, false, true)
            .err()
            .unwrap()
            .contains("SHA-256")
    );
}

/// Verifies that dev dependencies are isolated in `dev_bundles` in `bundle.lock`
/// and only invalidate locked resolution when resolving with `dev = true`.
///
/// Mutates a previously locked dev dependency to introduce an `io` effect, then
/// confirms locked resolution fails with `dev = true` while remaining valid
/// with `dev = false` (where existing `dev_bundles` pins are preserved).
#[test]
fn dev_lock_separation() {
    let temp = tempfile::tempdir().unwrap();
    let d = temp.path();
    source(d, "ac/root", "1.0.0", json!({}));
    source(&d.join("helper"), "ac/helper", "1.0.0", json!({}));
    let file = d.join("bundle.json");
    let mut m: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["test"] = json!({"dir":"spec","dev_dependencies":{"ac/helper":{"source":{"path":"helper"}}}});
    fs::write(file, m.to_string()).unwrap();
    let g = Graph::resolve(d, true, false).unwrap();
    g.save(d).unwrap();
    assert_eq!(g.lock["bundles"], json!({}));
    assert_eq!(
        g.lock["dev_bundles"]["ac/helper@1.0.0"]["inferred_effects"],
        json!([])
    );
    // Introducing an effect changes the helper's audited lock entry.
    fs::write(
        d.join("helper/src/lib.bf"),
        "use std::io\neffect fn noisy(){ io.println(1) }",
    )
    .unwrap();
    assert!(Graph::resolve(d, true, true).is_err());
    assert!(Graph::resolve(d, false, true).is_ok())
}

/// Verifies deterministic `.bfz` packing, exclusion of `*_test.bf` sources, and
/// rejection of unsafe or disallowed archive entry paths.
///
/// Confirms that adding `src/hidden_test.bf` does not alter the archive's
/// SHA-256 digest and that resolving the archive retains only `bundle.json` and
/// `src/lib.bf`. Then constructs ZIP archives containing traversal, native
/// binary, Windows reserved-name, and backslash paths and asserts each is
/// rejected by [`Graph::resolve`].
#[test]
fn archive_contents_and_determinism() {
    use std::io::Write;
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    source(d, "ac/lib", "1.0.0", json!({}));
    let path = d.join("bundle.bfz");
    let first = pack(d, &path).unwrap();
    // `*_test.bf` files are excluded from packages, so repacking must yield the
    // exact same SHA-256 digest and file count (bundle.json + src/lib.bf).
    fs::write(
        d.join("src/hidden_test.bf"),
        "effect fn hidden(){ io.println(1) }",
    )
    .unwrap();
    assert_eq!(first, pack(d, &path).unwrap());
    assert_eq!(
        Graph::resolve(&path, false, false).unwrap().packages["ac/lib@1.0.0"]
            .files
            .len(),
        2
    );
    // Each crafted archive injects a single disallowed or unsafe path entry
    // alongside the valid bundle files.
    for name in [
        "../bad.bf",
        "src/bad.dll",
        "src/CON.bf",
        "src/bad.exe",
        "src/a\\b.bf",
    ] {
        let mut z = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        for s in ["bundle.json", "src/lib.bf", name] {
            z.start_file(s, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(&fs::read(d.join(s)).unwrap_or_default())
                .unwrap();
        }
        z.finish().unwrap();
        assert!(Graph::resolve(&path, false, false).is_err(), "{name}");
    }
}
