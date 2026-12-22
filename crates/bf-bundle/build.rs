//! Build script that computes a deterministic compiler fingerprint (`BF_COMPILER_ID`)
//! to invalidate cached lowering even for local compiler edits between releases.
//!
//! At compile time this script hashes:
//! - the workspace root `Cargo.lock`, `Cargo.toml`, and this `build.rs`,
//! - the `Cargo.toml` and `src/` tree of every sibling crate under `crates/`, and
//! - build-configuration environment variables (`TARGET`, `PROFILE`,
//!   `CARGO_PKG_VERSION`, and `CARGO_ENCODED_RUSTFLAGS`).
//!
//! The resulting lowercase hex SHA-256 digest is exported via
//! `cargo:rustc-env=BF_COMPILER_ID=<hex>` and folded into every cache key by
//! `bf_bundle::cache::Key::new`, ensuring stale build artifacts are never reused
//! across source, dependency, target, profile, or flag changes. Each visited path
//! is also registered with `cargo:rerun-if-changed` so Cargo recomputes the digest
//! whenever a relevant input changes.

use sha2::{Digest, Sha256};
use std::{fs, path::Path};

/// Recursively registers `path` with Cargo's rerun tracking and folds it into `h`.
///
/// For directories, entries are traversed in lexicographical order so the resulting
/// digest is independent of filesystem enumeration order. For regular files, both
/// the path string and the file's SHA-256 digest are fed into `h`.
///
/// # Arguments
/// * `path` - File or directory path to track and hash.
/// * `h` - Running SHA-256 hasher accumulating the compiler fingerprint.
///
/// # Side Effects
/// Prints `cargo:rerun-if-changed=<path>` to stdout for every visited file and
/// directory.
///
/// # Panics
/// Panics if reading a directory listing or file contents fails, or if a directory
/// entry yields an I/O error.
fn hash_source(path: &Path, h: &mut Sha256) {
    println!("cargo:rerun-if-changed={}", path.display());
    if path.is_dir() {
        let mut files = fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        // Sort entries so the hash is deterministic across filesystems and OSes.
        files.sort();
        for f in files {
            hash_source(&f, h)
        }
    } else {
        // Include the path alongside a fixed-length digest so file renames change
        // the fingerprint and raw file contents cannot collide across boundaries.
        h.update(path.to_string_lossy().as_bytes());
        h.update(Sha256::digest(fs::read(path).unwrap()));
    }
}

/// Computes the `BF_COMPILER_ID` SHA-256 digest and emits it to Cargo.
///
/// Combines the workspace root manifests, this build script, every sibling crate's
/// `Cargo.toml` and `src/` directory, and the key Cargo build-configuration
/// environment variables into a single hex digest exported via
/// `cargo:rustc-env=BF_COMPILER_ID=...`.
///
/// # Panics
/// Panics if reading `..` fails, if a sibling crate entry yields an I/O error, or
/// if any hashed path (including a sibling crate's `src/` directory) cannot be read.
fn main() {
    let mut h = Sha256::new();
    for p in ["../../Cargo.lock", "../../Cargo.toml", "build.rs"] {
        hash_source(Path::new(p), &mut h)
    }
    // Discover sibling crates by manifest presence, skipping non-crate directories,
    // and sort them for a filesystem-independent hash order.
    let mut crates = fs::read_dir("..")
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("Cargo.toml").is_file())
        .collect::<Vec<_>>();
    crates.sort();
    for p in crates {
        hash_source(&p.join("Cargo.toml"), &mut h);
        hash_source(&p.join("src"), &mut h);
    }
    // Differentiate builds made from identical sources under distinct targets,
    // profiles, crate versions, or rustc flags; unset variables hash as empty.
    for k in [
        "TARGET",
        "PROFILE",
        "CARGO_PKG_VERSION",
        "CARGO_ENCODED_RUSTFLAGS",
    ] {
        h.update(std::env::var(k).unwrap_or_default())
    }
    println!("cargo:rustc-env=BF_COMPILER_ID={:x}", h.finalize());
}
