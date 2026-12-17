use super::*;
use bf_diagnostics::{DiagnosticBag, SourceDb};
use bf_syntax::token::TokenKind::*;
/// Isolated source tree shared with the existing module loader and test
/// subprocesses. Assign one module prefix per resolved identity, not per edge.
pub struct Stage {
    _dir: tempfile::TempDir,
    pub entry: PathBuf,
    pub test_dir: PathBuf,
}
impl Graph {
    pub fn stage(&self, tests: bool) -> Result<Stage> {
        let temp = tempfile::tempdir().map_err(err)?;
        let src = temp.path().join("src");
        fs::create_dir(&src).map_err(err)?;
        let names: Map<_, _> = self
            .packages
            .keys()
            .enumerate()
            .map(|(i, k)| (k, format!("bf_bundle_{i}")))
            .collect();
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
            let pin = if self.lock["ffi_lock"].get(id).is_some() {
                &self.lock["ffi_lock"][id]
            } else {
                &self.lock["dev_bundles"][id]["ffi_lock"]
            };
            if let Some(lock) = pin["cargo_lock"].as_str() {
                fs::write(ffi.join("Cargo.lock"), lock).map_err(err)?;
            }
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
                for (i, t) in ts.iter().enumerate().rev() {
                    if t.kind != KwUse {
                        continue;
                    }
                    let Some(first) = ts.get(i + 1) else { continue };
                    let Ident(name) = &first.kind else { continue };
                    if name == "std" {
                        continue;
                    }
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
