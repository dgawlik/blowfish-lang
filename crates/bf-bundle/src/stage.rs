//! Isolated source-tree staging for resolved bundle dependency graphs.
//!
//! Materializes a [`Graph`] into a self-contained temporary directory that can
//! be shared directly with the Blowfish module loader, native linker, and test
//! worker subprocesses without modifying source directories or executing any
//! bundle code.
//!
//! Each resolved package identity (`<name>@<version>`) receives a single unique
//! module prefix (`bf_bundle_<i>`) rather than one per dependency edge, allowing
//! multiple SemVer-incompatible versions of the same package to coexist in the
//! staged tree without colliding:
//!
//! - `src/bf_bundle_<i>.bf` and `src/bf_bundle_<i>/...` hold rewritten `.bf`
//!   sources for each package.
//! - `src/bf_tests/...` holds rewritten `*_test.bf` files collected from the
//!   root package's test directory when `tests` is enabled.
//! - `bindings/bf_bundle_<i>/` isolates each package's `bundle.json`, synthesized
//!   `Cargo.toml` (via [`manifest_for`]), optional `Cargo.lock`, and `source/`
//!   directory containing `.rs` files and declared `ffi.c_libs`.
//! - `bindings/root` records the root package's assigned module prefix.
//!
//! Key exports: [`Stage`] (re-exported at the crate root) and [`Graph::stage`].

use super::*;
use bf_diagnostics::{DiagnosticBag, SourceDb};
use bf_syntax::token::TokenKind::*;

/// Isolated staged source tree shared with the module loader and test subprocesses.
///
/// The underlying [`tempfile::TempDir`] is owned privately by this struct so
/// the staged directory remains immutable on disk for as long as the compiler,
/// linker, or spawned test workers hold references to it, and is deleted
/// automatically when `Stage` is dropped.
///
/// Produced by [`Graph::stage`] and assign-once mapped with one module prefix
/// per resolved package identity, not per dependency edge.
pub struct Stage {
    /// Owning handle to the temporary root directory; dropped to clean up all
    /// staged `src/` and `bindings/` artifacts.
    _dir: tempfile::TempDir,
    /// Path inside the staged tree to compile or test: the root package's
    /// rewritten entry `.bf` file for normal runs, or the `src/bf_tests`
    /// directory when staged with `tests = true`.
    pub entry: PathBuf,
    /// Relative test directory path declared by the root package manifest
    /// (defaults to `"tests"` via [`Manifest::test_dir`]).
    pub test_dir: PathBuf,
}

