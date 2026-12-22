//! Dependency graph resolution, fetching, and lockfile management for bundles.
//!
//! Resolves a root bundle (directory, `bundle.json`, or `.bfz` archive) into a
//! validated [`Graph`] without executing any build scripts or bundle code.
//! Collaborating submodules extend or consume the resolved graph:
//!
//! - [`audit::report`] computes direct and transitive static capability reports
//!   for the resolved package set.
//! - [`cargo_lock::restore`] carries forward integrity-checked `Cargo.lock` pins
//!   for FFI crates during resolution (while `Graph::pin_cargo` generates missing
//!   locks during unlocked `bf lock`).
//! - `Graph::stage` materializes the graph into an isolated temporary tree for
//!   loading and testing.
//!
//! Remote transport is restricted to HTTPS with explicit size and timeout caps,
//! and remote archives and registry releases must verify against a SHA-256
//! digest. Version-1 lockfiles (`bundle.lock`) record resolved packages, import
//! graphs, inferred effects, and optional FFI Cargo lock pins so subsequent
//! `--locked` resolutions are strictly reproducible.

use super::*;

/// Resolved dependency graph, audit report, and lockfile state for a bundle.
///
/// Produced by [`Graph::resolve`] and persisted via [`Graph::save`]. Consumed
/// by the crate's Cargo lock pinning (`cargo_lock`), isolated staging (`stage`),
/// and CLI commands (`lock`, `audit`, `run`, `test`).
pub struct Graph {
    /// Canonical bundle identity (`<name>@<version>`) of the root package.
    pub root: String,
    /// All resolved packages (root, production, and optionally dev dependencies)
    /// keyed by canonical bundle identity (`<name>@<version>`).
    pub packages: Map<String, Package>,
    /// Version-1 static capability and effect report returned by [`audit::report`].
    pub report: Value,
    /// Version-1 `bundle.lock` JSON document recording pins, imports, inferred
    /// effects, and FFI Cargo lock metadata.
    pub lock: Value,
}

/// Reads bytes from an HTTPS URL, `file://` URL, or local filesystem path.
///
/// Enforces HTTPS-only remote access with a 60-second global timeout and a
/// 128 MiB response body limit (matching the archive unpacking cap in
/// [`Package::archive`]). Any other URL scheme is rejected.
///
/// # Arguments
/// * `url` - HTTPS URL, `file://` URL, or local filesystem path to fetch.
///
/// # Returns
/// Raw bytes read from the remote response or local file.
///
/// # Errors
/// Returns an error string for unsupported non-HTTPS URL schemes, TLS or HTTP
/// transport failures, responses exceeding 128 MiB, or filesystem read errors.
fn fetch(url: &str) -> Result<Vec<u8>> {
    if url.starts_with("https://") {
        use ureq::tls::{TlsConfig, TlsProvider};
        // Use Rustls on musl/macOS for self-contained TLS without system
        // OpenSSL dependencies; use the platform TLS stack elsewhere.
        #[cfg(any(target_env = "musl", target_os = "macos"))]
        let provider = TlsProvider::Rustls;
        #[cfg(not(any(target_env = "musl", target_os = "macos")))]
        let provider = TlsProvider::NativeTls;
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .timeout_global(Some(std::time::Duration::from_secs(60)))
            .tls_config(TlsConfig::builder().provider(provider).build())
            .build()
            .new_agent();
        agent
            .get(url)
            .call()
            .map_err(err)?
            .body_mut()
            .with_config()
            .limit(128 * 1024 * 1024)
            .read_to_vec()
            .map_err(err)
    } else if url.contains("://") && !url.starts_with("file://") {
        Err("expected HTTPS".into())
    } else {
        fs::read(url.trim_start_matches("file://")).map_err(|e| format!("{url}: {e}"))
    }
}

/// Resolves a relative path string `s` against `dir`, leaving URLs untouched.
///
/// Any string containing `"://"` is returned verbatim so HTTPS and `file://`
/// locations are not joined onto local directories.
fn base(dir: &Path, s: &str) -> String {
    if s.contains("://") {
        s.to_owned()
    } else {
        dir.join(s).to_string_lossy().to_string()
    }
}

