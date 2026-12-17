//! Source-only bundles. Resolution never runs build scripts or bundle code.
use semver::{Version, VersionReq};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};
pub mod audit;
pub mod cache;
mod cargo_lock;
pub use cargo_lock::manifest_for;
mod resolve;
mod stage;
pub use resolve::*;
pub use stage::Stage;
type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
#[derive(Clone, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    schema_version: u32,
    pub name: String,
    pub version: Version,
    pub kind: String,
    pub main: Option<String>,
    pub root: Option<String>,
    #[serde(default)]
    dependencies: Map<String, Dep>,
    #[serde(default)]
    registries: Map<String, String>,
    #[serde(default)]
    pub test: Test,
    #[serde(default)]
    ffi: Ffi,
}
#[derive(Clone, Default, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Test {
    pub dir: Option<String>,
    #[serde(default)]
    dev_dependencies: Map<String, Dep>,
}
#[derive(Clone, Default, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Ffi {
    rust_bridge: Option<String>,
    #[serde(default)]
    rust_crates: Map<String, Value>,
    #[serde(default)]
    c_libs: Vec<String>,
}
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Dep {
    source: Source,
    alias: Option<String>,
}
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged, deny_unknown_fields)]
enum Source {
    Path {
        path: String,
    },
    Zip {
        zip: String,
        sha256: Option<String>,
    },
    Registry {
        registry: String,
        version: VersionReq,
    },
}
fn reserved(s: &str) -> bool {
    let s = s.split('.').next().unwrap().to_ascii_lowercase();
    matches!(s.as_str(), "con" | "nul" | "aux" | "prn")
        || (s.len() == 4
            && (s.starts_with("com") || s.starts_with("lpt"))
            && matches!(s.as_bytes()[3], b'1'..=b'9'))
}
fn name_ok(s: &str) -> bool {
    s.split('/').count() == 2
        && s.split('/').all(|v| {
            (2..=64).contains(&v.len())
                && v.as_bytes()[0].is_ascii_lowercase()
                && !reserved(v)
                && v.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}
fn safe(s: &str) -> bool {
    s.split('/').all(|x| {
        !x.is_empty()
            && x != ".."
            && !x.ends_with(['.', ' '])
            && !reserved(x)
            && !x.contains(['\\', ':', '\0'])
    })
}
fn alias(n: &str, d: &Dep) -> String {
    d.alias
        .clone()
        .unwrap_or_else(|| n.split('/').next_back().unwrap().replace('-', "_"))
}
impl Manifest {
    pub fn id(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
    pub fn entry(&self) -> &str {
        self.main
            .as_deref()
            .or(self.root.as_deref())
            .unwrap_or("src/lib.bf")
    }
    pub fn test_dir(&self) -> &str {
        self.test.dir.as_deref().unwrap_or("tests")
    }
    fn parse(b: &[u8]) -> Result<Self> {
        let m: Self = serde_json::from_slice(b).map_err(err)?;
        if m.schema_version != 1
            || !name_ok(&m.name)
            || !matches!(
                (m.kind.as_str(), &m.main, &m.root),
                ("app", Some(_), None) | ("lib", None, _)
            )
            || !safe(m.entry())
            || !m.entry().ends_with(".bf")
            || !safe(m.test_dir())
        {
            return Err("invalid bundle.json schema, name, kind or entry".into());
        }
        if m.dependencies
            .keys()
            .any(|k| m.test.dev_dependencies.contains_key(k))
        {
            return Err("duplicate dependency in test".into());
        }
        let mut aliases = Set::new();
        for (n, d) in m.dependencies.iter().chain(&m.test.dev_dependencies) {
            let a = alias(n, d);
            if !name_ok(n)
                || a == "std"
                || !a.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                || !a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || !aliases.insert(a)
            {
                return Err(format!("invalid dependency or colliding alias for {n}"));
            }
            match &d.source {
                Source::Path { path } if path.is_empty() => return Err("empty path".into()),
                Source::Zip { zip, sha256 }
                    if zip.is_empty()
                        || sha256.as_ref().is_some_and(|s| {
                            s.len() != 64 || !s.bytes().all(|c| c.is_ascii_hexdigit())
                        }) =>
                {
                    return Err("invalid archive or sha256".into());
                }
                _ => {}
            }
        }
        if m.ffi
            .rust_bridge
            .as_ref()
            .is_some_and(|s| !safe(s) || !s.ends_with(".rs"))
            || m.ffi.c_libs.iter().any(|s| !safe(s))
        {
            return Err("invalid ffi path".into());
        }
        for (name, v) in &m.ffi.rust_crates {
            let ver = v
                .as_str()
                .or_else(|| v["version"].as_str())
                .ok_or("missing crate version")?;
            VersionReq::parse(ver).map_err(err)?;
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                || v.as_object().is_some_and(|o| {
                    o.keys()
                        .any(|k| !matches!(k.as_str(), "features" | "version" | "default_features"))
                })
                || v.get("features")
                    .is_some_and(|x| !x.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
                || v.get("default_features").is_some_and(|x| !x.is_boolean())
            {
                return Err("invalid crate options".into());
            }
        }
        Ok(m)
    }
}
#[derive(Clone)]
pub struct Package {
    pub manifest: Manifest,
    pub files: Map<String, Vec<u8>>,
    pub deps: Map<String, String>,
    dir: Option<PathBuf>,
    pin: Value,
}
impl Package {
    fn allowed(m: &Manifest, s: &str) -> bool {
        s == "bundle.json"
            || (m.kind == "app" && s == "bundle.lock")
            || s == m.entry()
            || s.starts_with("src/")
                && s.ends_with(".bf")
                && !s.ends_with("_test.bf")
                && !s.starts_with(&format!("{}/", m.test_dir()))
            || s.starts_with("ffi/")
                && (s.ends_with(".rs") || s.ends_with("Cargo.toml") || s.ends_with("Cargo.lock"))
            || m.ffi.rust_bridge.as_deref() == Some(s)
            || m.ffi.c_libs.iter().any(|x| x == s)
            || matches!(
                s,
                "LICENSE" | "README" | "README.md" | "LICENSE.md" | "LICENSE.txt" | "build.rs"
            )
    }
    fn new(
        m: Manifest,
        files: Map<String, Vec<u8>>,
        dir: Option<PathBuf>,
        pin: Value,
    ) -> Result<Self> {
        for (s, b) in &files {
            if !safe(s) || !Self::allowed(&m, s) {
                return Err(format!("unsupported package file {s}"));
            }
            if !m.ffi.c_libs.contains(s) && (std::str::from_utf8(b).is_err() || b.contains(&0)) {
                return Err(format!("binary file {s}"));
            }
        }
        if (m.main.is_some() || m.root.is_some()) && !files.contains_key(m.entry())
            || !files.keys().any(|s| s.ends_with(".bf"))
        {
            return Err(format!("missing source for {}", m.id()));
        }
        if let Some(p) = &m.ffi.rust_bridge
            && !files.contains_key(p)
        {
            return Err(format!("missing bridge {p}"));
        }
        Ok(Self {
            manifest: m,
            files,
            dir,
            pin,
            deps: Map::new(),
        })
    }
    fn local(dir: &Path, pin: Value) -> Result<Self> {
        fn collect(
            root: &Path,
            rel: &str,
            m: &Manifest,
            files: &mut Map<String, Vec<u8>>,
        ) -> Result<()> {
            for e in fs::read_dir(root.join(rel)).map_err(err)? {
                let e = e.map_err(err)?;
                let name = e
                    .file_name()
                    .into_string()
                    .map_err(|_| "invalid filename")?;
                let s = format!("{rel}{name}");
                let ty = e.file_type().map_err(err)?;
                if ty.is_dir()
                    && (s == "src"
                        || s == "ffi"
                        || !rel.is_empty()
                        || m.ffi
                            .c_libs
                            .iter()
                            .chain(&m.ffi.rust_bridge)
                            .chain(&m.main)
                            .chain(&m.root)
                            .any(|p| p.starts_with(&format!("{s}/"))))
                {
                    if name != "target" {
                        collect(root, &format!("{s}/"), m, files)?
                    }
                } else if Package::allowed(m, &s) {
                    if !ty.is_file() {
                        return Err(format!("expected regular file {s}"));
                    }
                    files.insert(s, fs::read(e.path()).map_err(err)?);
                }
            }
            Ok(())
        }
        let dir = dir.canonicalize().map_err(err)?;
        let m = Manifest::parse(&fs::read(dir.join("bundle.json")).map_err(err)?)?;
        let mut files = Map::new();
        collect(&dir, "", &m, &mut files)?;
        Self::new(m, files, Some(dir), pin)
    }
    fn archive(b: Vec<u8>, mut pin: Value, hash: Option<&str>) -> Result<Self> {
        let digest = sha(&b);
        if hash.is_some_and(|h| !h.eq_ignore_ascii_case(&digest)) {
            return Err("SHA-256 mismatch".into());
        }
        pin["sha256"] = json!(digest);
        let mut zip = zip::ZipArchive::new(Cursor::new(b)).map_err(err)?;
        let mut files = Map::new();
        let mut names = Set::new();
        let mut left = 128 * 1024 * 1024;
        if zip.len() > 16384 {
            return Err("too many archive entries".into());
        }
        for i in 0..zip.len() {
            let f = zip.by_index(i).map_err(err)?;
            let name = f.name().trim_end_matches('/').to_owned();
            if !safe(&name) || !names.insert(name.to_lowercase()) || f.is_symlink() {
                return Err(format!("unsafe archive path {name}"));
            }
            if f.is_dir() {
                continue;
            }
            let mut buf = Vec::new();
            f.take(left + 1).read_to_end(&mut buf).map_err(err)?;
            left = left
                .checked_sub(buf.len() as u64)
                .ok_or("archive size limit")?;
            files.insert(name, buf);
        }
        let m = Manifest::parse(files.get("bundle.json").ok_or("missing bundle.json")?)?;
        Self::new(m, files, None, pin)
    }
}
pub fn pack(dir: &Path, out: &Path) -> Result<String> {
    let p = Package::local(dir, Value::Null)?;
    audit::scan(&p)?;
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (s, mut b) in p.files {
        // Test dependencies are local development inputs, including their
        // source paths and any Rust dependency pins.
        if s == "bundle.json" || s == "bundle.lock" {
            let mut data: Value = serde_json::from_slice(&b).map_err(err)?;
            let obj = data.as_object_mut().ok_or("expected JSON object")?;
            if s == "bundle.json" {
                obj.remove("test");
            } else {
                obj.remove("dev_imports");
                obj.insert("dev_bundles".into(), json!({}));
            }
            b = serde_json::to_vec_pretty(&data).map_err(err)?;
        }
        z.start_file(
            s,
            zip::write::SimpleFileOptions::default().last_modified_time(zip::DateTime::default()),
        )
        .map_err(err)?;
        z.write_all(&b).map_err(err)?
    }
    let bytes = z.finish().map_err(err)?.into_inner();
    fs::write(out, &bytes).map_err(err)?;
    Ok(sha(&bytes))
}