impl Graph {
    /// Materializes this resolved dependency graph into a fresh temporary [`Stage`].
    ///
    /// For every package in [`Self::packages`], this method:
    /// 1. Writes isolated FFI metadata and sources under `bindings/bf_bundle_<i>/`
    ///    (`bundle.json`, synthesized `Cargo.toml`, pinned `Cargo.lock`, `.rs`
    ///    files, and declared `ffi.c_libs`). For the root package, writes its
    ///    prefix to `bindings/root`.
    /// 2. Copies `.bf` source files under `src/` (and, when `tests` is `true`,
    ///    recursively gathers `*_test.bf` files from the root package's test
    ///    directory into `src/bf_tests/`).
    /// 3. Lexes each `.bf` file and rewrites `use` import paths in place so
    ///    dependencies, package self-imports, and internal submodules resolve
    ///    against the flat `bf_bundle_<i>` namespace without changing the local
    ///    binding name.
    ///
    /// # Arguments
    /// * `tests` - When `true`, stages the root package's `*_test.bf` files into
    ///   `src/bf_tests/`, permits importing `test.dev_dependencies` from those
    ///   test files, and sets [`Stage::entry`] to `src/bf_tests`. When `false`,
    ///   sets [`Stage::entry`] to the root package's staged entry `.bf` file.
    ///
    /// # Returns
    /// A [`Stage`] owning the populated temporary directory, its entry path, and
    /// the root package's relative test directory.
    ///
    /// # Side Effects
    /// Creates a temporary directory on disk and writes staged source files,
    /// manifests, Cargo lockfiles, and FFI assets into it.
    ///
    /// # Errors
    /// Returns an error string if:
    /// - creating directories or reading/writing files fails,
    /// - `tests` is `true` and the root package has no source directory (e.g., it
    ///   was loaded from an archive rather than a local directory),
    /// - a staged `.bf` file is not valid UTF-8 or fails lexing, or
    /// - a non-test `.bf` file attempts to `use` a dependency declared in
    ///   `test.dev_dependencies`.
    pub fn stage(&self, tests: bool) -> Result<Stage> {
        let temp = tempfile::tempdir().map_err(err)?;
        let src = temp.path().join("src");
        fs::create_dir(&src).map_err(err)?;
        // Assign one unique module prefix per resolved package identity
        // (<name>@<version>) rather than per dependency edge. Because
        // `self.packages` is a BTreeMap, numbering is deterministic.
        let names: Map<_, _> = self
            .packages
            .keys()
            .enumerate()
            .map(|(i, k)| (k, format!("bf_bundle_{i}")))
            .collect();
        // Default entry to the staged test directory; non-test runs overwrite
        // this when processing the root package's entry file.
        let mut entry = src.join("bf_tests");
        for (id, p) in &self.packages {
            let root = id == &self.root;
            let prefix = &names[id];
            // Keep each package's bridge, dependencies and lock isolated.
            // Test worker subprocesses share this immutable staging directory.
            let ffi = temp.path().join("bindings").join(prefix);
            fs::create_dir_all(&ffi).map_err(err)?;
            fs::write(ffi.join("bundle.json"), &p.files["bundle.json"]).map_err(err)?;
            fs::write(
                ffi.join("Cargo.toml"),
                manifest_for(&p.manifest.ffi.rust_crates),
            )
            .map_err(err)?;
            // Production packages record pins under `ffi_lock[id]`; dev-only
            // packages record them under `dev_bundles[id]["ffi_lock"]`.
            let pin = if self.lock["ffi_lock"].get(id).is_some() {
                &self.lock["ffi_lock"][id]
            } else {
                &self.lock["dev_bundles"][id]["ffi_lock"]
            };
            if let Some(lock) = pin["cargo_lock"].as_str() {
                fs::write(ffi.join("Cargo.lock"), lock).map_err(err)?;
            }
            // A lockfile shipped directly inside the package overrides the
            // synthesized lockfile pin written above.
            if let Some(lock) = p.files.get("ffi/Cargo.lock") {
                fs::write(ffi.join("Cargo.lock"), lock).map_err(err)?;
            }
            for (file, data) in &p.files {
                if file.ends_with(".rs") || p.manifest.ffi.c_libs.contains(file) {
                    let dest = ffi.join("source").join(file);
                    fs::create_dir_all(dest.parent().unwrap()).map_err(err)?;
                    fs::write(dest, data).map_err(err)?;
                }
            }
            if root {
                fs::write(temp.path().join("bindings/root"), prefix).map_err(err)?;
            }
            let mut files: Vec<_> = p
                .files
                .iter()
                .filter(|(s, _)| s.ends_with(".bf"))
                .map(|(s, b)| (s.clone(), b.clone(), false))
                .collect();
            if root && tests {
                fs::create_dir(&entry).map_err(err)?;
                /// Recursively collects `*_test.bf` files under `dir` into `files`.
                ///
                /// Missing directories are ignored cleanly so packages without a
                /// test directory still stage with an empty `src/bf_tests/`.
                ///
                /// # Arguments
                /// * `dir` - Filesystem directory currently being traversed.
                /// * `rel` - Slash-terminated path prefix relative to the test root.
                /// * `files` - Output list receiving `(relative_path, bytes, true)`
                ///   entries for each discovered `*_test.bf` file.
                ///
                /// # Errors
                /// Returns an error string if reading directory entries, file
                /// types, or test file contents fails.
                fn walk(
                    dir: &Path,
                    rel: &str,
                    files: &mut Vec<(String, Vec<u8>, bool)>,
                ) -> Result<()> {
                    if !dir.exists() {
                        return Ok(());
                    }
                    for e in fs::read_dir(dir).map_err(err)? {
                        let e = e.map_err(err)?;
                        let s = format!("{rel}{}", e.file_name().to_string_lossy());
                        let ty = e.file_type().map_err(err)?;
                        if ty.is_dir() {
                            walk(&e.path(), &format!("{s}/"), files)?
                        } else if ty.is_file() && s.ends_with("_test.bf") {
                            files.push((s, fs::read(e.path()).map_err(err)?, true))
                        }
                    }
                    Ok(())
                }
                walk(
                    &p.dir
                        .as_ref()
                        .ok_or("tests require a directory")?
                        .join(p.manifest.test_dir()),
                    "",
                    &mut files,
                )?;
            }
            for (path, b, test) in files {
                let dest = if test {
                    entry.join(&path)
                } else if path == p.manifest.entry() {
                    src.join(format!("{prefix}.bf"))
                } else {
                    src.join(prefix)
                        .join(path.strip_prefix("src/").unwrap_or(&path))
                };
                if root && !tests && path == p.manifest.entry() {
                    entry = dest.clone()
                }
                let mut db = SourceDb::new();
                let mut diags = DiagnosticBag::new();
                let mut text = String::from_utf8(b).map_err(err)?;
                let file = db.add_str(&path, &text);
                let ts = bf_syntax::lexer::lex(&db, file, &mut diags);
                if diags.has_errors() {
                    return Err(diags.render_all(&db));
                }
                // Iterate tokens in reverse so replacing byte spans at the end
                // of the file never invalidates spans recorded earlier.
                for (i, t) in ts.iter().enumerate().rev() {
                    if t.kind != KwUse {
                        continue;
                    }
                    let Some(first) = ts.get(i + 1) else { continue };
                    let Ident(name) = &first.kind else { continue };
                    // `std` is resolved by the runtime/loader, not staged as a bundle.
                    if name == "std" {
                        continue;
                    }
                    // Reject dev-only imports from production sources even when
                    // dev dependencies are present in the graph for test staging.
                    if !test
                        && p.manifest
                            .test
                            .dev_dependencies
                            .iter()
                            .any(|(n, d)| alias(n, d) == *name)
                        && p.deps.contains_key(name)
                    {
                        return Err(format!(
                            "development dependency {name} is only available to tests"
                        ));
                    }
                    // Rewrite the root import segment in precedence order:
                    // 1. Declared dependency alias -> dependency's staged prefix.
                    // 2. Self-import (sanitized package name in tests, or entry
                    //    file stem anywhere) -> this package's staged prefix.
                    // 3. Otherwise -> submodule inside this package's prefix.
                    let replacement = if let Some(dep) = p.deps.get(name) {
                        names[dep].clone()
                    } else if (test
                        && name
                            == &p
                                .manifest
                                .name
                                .split('/')
                                .next_back()
                                .unwrap()
                                .replace('-', "_"))
                        || name
                            == p.manifest
                                .entry()
                                .rsplit('/')
                                .next()
                                .unwrap()
                                .trim_end_matches(".bf")
                    {
                        prefix.clone()
                    } else {
                        format!("{prefix}::{name}")
                    };
                    // Preserve the original local binding name when importing a
                    // bare root identifier without a `::` path or explicit `as`.
                    let alias =
                        if !matches!(ts.get(i + 2).map(|t| &t.kind), Some(ColonColon | KwAs)) {
                            format!(" as {name}")
                        } else {
                            String::new()
                        };
                    text.replace_range(
                        first.span.start..first.span.end,
                        &format!("{replacement}{alias}"),
                    );
                }
                fs::create_dir_all(dest.parent().unwrap()).map_err(err)?;
                fs::write(dest, text).map_err(err)?;
            }
        }
        Ok(Stage {
            _dir: temp,
            entry,
            test_dir: PathBuf::from(self.packages[&self.root].manifest.test_dir()),
        })
    }
}
