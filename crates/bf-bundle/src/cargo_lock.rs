//! Cargo resolution is exclusive to bf lock. Auditing never invokes Cargo.
//! Generate a data-only manifest in isolation so no bridge or build script
//! enters the dependency resolution process.
use super::*;
fn generate(crates: &Map<String, Value>) -> Result<String> {
    let tmp = tempfile::tempdir().map_err(err)?;
    let dir = tmp.path();
    let manifest = manifest_for(crates);
    fs::create_dir(dir.join("src")).map_err(err)?;
    fs::write(dir.join("src/lib.rs"), "").map_err(err)?;
    fs::write(dir.join("Cargo.toml"), manifest).map_err(err)?;
    let result = std::process::Command::new("cargo")
        .arg("generate-lockfile")
        .current_dir(dir)
        .output()
        .map_err(err)?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).to_string());
    }
    fs::read_to_string(dir.join("Cargo.lock")).map_err(err)
}
pub(super) fn restore(inputs: &mut Value, old: &Value, locked: bool) -> Result<()> {
    if inputs.get("cargo_lock_sha256").is_some() || inputs["rust_crates"] != old["rust_crates"] {
        return Ok(());
    }
    if let Some(s) = old["cargo_lock"].as_str() {
        let digest = sha(s.as_bytes());
        if old["cargo_lock_sha256"] != digest {
            if locked {
                return Err("Cargo.lock SHA-256 mismatch".into());
            }
            return Ok(());
        }
        inputs["cargo_lock"] = json!(s);
        inputs["cargo_lock_sha256"] = json!(digest);
    } else if locked
        && inputs["rust_crates"]
            .as_object()
            .is_some_and(|o| !o.is_empty())
    {
        return Err("missing Cargo lock. Run bf lock".into());
    }
    Ok(())
}
impl Graph {
    pub fn pin_cargo(&mut self) -> Result<()> {
        for (id, p) in &self.packages {
            let crates = &p.manifest.ffi.rust_crates;
            if crates.is_empty() || p.files.contains_key("ffi/Cargo.lock") {
                continue;
            }
            let inputs = if self.lock["ffi_lock"].get(id).is_some() {
                &mut self.lock["ffi_lock"][id]
            } else {
                &mut self.lock["dev_bundles"][id]["ffi_lock"]
            };
            let lock = generate(crates)?;
            inputs["cargo_lock_sha256"] = json!(sha(lock.as_bytes()));
            inputs["cargo_lock"] = json!(lock);
        }
        Ok(())
    }
}

pub fn manifest_for(crates: &Map<String, Value>) -> String {
    let mut manifest = String::from(
        "[package]\nname=\"blowfish-ffi\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[workspace]\n",
    );
    for (name, dep) in crates {
        let version = dep
            .as_str()
            .unwrap_or_else(|| dep["version"].as_str().unwrap());
        manifest.push_str(&format!("[dependencies.{name}]\nversion=\"{version}\"\n"));
        if let Some(v) = dep.get("features") {
            manifest.push_str(&format!("features={v}\n"))
        }
        if let Some(v) = dep.get("default_features") {
            manifest.push_str(&format!("default-features={v}\n"))
        }
    }
    manifest
}
