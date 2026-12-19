use super::*;
pub struct Graph {
    pub root: String,
    pub packages: Map<String, Package>,
    pub report: Value,
    pub lock: Value,
}
fn fetch(url: &str) -> Result<Vec<u8>> {
    if url.starts_with("https://") {
        use ureq::tls::{TlsConfig, TlsProvider};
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
fn base(dir: &Path, s: &str) -> String {
    if s.contains("://") {
        s.to_owned()
    } else {
        dir.join(s).to_string_lossy().to_string()
    }
}
type Family = (String, String, u64, u64);
fn family(registry: &str, name: &str, v: &Version) -> Family {
    (
        registry.to_owned(),
        name.to_owned(),
        v.major,
        if v.major == 0 { v.minor } else { 0 },
    )
}
struct Resolver {
    choices: Map<Family, Version>,
    constraints: Map<Family, Vec<(VersionReq, Version)>>,
    indexes: Map<String, Value>,
    archives: Map<String, Package>,
    registries: Map<String, String>,
    packages: Map<String, Package>,
    visiting: Set<String>,
    old: Value,
    locked: bool,
    dev: bool,
}
impl Resolver {
    fn load(&mut self, n: &str, d: &Dep, dir: Option<&Path>) -> Result<Package> {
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
        if let Some(prev) = self.packages.get(&id) {
            if prev.files != p.files || prev.dir != p.dir {
                return Err(format!("conflicting sources for {id}"));
            }
            self.visiting.remove(&id);
            return Ok(id);
        }
        let mut deps = p.manifest.dependencies.clone();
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
    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = dir.join("bundle.lock");
        let bytes = format!(
            "{}\n",
            serde_json::to_string_pretty(&self.lock).map_err(err)?
        );
        if fs::read(&path).ok().as_deref() != Some(bytes.as_bytes()) {
            let mut f = tempfile::NamedTempFile::new_in(dir).map_err(err)?;
            f.write_all(bytes.as_bytes()).map_err(err)?;
            f.persist(path).map_err(err)?;
        }
        Ok(())
    }
}
