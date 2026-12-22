//! Source-only bundle model, validation, loading, and deterministic packing.
//!
//! Resolution, loading, and auditing never execute build scripts or bundle code.
//! This crate defines the core data model shared across the Blowfish bundle
//! pipeline:
//!
//! - [`Manifest`] (with [`Test`]) models and validates `bundle.json` (schema
//!   version 1), including entry points, dependency aliases, registries, and
//!   declared FFI metadata.
//! - [`Package`] holds an immutable, allowlisted in-memory snapshot of a bundle's
//!   files loaded either from a local directory ([`Package::local`]) or a `.bfz`
//!   ZIP archive ([`Package::archive`]).
//! - [`pack`] audits a local package via [`audit::scan`] and writes a
//!   reproducible ZIP archive with local test configuration stripped.
//! - [`sha`] computes lowercase hexadecimal SHA-256 digests used for archive
//!   pinning, lockfiles, and cache keys.
//!
//! Submodules extend this core model with static capability auditing ([`audit`]),
//! content-addressed artifact caching ([`cache`]), isolated Cargo lockfile
//! handling (`cargo_lock`, re-exporting [`manifest_for`]), dependency graph
//! resolution ([`resolve`], re-exported at the crate root), and isolated source
//! staging (`stage`, re-exporting [`Stage`]).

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

/// Crate-local result alias using formatted error messages.
type Result<T> = std::result::Result<T, String>;

/// Converts any [`std::fmt::Display`] error into the crate's `String` error type.
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Computes the lowercase hexadecimal SHA-256 digest of `bytes`.
///
/// Used throughout bundle loading, packing, lockfile pinning, and integrity
/// verification.
pub fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Parsed and validated representation of a bundle's `bundle.json` manifest
/// (schema version 1).
///
/// Unknown fields are rejected during deserialization to catch typos and
/// unsupported schema extensions early. Construct via [`Manifest::parse`] so
/// cross-field invariants (names, entry points, dependency aliases, source specs,
/// and FFI options) are enforced.
#[derive(Clone, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Manifest format version; must equal `1`.
    schema_version: u32,
    /// Two-segment bundle identifier of the form `scope/package`.
    pub name: String,
    /// Semantic version of this bundle release.
    pub version: Version,
    /// Bundle role: `"app"` (requires `main`, forbids `root`) or `"lib"`
    /// (forbids `main`, optional `root`).
    pub kind: String,
    /// Entry `.bf` file path for `"app"` bundles.
    pub main: Option<String>,
    /// Optional custom root `.bf` file path for `"lib"` bundles; defaults to
    /// `"src/lib.bf"` via [`Manifest::entry`].
    pub root: Option<String>,
    /// Production dependencies keyed by canonical `scope/package` name.
    #[serde(default)]
    dependencies: Map<String, Dep>,
    /// Named registry index URLs or local base paths configured by this bundle.
    #[serde(default)]
    registries: Map<String, String>,
    /// Local test directory and development-only dependencies.
    #[serde(default)]
    pub test: Test,
    /// Optional native FFI bridge, Rust crate requirements, and C library paths.
    #[serde(default)]
    ffi: Ffi,
}

/// Test configuration section (`"test"`) inside `bundle.json`.
///
/// Stripped by [`pack`] when producing distributable archives because test
/// dependencies are strictly local development inputs.
#[derive(Clone, Default, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Test {
    /// Relative directory containing test `.bf` files; defaults to `"tests"`
    /// via [`Manifest::test_dir`].
    pub dir: Option<String>,
    /// Dependencies available only when resolving with development/test mode
    /// enabled. Keys must not overlap with [`Manifest::dependencies`].
    #[serde(default)]
    dev_dependencies: Map<String, Dep>,
}

/// Native FFI configuration section (`"ffi"`) inside `bundle.json`.
#[derive(Clone, Default, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Ffi {
    /// Optional relative path to a Rust bridge source file (must end in `.rs`).
    rust_bridge: Option<String>,
    /// Map of Cargo crate names to version requirement strings or option objects
    /// supporting `"version"`, `"features"`, and `"default_features"`.
    #[serde(default)]
    rust_crates: Map<String, Value>,
    /// Relative paths to bundled native C library binaries.
    #[serde(default)]
    c_libs: Vec<String>,
}

/// A single dependency entry inside `dependencies` or `test.dev_dependencies`.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Dep {
    /// Where to fetch the dependency package from.
    source: Source,
    /// Optional Blowfish import alias overriding the default derived from the
    /// dependency's package name segment.
    alias: Option<String>,
}