/// SemVer-compatibility key `(registry, name, major, minor_if_zero)`.
///
/// Grouping by this key prevents diamond convergence from forcing incompatible
/// major versions (or `0.x` minor versions) onto the same version pin.
type Family = (String, String, u64, u64);

/// Computes the SemVer-compatibility [`Family`] key for a registry release.
///
/// Releases with `major >= 1` share a family per major version; pre-`1.0`
/// releases (`major == 0`) are grouped per minor version because SemVer treats
/// minor bumps as breaking below `1.0.0`.
fn family(registry: &str, name: &str, v: &Version) -> Family {
    (
        registry.to_owned(),
        name.to_owned(),
        v.major,
        if v.major == 0 { v.minor } else { 0 },
    )
}

/// Mutable state shared across recursive passes of a single [`Graph::resolve`] call.
struct Resolver {
    /// Pinned target versions per compatibility [`Family`] chosen during
    /// iterative diamond convergence.
    choices: Map<Family, Version>,
    /// Per-family list of `(requirement, unconstrained_max_version)` observed
    /// across all edges visited in the current pass.
    constraints: Map<Family, Vec<(VersionReq, Version)>>,
    /// In-memory cache of fetched registry index JSON documents keyed by URL.
    indexes: Map<String, Value>,
    /// In-memory cache of fetched and verified registry archive [`Package`]s
    /// keyed by `"<source>:<resolved_path>:<sha256>"`.
    archives: Map<String, Package>,
    /// Merged map of registry names to base URLs or local directory paths.
    registries: Map<String, String>,
    /// Packages accumulated during the current DFS traversal, keyed by `<name>@<version>`.
    packages: Map<String, Package>,
    /// Active DFS recursion stack used for cycle detection and depth limiting.
    visiting: Set<String>,
    /// Parsed contents of the prior `bundle.lock`, or [`Value::Null`] when absent.
    old: Value,
    /// When `true`, resolves registry versions strictly from `old` without
    /// fetching registry indexes and requires lockfile output to match `old`.
    locked: bool,
    /// When `true`, includes root `test.dev_dependencies` and consults
    /// `dev_bundles` pins from `old`.
    dev: bool,
}

