use bf_bundle::*;
use serde_json::{Value, json};
use std::{fs, path::Path};
fn source(dir: &Path, name: &str, v: &str, deps: Value) {
    fs::create_dir_all(dir.join("src")).unwrap();
    let m = json!({"schema_version":1,"name":name,"kind":"lib","version":v,"dependencies":deps});
    fs::write(dir.join("bundle.json"), m.to_string()).unwrap();
    fs::write(dir.join("src/lib.bf"), "pub fn id(x){ x }").unwrap();
}
fn reject(dir: &Path, needle: &str) {
    let e = Graph::resolve(dir, false, false)
        .err()
        .expect("expected failure");
    assert!(e.contains(needle), "{e}")
}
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
    source(
        d,
        "ac/root",
        "1.0.0",
        json!({"ac/json":{"source":{"path":"aa"}},"ex/json":{"source":{"path":"bb"}}}),
    );
    reject(d, "alias");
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
    assert_eq!(g.packages.len(), 6);
    assert_eq!(g.packages["ac/aa@1.0.0"].deps["json"], "ac/json@1.4.3");
    assert_eq!(g.packages["ac/bb@1.0.0"].deps["json"], "ac/json@1.4.3");
    assert_eq!(g.packages["ac/cc@1.0.0"].deps["json"], "ac/json@2.0.1");
    assert_eq!(g.report["summary"]["effects"], json!([]));
    g.save(d).unwrap();
    fs::remove_file(d.join("index/ac/json.json")).unwrap();
    assert_eq!(g.lock, Graph::resolve(d, false, true).unwrap().lock);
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
    fs::write(
        d.join("helper/src/lib.bf"),
        "use std::io\neffect fn noisy(){ io.println(1) }",
    )
    .unwrap();
    assert!(Graph::resolve(d, true, true).is_err());
    assert!(Graph::resolve(d, false, true).is_ok())
}
#[test]
fn archive_contents_and_determinism() {
    use std::io::Write;
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    source(d, "ac/lib", "1.0.0", json!({}));
    let path = d.join("bundle.bfz");
    let first = pack(d, &path).unwrap();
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
