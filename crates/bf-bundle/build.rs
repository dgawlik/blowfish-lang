//! Invalidate cached lowering even for local compiler edits between releases.
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
fn hash_source(path: &Path, h: &mut Sha256) {
    println!("cargo:rerun-if-changed={}", path.display());
    if path.is_dir() {
        let mut files = fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        files.sort();
        for f in files {
            hash_source(&f, h)
        }
    } else {
        h.update(path.to_string_lossy().as_bytes());
        h.update(Sha256::digest(fs::read(path).unwrap()));
    }
}
fn main() {
    let mut h = Sha256::new();
    for p in ["../../Cargo.lock", "../../Cargo.toml", "build.rs"] {
        hash_source(Path::new(p), &mut h)
    }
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