impl Resolver {
    /// Loads and validates a single dependency package from its declared source.
    ///
    /// Handles all three [`Source`] variants:
    /// - [`Source::Path`]: loads a local directory relative to `dir`; rejected
    ///   when declared inside an archive (`dir` is `None`).
    /// - [`Source::Zip`]: fetches a local or HTTPS `.bfz` archive, falling back
    ///   to a matching `url` pin in `old` for its expected SHA-256 digest.
    ///   Remote HTTPS archives require a SHA-256 pin, and local zip paths are
    ///   rejected inside archives.
    /// - [`Source::Registry`]: resolves against a configured registry index (or
    ///   strictly against `old` when `self.locked` is `true`), records SemVer
    ///   constraints for diamond convergence, enforces HTTPS archives for HTTPS
    ///   indexes, caches verified archives, and checks that the archive manifest
    ///   version matches the selected index version.
    ///
    /// # Arguments
    /// * `n` - Declared dependency name (`scope/package`).
    /// * `d` - Dependency specification containing the [`Source`].
    /// * `dir` - Local directory of the declaring package, or `None` if it came
    ///   from an archive.
    ///
    /// # Errors
    /// Returns an error string on unknown registries, missing pins, invalid or
    /// mismatched SHA-256 digests, disallowed local references inside archives,
    /// non-HTTPS archive URLs from HTTPS indexes, missing/incompatible versions,
    /// fetch/unpack failures, or index metadata mismatches.
    fn load(&mut self, n: &str, d: &Dep, dir: Option<&Path>) -> Result<Package> {
        // Consult `dev_bundles` pins only in dev mode so production resolution
        // cannot accidentally satisfy a dependency with a dev-only pin.
        let pins = ["bundles", "dev_bundles"]
            .into_iter()
            .take(if self.dev { 2 } else { 1 })
            .flat_map(|k| self.old[k].as_object())
            .flatten()
            .filter_map(|(id, pin)| {
                Some((
                    Version::parse(id.strip_prefix(n)?.strip_prefix('@')?).ok()?,
                    pin,
                ))
            });
        match &d.source {
            Source::Path { path } => Package::local(
                &dir.ok_or("path dependency inside archive")?.join(path),
                json!({"source":"path","path":path}),
            ),
            Source::Zip { zip, sha256 } => {
                let hash = sha256.as_deref().or_else(|| {
                    pins.filter(|(_, p)| p["url"] == *zip)
                        .find_map(|(_, p)| p["sha256"].as_str())
                });
                if zip.starts_with("https://") && hash.is_none() {
                    return Err("remote archive requires sha256".into());
                }
                let url = if let Some(dir) = dir {
                    base(dir, zip)
                } else if zip.starts_with("https://") {
                    zip.clone()
                } else {
                    return Err("local zip inside archive".into());
                };
                Package::archive(fetch(&url)?, json!({"source":"zip","url":zip}), hash)
            }
            Source::Registry { registry, version } => {
                let source = format!("github-sparse:{registry}");
                let index = self
                    .registries
                    .get(registry)
                    .ok_or_else(|| format!("unknown registry {registry}"))?
                    .trim_end_matches('/');
                let (v, record) = if self.locked {
                    pins.filter(|(v, p)| version.matches(v) && p["source"] == source)
                        .max_by_key(|(v, _)| v.clone())
                        .map(|(v, p)| (v, p.clone()))
                        .ok_or_else(|| format!("missing pin for {n}"))?
                } else {
                    let url = format!("{index}/{n}.json");
                    if !self.indexes.contains_key(&url) {
                        self.indexes.insert(
                            url.clone(),
                            serde_json::from_slice(&fetch(&url)?).map_err(err)?,
                        );
                    }
                    let info = &self.indexes[&url];
                    if info["name"] != n {
                        return Err("index name mismatch".into());
                    }
                    let selected = info["versions"]
                        .as_object()
                        .ok_or("missing versions")?
                        .iter()
                        .filter_map(|(v, r)| Some((Version::parse(v).ok()?, r.clone())))
                        .filter(|(v, r)| version.matches(v) && r["yanked"] != true)
                        .max_by_key(|(v, _)| v.clone())
                        .ok_or_else(|| format!("no matching version of {n} for {version}"))?;
                    // Record this edge's unconstrained highest match so the outer
                    // loop can detect a tighter upper bound elsewhere in a diamond.
                    let key = family(registry, n, &selected.0);
                    self.constraints
                        .entry(key.clone())
                        .or_default()
                        .push((version.clone(), selected.0.clone()));
                    if let Some(v) = self.choices.get(&key).filter(|v| version.matches(v)) {
                        (v.clone(), info["versions"][v.to_string()].clone())
                    } else {
                        selected
                    }
                };
                let url = record["url"].as_str().ok_or("missing archive URL")?;
                if index.starts_with("https://") && !url.starts_with("https://") {
                    return Err("expected HTTPS archive".into());
                }
                let hash = record["sha256"].as_str().ok_or("missing sha256")?;
                let path = if url.contains("://") || Path::new(url).is_absolute() {
                    url.to_owned()
                } else {
                    format!("{index}/{url}")
                };
                // Key by source, resolved path, and digest so distinct artifacts
                // can never alias one another in the cache.
                let key = format!("{source}:{path}:{hash}");
                if !self.archives.contains_key(&key) {
                    let p = Package::archive(
                        fetch(&path)?,
                        json!({"source":source,"url":url}),
                        Some(hash),
                    )?;
                    self.archives.insert(key.clone(), p);
                }
                let p = self.archives[&key].clone();
                if p.manifest.version != v {
                    return Err("index version mismatch".into());
                }
                Ok(p)
            }
        }
    }