/// Untagged dependency source specification in `bundle.json`.
#[derive(Deserialize, Debug, Clone)]
#[serde(untagged, deny_unknown_fields)]
enum Source {
    /// Local filesystem path relative to the declaring package directory.
    Path {
        /// Non-empty path to the dependency directory.
        path: String,
    },
    /// Local or HTTPS `.bfz` ZIP archive, optionally pinned by SHA-256 digest.
    Zip {
        /// Non-empty archive path or URL.
        zip: String,
        /// Optional 64-character hexadecimal SHA-256 digest used to verify the
        /// archive bytes.
        sha256: Option<String>,
    },
    /// Versioned package resolved from a configured bundle registry.
    Registry {
        /// Registry key matching an entry in the manifest or user config.
        registry: String,
        /// SemVer requirement satisfied by an available release.
        version: VersionReq,
    },
}

/// Returns `true` if `s` matches a Windows reserved device filename.
///
/// Only the stem before the first `.` is compared (case-insensitively) because
/// Windows treats names like `CON.txt` or `lpt1.bf` as device handles regardless
/// of extension.
fn reserved(s: &str) -> bool {
    let s = s.split('.').next().unwrap().to_ascii_lowercase();
    matches!(s.as_str(), "con" | "nul" | "aux" | "prn")
        || (s.len() == 4
            && (s.starts_with("com") || s.starts_with("lpt"))
            && matches!(s.as_bytes()[3], b'1'..=b'9'))
}

/// Validates a canonical bundle name of the form `scope/package`.
///
/// Both segments must be 2–64 ASCII bytes, start with a lowercase letter,
/// contain only lowercase letters, digits, or `-`, and avoid Windows reserved
/// device names.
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

/// Validates that a slash-separated relative path is safe across POSIX and
/// Windows filesystems.
///
/// Rejects empty segments (including leading/trailing slashes and `//`), parent
/// traversal (`..`), trailing dots or spaces (which Windows silently strips),
/// Windows reserved device names, backslashes, colons, and NUL bytes.
fn safe(s: &str) -> bool {
    s.split('/').all(|x| {
        !x.is_empty()
            && x != ".."
            && !x.ends_with(['.', ' '])
            && !reserved(x)
            && !x.contains(['\\', ':', '\0'])
    })
}

/// Returns the import alias for dependency `d` named `n`.
///
/// Uses `d.alias` when explicitly specified; otherwise derives an identifier
/// from the package segment after `/` with hyphens replaced by underscores.
fn alias(n: &str, d: &Dep) -> String {
    d.alias
        .clone()
        .unwrap_or_else(|| n.split('/').next_back().unwrap().replace('-', "_"))
}

impl Manifest {
    /// Returns the canonical bundle identity string `<name>@<version>`.
    pub fn id(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }

    /// Returns the bundle's entry `.bf` path (`main`, `root`, or `"src/lib.bf"`).
    pub fn entry(&self) -> &str {
        self.main
            .as_deref()
            .or(self.root.as_deref())
            .unwrap_or("src/lib.bf")
    }

    /// Returns the bundle's configured test directory, defaulting to `"tests"`.
    pub fn test_dir(&self) -> &str {
        self.test.dir.as_deref().unwrap_or("tests")
    }

    /// Deserializes and validates a `bundle.json` byte slice.
    ///
    /// Enforces:
    /// - `schema_version == 1`, valid `scope/package` name, matching `kind` vs.
    ///   `main`/`root`, and safe `.bf` entry and test directory paths;
    /// - disjoint keys between `dependencies` and `test.dev_dependencies`;
    /// - valid dependency names, identifier-safe import aliases that do not
    ///   shadow `"std"` or collide across production and dev dependencies, and
    ///   non-empty paths/URLs with optional 64-hex-digit SHA-256 pins;
    /// - safe FFI bridge (`.rs`) and C library paths;
    /// - valid Cargo crate names, SemVer requirements, and option types in
    ///   `ffi.rust_crates`.
    ///
    /// # Errors
    /// Returns a descriptive error string if JSON decoding or any validation
    /// rule fails.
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
        // Check aliases jointly across production and dev dependencies because
        // both share the same import namespace when test resolution is active.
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

/// Validated in-memory snapshot of a Blowfish source bundle and its files.
///
/// Collaborators such as [`audit`], [`resolve`], and [`stage`] consume
/// [`Package::manifest`], [`Package::files`], and [`Package::deps`] without
/// touching the original archive or directory again. `files` uses a [`Map`]
/// (`BTreeMap`) so traversal and archive serialization order are deterministic.
#[derive(Clone)]
pub struct Package {
    /// Validated `bundle.json` metadata.
    pub manifest: Manifest,
    /// Allowlisted bundle files keyed by safe, slash-separated relative path.
    pub files: Map<String, Vec<u8>>,
    /// Resolved dependency map from import alias to canonical bundle ID
    /// (`<name>@<version>`), populated during graph resolution.
    pub deps: Map<String, String>,
    /// Canonicalized source directory when loaded via [`Package::local`], or
    /// `None` when loaded from an archive.
    dir: Option<PathBuf>,
    /// Lockfile provenance record (source kind, path/URL, and SHA-256 digest
    /// for archives), augmented with imports and audit data during resolution.
    pin: Value,
}

impl Package {
    /// Returns `true` if relative path `s` is permitted in a bundle described by
    /// manifest `m`.
    ///
    /// Permits `bundle.json`, `bundle.lock` (apps only), the entry file,
    /// non-test `.bf` sources under `src/`, Rust/Cargo files under `ffi/`, the
    /// declared `rust_bridge` and `c_libs`, and standard root metadata/build
    /// files (`LICENSE*`, `README*`, `build.rs`).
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

