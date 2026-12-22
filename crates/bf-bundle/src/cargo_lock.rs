//! Isolated Cargo lockfile generation and restoration for FFI Rust dependencies.
//!
//! Cargo resolution is exclusive to unlocked `bf lock`; auditing and `--locked`
//! operations never invoke Cargo. To keep dependency resolution free of untrusted
//! code execution, lockfiles are generated from a synthetic, data-only manifest
//! inside a temporary directory with an empty `src/lib.rs`, ensuring no bundle
//! bridge source or build script participates in resolution.
//!
//! Key entry points:
//! - [`manifest_for`] builds the standalone `Cargo.toml` shared by lock
//!   generation, package staging, and bridge compilation.
//! - [`restore`] carries forward integrity-checked `Cargo.lock` pins from a
//!   previous lockfile during graph resolution when dependency inputs are unchanged.
//! - [`Graph::pin_cargo`] invokes Cargo to generate and hash missing locks for
//!   packages that declare `ffi.rust_crates` without shipping `ffi/Cargo.lock`.

use super::*;

/// Generates a `Cargo.lock` file by running `cargo generate-lockfile` in isolation.
///
/// Materializes a minimal crate containing only the synthesized `Cargo.toml` and
/// an empty `src/lib.rs` inside a fresh temporary directory so that no bundle
/// bridge code or build scripts exist during resolution.
///
/// # Arguments
/// * `crates` - Map of crate names to dependency specifications (version strings
///   or objects accepted by [`manifest_for`]).
///
/// # Returns
/// The UTF-8 contents of the generated `Cargo.lock`.
///
/// # Side Effects
/// Creates and removes a temporary directory and spawns the external `cargo`
/// executable (`cargo generate-lockfile`).
///
/// # Errors
/// Returns an error string if temporary directory or file I/O fails, if spawning
/// `cargo` fails, if `cargo` exits with a non-zero status (reporting its stderr),
/// or if reading the resulting `Cargo.lock` fails.
fn generate(crates: &Map<String, Value>) -> Result<String> {
    let tmp = tempfile::tempdir().map_err(err)?;
    let dir = tmp.path();
    let manifest = manifest_for(crates);
    // Provide an empty library target so Cargo recognizes a valid package
    // without exposing any bridge code or build script to resolution.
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

/// Restores a previously pinned `Cargo.lock` and its SHA-256 digest when valid.
///
/// Called during dependency graph resolution (`Graph::resolve`) after checking
/// for an embedded `ffi/Cargo.lock`. If `inputs` already records a
/// `cargo_lock_sha256` or its `rust_crates` specification differs from `old`,
/// the previous lock is left unused.
///
/// # Arguments
/// * `inputs` - Mutable FFI lock entry for the current package (destined for
///   `lock["ffi_lock"][id]` or `lock["dev_bundles"][id]["ffi_lock"]`).
/// * `old` - Corresponding FFI lock entry from the prior lockfile.
/// * `locked` - When `true`, enforces strict lockfile integrity and requires a
///   pinned lock whenever `inputs["rust_crates"]` is non-empty.
///
/// # Returns
/// `Ok(())` if the lock was already pinned, dependency inputs changed, a prior
/// lock was verified and copied into `inputs`, or unlocked mode permits a
/// missing or corrupted lock to be regenerated later by `bf lock`.
///
/// # Errors
/// Returns an error if `locked` is `true` and either:
/// - the stored `old["cargo_lock"]` text does not match `old["cargo_lock_sha256"]`, or
/// - no prior `cargo_lock` exists for a package declaring non-empty `rust_crates`.
pub(super) fn restore(inputs: &mut Value, old: &Value, locked: bool) -> Result<()> {
    // Preserve any digest already computed (e.g., from a bundled ffi/Cargo.lock)
    // and avoid reusing a lockfile whose declared crate specs have changed.
    if inputs.get("cargo_lock_sha256").is_some() || inputs["rust_crates"] != old["rust_crates"] {
        return Ok(());
    }
    if let Some(s) = old["cargo_lock"].as_str() {
        let digest = sha(s.as_bytes());
        if old["cargo_lock_sha256"] != digest {
            // In unlocked mode, ignore tampered/stale locks so `bf lock` can regenerate them.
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

/// Extends [`Graph`] with isolated Cargo lockfile pinning for FFI dependencies.
impl Graph {
    /// Generates and records `Cargo.lock` pins for packages with Rust FFI crates.
    ///
    /// Iterates over every package in `self.packages` that declares non-empty
    /// `ffi.rust_crates` and does not ship its own `ffi/Cargo.lock`, runs
    /// [`generate`] in isolation, and writes both `cargo_lock` and
    /// `cargo_lock_sha256` into `self.lock`.
    ///
    /// This method should only be invoked during unlocked `bf lock`; auditing and
    /// `--locked` workflows must never call Cargo.
    ///
    /// # Returns
    /// `Ok(())` once all eligible packages have been pinned.
    ///
    /// # Side Effects
    /// Spawns `cargo generate-lockfile` once per eligible package and mutates
    /// `self.lock` in place under either `ffi_lock[id]` (production bundles) or
    /// `dev_bundles[id]["ffi_lock"]` (dev-only bundles).
    ///
    /// # Errors
    /// Propagates any error returned by [`generate`].
    pub fn pin_cargo(&mut self) -> Result<()> {
        for (id, p) in &self.packages {
            let crates = &p.manifest.ffi.rust_crates;
            // Packages bundling ffi/Cargo.lock already have their digest recorded
            // during resolution and must not be re-resolved by Cargo.
            if crates.is_empty() || p.files.contains_key("ffi/Cargo.lock") {
                continue;
            }
            // Select the same lockfile slot populated by Graph::resolve.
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

/// Synthesizes a standalone, data-only `Cargo.toml` for a package's Rust FFI crates.
///
/// The emitted manifest defines a minimal `blowfish-ffi` package (edition 2024)
/// with an empty `[workspace]` table so Cargo never attaches to an enclosing
/// workspace. It is reused for isolated lock generation, package staging, and
/// bridge compilation (which passes an empty map as a baseline manifest).
///
/// # Arguments
/// * `crates` - Map of crate names to dependency specifications. Each value must
///   be either a version string (e.g., `"1.0"`) or a JSON object containing a
///   string `"version"` field and optional `"features"` and `"default_features"`
///   fields.
///
/// # Returns
/// The rendered `Cargo.toml` contents.
///
/// # Panics
/// Panics if any dependency entry is neither a JSON string nor an object whose
/// `"version"` field is a JSON string.
pub fn manifest_for(crates: &Map<String, Value>) -> String {
    // An empty [workspace] table detaches this manifest from any parent workspace.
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
        // Bundle manifests spell this key with an underscore; Cargo expects a hyphen.
        if let Some(v) = dep.get("default_features") {
            manifest.push_str(&format!("default-features={v}\n"))
        }
    }
    manifest
}