    /// Recursively resolves and registers `p` and its transitive dependencies.
    ///
    /// Populates `p.deps` with `alias -> target_id` edges and stores `p` inside
    /// `self.packages` under its canonical `<name>@<version>` identity.
    ///
    /// # Arguments
    /// * `p` - Loaded package to traverse.
    /// * `root` - `true` only for the root bundle being resolved; enables
    ///   `app` bundles and (when `self.dev` is set) `test.dev_dependencies`.
    ///
    /// # Returns
    /// The canonical bundle identity (`<name>@<version>`) of `p`.
    ///
    /// # Errors
    /// Returns an error string if traversal depth exceeds 256, a dependency
    /// cycle is encountered (`"E_DEP_CYCLE: <id>"`), a non-root dependency has
    /// `kind != "lib"`, an already-resolved ID maps to different files or source
    /// directory, any dependency fails to load, or a loaded package's manifest
    /// name disagrees with the key under which it was declared.
    fn visit(&mut self, mut p: Package, root: bool) -> Result<String> {
        let id = p.manifest.id();
        if self.visiting.len() > 256 {
            return Err("dependency depth limit".into());
        }
        if !self.visiting.insert(id.clone()) {
            return Err(format!("E_DEP_CYCLE: {id}"));
        }
        if !root && p.manifest.kind != "lib" {
            return Err(format!("cannot import app {id}"));
        }
        // Reject split-brain packages: an identical `<name>@<version>` reached
        // along two paths must have byte-identical files and source directory.
        if let Some(prev) = self.packages.get(&id) {
            if prev.files != p.files || prev.dir != p.dir {
                return Err(format!("conflicting sources for {id}"));
            }
            self.visiting.remove(&id);
            return Ok(id);
        }
        let mut deps = p.manifest.dependencies.clone();
        // Only the root bundle's dev dependencies are active; transitive dev
        // dependencies of libraries are never resolved.
        if root && self.dev {
            deps.extend(p.manifest.test.dev_dependencies.clone())
        }
        for (n, d) in deps {
            let dep = self.load(&n, &d, p.dir.as_deref())?;
            if dep.manifest.name != n {
                return Err(format!("dependency name mismatch for {n}"));
            }
            let target = self.visit(dep, false)?;
            p.deps.insert(alias(&n, &d), target);
        }
        self.visiting.remove(&id);
        self.packages.insert(id.clone(), p);
        Ok(id)
    }
}