    /// Validates a collected file map against `m` and constructs a [`Package`].
    ///
    /// Checks that every path is safe and allowed by [`Package::allowed`], that
    /// non-`c_libs` files contain valid UTF-8 with no NUL bytes, that an entry
    /// file (when explicitly configured) and at least one `.bf` source file are
    /// present, and that a declared `ffi.rust_bridge` exists in `files`.
    ///
    /// # Errors
    /// Returns an error string if any file violates path, allowlist, encoding,
    /// or completeness constraints.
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
            // Only declared C libraries may be binary; reject invalid UTF-8 and
            // embedded NUL bytes everywhere else (including valid UTF-8 NULs).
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

    /// Loads and validates a package from a local directory containing
    /// `bundle.json`.
    ///
    /// Canonicalizes `dir`, parses `bundle.json`, recursively collects only
    /// allowlisted regular files (skipping unrelated top-level directories and
    /// any `target` build directory), and delegates validation to
    /// [`Package::new`].
    ///
    /// # Arguments
    /// * `dir` - Path to the bundle root directory.
    /// * `pin` - Initial lockfile provenance metadata stored on the package.
    ///
    /// # Errors
    /// Returns an error string on I/O failures, non-UTF-8 filenames, non-regular
    /// allowlisted entries (such as symlinks or directories), or manifest and
    /// package validation errors.
    fn local(dir: &Path, pin: Value) -> Result<Self> {
        /// Recursively walks `root.join(rel)` and inserts allowlisted regular
        /// files into `files`, pruning unrelated top-level trees and `target/`.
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
                // At the root, only descend into `src/`, `ffi/`, or directories
                // that contain a manifest-referenced entry or FFI artifact so
                // unrelated workspace folders (e.g., `tests/`, `.git/`) are skipped.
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

    /// Verifies, unpacks in memory, and validates a `.bfz` ZIP archive.
    ///
    /// Computes the archive's SHA-256 digest, checks it against `hash` if
    /// provided, and records the computed digest in `pin["sha256"]`. Defends
    /// against malicious archives by capping entry count at 16,384, capping total
    /// decompressed bytes at 128 MiB, rejecting symlinks and unsafe paths, and
    /// enforcing case-insensitive uniqueness of entry names.
    ///
    /// # Arguments
    /// * `b` - Raw ZIP archive bytes.
    /// * `pin` - Initial lockfile provenance metadata; updated with `"sha256"`.
    /// * `hash` - Optional expected hexadecimal SHA-256 digest (case-insensitive).
    ///
    /// # Errors
    /// Returns an error string on digest mismatch, malformed ZIP data, limit
    /// violations, unsafe/duplicate/symlink entries, missing `bundle.json`, or
    /// manifest/package validation failures.
    fn archive(b: Vec<u8>, mut pin: Value, hash: Option<&str>) -> Result<Self> {
        let digest = sha(&b);
        if hash.is_some_and(|h| !h.eq_ignore_ascii_case(&digest)) {
            return Err("SHA-256 mismatch".into());
        }
        pin["sha256"] = json!(digest);
        let mut zip = zip::ZipArchive::new(Cursor::new(b)).map_err(err)?;
        let mut files = Map::new();
        // Track lowercased paths to prevent collisions when extracted or
        // compared on case-insensitive filesystems.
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
            // Read at most `left + 1` bytes so oversized/zip-bomb entries fail
            // immediately without exhausting memory.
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

/// Audits a local bundle directory and writes a deterministic `.bfz` ZIP archive.
///
/// Loads the package via [`Package::local`], runs static capability/effect and
/// entry-point auditing via [`audit::scan`], strips local development/test
/// sections from `bundle.json` and `bundle.lock`, and emits archive entries in
/// sorted order with a fixed timestamp so identical inputs yield identical
/// SHA-256 digests.
///
/// # Arguments
/// * `dir` - Path to the local bundle directory containing `bundle.json`.
/// * `out` - Destination path for the generated ZIP archive.
///
/// # Returns
/// The lowercase hexadecimal SHA-256 digest of the written archive bytes.
///
/// # Side Effects
/// Reads files from `dir` and writes (or overwrites) the archive file at `out`.
///
/// # Errors
/// Returns an error string if loading or auditing fails, if `bundle.json` or
/// `bundle.lock` is not a JSON object, or if ZIP encoding or file writing fails.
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
        // Pin the ZIP entry timestamp (alongside BTreeMap iteration order) so
        // packing the same source tree produces reproducible archive digests.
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