impl Graph {
    /// Resolves a bundle and its dependency graph, audits it, and builds its
    /// lockfile representation.
    ///
    /// Performs the following phases:
    /// 1. Loads the root package from a directory, `bundle.json` path, or
    ///    `.bfz` archive, along with any prior `bundle.lock`.
    /// 2. Merges registry configuration from `~/.blowfish/config.json` (or
    ///    `%USERPROFILE%\.blowfish\config.json`) with overrides declared in the
    ///    root manifest's `registries` table.
    /// 3. Runs [`Resolver::visit`] to a fixed point (up to 64 iterations) so
    ///    shared SemVer-compatible families in diamond dependencies converge to
    ///    a single release matching every requirement.
    /// 4. Runs [`audit::report`] over the finalized package set.
    /// 5. Partitions packages into production (`bundles` / top-level `ffi_lock`)
    ///    vs. dev-only (`dev_bundles`), restores prior `Cargo.lock` pins via
    ///    [`cargo_lock::restore`], and preserves `dev_imports` / `dev_bundles`
    ///    when resolving without `dev`.
    /// 6. When `locked` is `true`, asserts that the newly constructed lockfile
    ///    matches the prior `bundle.lock` verbatim.
    ///
    /// # Arguments
    /// * `dir` - Path to a bundle directory, its `bundle.json`, or a `.bfz` archive.
    /// * `dev` - Include `test.dev_dependencies` from the root manifest.
    /// * `locked` - Enforce reproducible resolution against an existing `bundle.lock`
    ///   without consulting remote registry indexes.
    ///
    /// # Returns
    /// The resolved [`Graph`] containing packages, audit report, and lock JSON.
    ///
    /// # Errors
    /// Returns an error string on root loading, lockfile/config parsing, missing
    /// or incompatible dependency constraints, cycle or depth-limit violations,
    /// audit errors, FFI Cargo lock restoration errors, or a stale/missing
    /// `bundle.lock` in `locked` mode.
    pub fn resolve(dir: &Path, dev: bool, locked: bool) -> Result<Self> {
        let archive = dir.is_file() && !dir.ends_with("bundle.json");
        let dir = if dir.ends_with("bundle.json") {
            dir.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
        } else {
            dir
        };
        let root = if archive {
            Package::archive(fs::read(dir).map_err(err)?, json!({}), None)?
        } else {
            Package::local(dir, json!({}))?
        };
        // Prefer an embedded `bundle.lock` carried inside an app archive over
        // any sibling file on disk.
        let lock_path = dir.join("bundle.lock");
        let old: Value = if let Some(bytes) = root.files.get("bundle.lock") {
            serde_json::from_slice(bytes).map_err(err)?
        } else if lock_path.exists() {
            serde_json::from_slice(&fs::read(&lock_path).map_err(err)?).map_err(err)?
        } else {
            Value::Null
        };
        let mut registries = Map::new();
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            let path = PathBuf::from(home).join(".blowfish/config.json");
            if path.exists() {
                let cfg: Value =
                    serde_json::from_slice(&fs::read(path).map_err(err)?).map_err(err)?;
                if let Some(r) = cfg.get("registries") {
                    registries = serde_json::from_value(r.clone()).map_err(err)?
                }
            }
        }
        // Manifest registry entries override user-level defaults and resolve
        // relative paths against the bundle directory (or archive parent).
        for (k, v) in &root.manifest.registries {
            let base_dir = if archive {
                dir.parent().unwrap_or(Path::new("."))
            } else {
                dir
            };
            registries.insert(k.clone(), base(base_dir, v));
        }
        let normal: Set<_> = root
            .manifest
            .dependencies
            .iter()
            .map(|(n, d)| alias(n, d))
            .collect();
        let mut resolver = Resolver {
            registries,
            packages: Map::new(),
            visiting: Set::new(),
            old,
            locked,
            dev,
            choices: Map::new(),
            constraints: Map::new(),
            indexes: Map::new(),
            archives: Map::new(),
        };
        // A tighter upper bound elsewhere in a diamond can lower the preferred
        // release. Recompute the graph since the chosen release may itself add edges.
        // Track previously tried choice maps to stop oscillating constraints.
        let mut seen = Set::new();
        let root = loop {
            if !seen.insert(resolver.choices.clone()) || seen.len() > 64 {
                return Err("incompatible dependency constraints".into());
            }
            resolver.packages.clear();
            resolver.constraints.clear();
            let id = resolver.visit(root.clone(), true)?;
            let mut choices = Map::new();
            for (family, reqs) in &resolver.constraints {
                // Take the lowest per-edge maximum as the highest candidate that
                // can satisfy tighter upper bounds across all edges in this family.
                let highest = reqs.iter().map(|(_, v)| v).min().unwrap();
                if !reqs.iter().all(|(req, _)| req.matches(highest)) {
                    return Err(format!("incompatible requirements for {}", family.1));
                }
                if reqs.iter().any(|(_, v)| v != highest) {
                    choices.insert(family.clone(), highest.clone());
                }
            }
            if choices == resolver.choices {
                break id;
            }
            resolver.choices = choices;
        };
        let packages = resolver.packages;
        let report = audit::report(&packages, &root)?;
        // Reachability from the root's non-dev aliases separates production
        // bundles from dev-only bundles so lockfile sections stay isolated.
        let mut prod = Set::from([root.clone()]);
        let mut todo: Vec<_> = packages[&root]
            .deps
            .iter()
            .filter(|(a, _)| normal.contains(*a))
            .map(|(_, id)| id.clone())
            .collect();
        while let Some(id) = todo.pop() {
            if prod.insert(id.clone()) {
                todo.extend(packages[&id].deps.values().cloned())
            }
        }
        let imports: Map<_, _> = packages[&root]
            .deps
            .iter()
            .filter(|(k, _)| normal.contains(*k))
            .collect();
        let mut lock = json!({"root":{"id":root,"dependencies":imports,"inferred_effects":report["bundles"][&root]["direct_effects"]},"lock_version":1,"bundles":{},"dev_bundles":{},"ffi_lock":{}});
        for (id, p) in &packages {
            let entry = &report["bundles"][id];
            if !entry["capabilities"]["ffi"].is_null() {
                let mut inputs = entry["capabilities"]["ffi"].clone();
                if let Some(b) = p.files.get("ffi/Cargo.lock") {
                    inputs["cargo_lock_sha256"] = json!(sha(b))
                }
                let prev = if prod.contains(id) {
                    &resolver.old["ffi_lock"][id]
                } else {
                    &resolver.old["dev_bundles"][id]["ffi_lock"]
                };
                cargo_lock::restore(&mut inputs, prev, locked)?;
                if prod.contains(id) {
                    lock["ffi_lock"][id] = inputs
                } else {
                    lock["dev_bundles"][id]["ffi_lock"] = inputs
                }
            }
            if id == &root {
                continue;
            }
            let section = if prod.contains(id) {
                "bundles"
            } else {
                "dev_bundles"
            };
            let mut pin = p.pin.clone();
            pin["imports"] = json!(p.deps);
            pin["inferred_effects"] = entry["direct_effects"].clone();
            pin["dependencies"] = entry["dependencies"].clone();
            if let Some(v) = lock[section][id].get("ffi_lock") {
                pin["ffi_lock"] = v.clone()
            }
            lock[section][id] = pin;
        }
        // An alias change can redirect a test even when the same set of
        // versions is installed. Preserve that mapping outside production.
        if dev {
            let aliases: Map<_, _> = packages[&root]
                .deps
                .iter()
                .filter(|(k, _)| !normal.contains(*k))
                .collect();
            if !aliases.is_empty() {
                lock["dev_imports"] = json!(aliases)
            }
        } else if resolver.old["dev_imports"].is_object() {
            lock["dev_imports"] = resolver.old["dev_imports"].clone();
        }
        // Keep previously locked dev bundles intact when performing a
        // production-only resolution.
        if !dev && resolver.old["dev_bundles"].is_object() {
            lock["dev_bundles"] = resolver.old["dev_bundles"].clone()
        }
        if locked && lock != resolver.old {
            return Err("stale or missing bundle.lock".into());
        }
        Ok(Self {
            root,
            packages,
            report,
            lock,
        })
    }

    /// Atomically writes `self.lock` as pretty-printed JSON to `dir/bundle.lock`.
    ///
    /// Skips the write when the existing file on disk already matches the
    /// formatted bytes (including the trailing newline). Otherwise writes to a
    /// sibling temporary file in `dir` and atomically replaces `bundle.lock`.
    ///
    /// # Arguments
    /// * `dir` - Directory in which `bundle.lock` should be written.
    ///
    /// # Side Effects
    /// Creates a temporary file in `dir` and persists it to `dir/bundle.lock`
    /// when the contents differ from the file currently on disk.
    ///
    /// # Errors
    /// Returns an error string if JSON serialization, temporary file creation,
    /// writing, or atomic persist fails.
    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = dir.join("bundle.lock");
        let bytes = format!(
            "{}\n",
            serde_json::to_string_pretty(&self.lock).map_err(err)?
        );
        // Avoid rewriting identical bytes to prevent unnecessary churn.
        if fs::read(&path).ok().as_deref() != Some(bytes.as_bytes()) {
            let mut f = tempfile::NamedTempFile::new_in(dir).map_err(err)?;
            f.write_all(bytes.as_bytes()).map_err(err)?;
            f.persist(path).map_err(err)?;
        }
        Ok(())
    }
}
