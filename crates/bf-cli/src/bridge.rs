//! Foreign-function symbol loading and Rust bridge compilation.
//! - `extern "C"` imports bind directly to C ABI symbols (dynamic libraries via
//!   `libloading`, or static archives linked into a temporary shared library
//!   using the bundled linker without Cargo).
//! - `extern "rust"` imports synthesize an isolated Cargo shim crate per package.
use super::*;
use abi::Emitter;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn has_rust_imports(ir: &IrModule) -> bool {
    ir.functions
        .iter()
        .any(|f| f.foreign.as_ref().is_some_and(|e| !e.export && e.source.is_some()))
}

fn package_dir_for_module(root: Option<&Path>, module: &str) -> PathBuf {
    if let Some(root) = root {
        let prefix = module.split("::").next().unwrap();
        if prefix.starts_with("bf_bundle_") {
            root.join(prefix)
        } else {
            root.join(fs::read_to_string(root.join("root")).unwrap_or_default())
        }
    } else {
        PathBuf::new()
    }
}

fn bindings_root(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|p| p.ends_with("src"))
        .and_then(Path::parent)
        .map(|p| p.join("bindings"))
        .filter(|p| p.join("root").is_file())
}

fn groups_filtered(path: &Path, ir: &IrModule, rust_only: bool) -> BTreeMap<PathBuf, Vec<usize>> {
    let root = bindings_root(path);
    let mut groups = BTreeMap::<PathBuf, Vec<usize>>::new();
    for (i, f) in ir.functions.iter().enumerate() {
        let Some(ext) = &f.foreign else { continue };
        if ext.export || (ext.source.is_some() != rust_only) {
            continue;
        }
        let dir = package_dir_for_module(root.as_deref(), &f.module);
        groups.entry(dir).or_default().push(i);
    }
    groups
}

/// Collects all local C library files and system library names declared in `ffi.c_libs`
/// across all packages participating in `ir`.
pub fn resolve_c_libs(path: &Path, ir: &IrModule) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    let root = bindings_root(path);
    let mut packages = BTreeSet::<PathBuf>::new();
    for f in &ir.functions {
        if f.foreign.is_some() {
            let dir = package_dir_for_module(root.as_deref(), &f.module);
            if !dir.as_os_str().is_empty() {
                packages.insert(dir);
            }
        }
    }
    if let Some(r) = &root
        && let Ok(root_pkg) = fs::read_to_string(r.join("root"))
    {
        let p = r.join(root_pkg.trim());
        if p.is_dir() {
            packages.insert(p);
        }
    }

    let mut local_files = Vec::new();
    let mut seen_files = BTreeSet::new();
    let mut system_libs = Vec::new();
    let mut seen_sys = BTreeSet::new();

    for pkg in packages {
        let manifest_path = pkg.join("bundle.json");
        if !manifest_path.is_file() {
            continue;
        }
        let meta: Value = serde_json::from_slice(&fs::read(&manifest_path).map_err(err)?)
            .map_err(err)?;
        if let Some(libs) = meta["ffi"]["c_libs"].as_array() {
            for lib in libs {
                let name = lib.as_str().ok_or("invalid C library entry")?;
                let file = pkg.join("source").join(name);
                if file.is_file() {
                    if seen_files.insert(file.clone()) {
                        local_files.push(file);
                    }
                } else if name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
                {
                    if seen_sys.insert(name.to_owned()) {
                        system_libs.push(name.to_owned());
                    }
                } else {
                    return Err(format!("missing C library {name}"));
                }
            }
        }
    }
    Ok((local_files, system_libs))
}

fn is_dynamic_lib(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext.as_str(), "dll" | "so" | "dylib")
        || path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains(".so."))
}

struct Product {
    system_libs: Vec<String>,
    _dir: tempfile::TempDir,
    path: PathBuf,
    init: String,
}

fn compile(
    package: &Path,
    ir: &IrModule,
    indices: &[usize],
    aot: bool,
    release: bool,
) -> Result<Product, String> {
    let temp = tempfile::tempdir().map_err(err)?;
    let dir = temp.path();
    let mut manifest = bf_bundle::manifest_for(&BTreeMap::new());
    let mut meta = Value::Null;
    if !package.as_os_str().is_empty() {
        manifest = fs::read_to_string(package.join("Cargo.toml")).map_err(err)?;
        meta = serde_json::from_slice(&fs::read(package.join("bundle.json")).map_err(err)?)
            .map_err(err)?;
        if package.join("Cargo.lock").exists() {
            fs::copy(package.join("Cargo.lock"), dir.join("Cargo.lock")).map_err(err)?;
        }
    }
    let hash =
        bf_bundle::sha(format!("{}:{}:{}", meta["name"], meta["version"], indices[0]).as_bytes())
            [..16]
            .to_string();
    let mut key = bf_bundle::cache::Key::new();
    key.add([release as u8, aot as u8]);
    key.add(&manifest);
    key.add(fs::read(dir.join("Cargo.lock")).unwrap_or_default());
    key.add(
        Command::new("rustc")
            .arg("-vV")
            .output()
            .map_err(err)?
            .stdout,
    );
    for var in [
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_TARGET",
        "RUSTUP_TOOLCHAIN",
        "RUSTC",
    ] {
        key.add(std::env::var_os(var).unwrap_or_default().as_encoded_bytes());
    }
    let mut system_libs = Vec::new();
    let mut emitter = Emitter::new(ir);
    let ffi = &meta["ffi"];
    let mut build = String::from("const _: &str=env!(\"BF_GENERATED_ROOT\");fn main(){\n");
    if let Some(libs) = ffi["c_libs"].as_array() {
        for (i, lib) in libs.iter().enumerate() {
            let name = lib.as_str().ok_or("invalid C library")?;
            let path = package.join("source").join(name);
            let lib = if path.is_file() {
                let local = format!("bf_c_{i}");
                let file = if cfg!(windows) {
                    format!("{local}.lib")
                } else {
                    format!("lib{local}.a")
                };
                key.add(fs::read(&path).map_err(err)?);
                fs::copy(path, dir.join(file)).map_err(err)?;
                writeln!(build,"println!(\"cargo:rustc-link-search=native={{}}\",env!(\"CARGO_MANIFEST_DIR\"));").unwrap();
                format!("static={local}")
            } else if name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            {
                system_libs.push(name.to_owned());
                name.to_owned()
            } else {
                return Err(format!("missing C library {name}"));
            };
            writeln!(build, "println!(\"cargo:rustc-link-lib={lib}\");").unwrap();
        }
    }
    build.push('}');
    key.add(&build);
    fs::write(dir.join("build.rs"), build).map_err(err)?;
    if let Some(file) = ffi["rust_bridge"].as_str() {
        fn copy_tree(
            src: &Path,
            dst: &Path,
            key: &mut bf_bundle::cache::Key,
        ) -> Result<(), String> {
            fs::create_dir_all(dst).map_err(err)?;
            let mut entries = fs::read_dir(src)
                .map_err(err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(err)?;
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let target = dst.join(e.file_name());
                key.add(e.file_name().as_encoded_bytes());
                if e.file_type().map_err(err)?.is_dir() {
                    key.add("dir");
                    copy_tree(&e.path(), &target, key)?;
                    key.add("end");
                } else {
                    let bytes = fs::read(e.path()).map_err(err)?;
                    key.add("file");
                    key.add(&bytes);
                    fs::write(target, bytes).map_err(err)?;
                }
            }
            Ok(())
        }
        copy_tree(&package.join("source"), &dir.join("source"), &mut key)?;
        let bridge = Path::new("source").join(file);
        writeln!(emitter.code, "#[path={bridge:?}] pub mod bf_bridge_{hash};").unwrap();
    }
    let init = if aot {
        format!("__bf_ffi_init_{hash}")
    } else {
        "__bf_ffi_init".into()
    };
    writeln!(emitter.code,"#[unsafe(no_mangle)] pub unsafe extern \"C\" fn {init}(v:*const BfRtVtable){{let _=API.set(unsafe{{*v}});}}").unwrap();
    for &i in indices {
        if let Some(src) = &ir.functions[i].foreign.as_ref().unwrap().source {
            if src == "bridge" && !ffi["rust_bridge"].is_string() {
                return Err("extern rust from bridge needs ffi.rust_bridge".into());
            }
            if src != "bridge"
                && ffi["rust_crates"].get(src).is_none()
                && !matches!(src.as_str(), "std" | "core")
            {
                return Err(format!("undeclared ffi.rust_crates entry for {src}"));
            }
        }
        emitter.import(i, &hash)?;
    }
    let library = format!("blowfish_ffi_{hash}");
    let kind = if aot { "staticlib" } else { "cdylib" };
    manifest.push_str(&format!(
        "[lib]\nname='{library}'\npath='lib.rs'\ncrate-type=['{kind}']\n[profile.dev]\ndebug=0\n"
    ));
    key.add(&manifest);
    key.add(&emitter.code);
    fs::write(dir.join("Cargo.toml"), manifest).map_err(err)?;
    fs::write(dir.join("lib.rs"),format!("#![allow(dead_code,unused_variables,unused_mut,unused_parens,unsafe_op_in_unsafe_fn)]\nconst _: &str=env!(\"BF_GENERATED_ROOT\");\n{}",emitter.code)).map_err(err)?;
    let file = if aot {
        if cfg!(windows) {
            format!("{library}.lib")
        } else {
            format!("lib{library}.a")
        }
    } else {
        format!(
            "{}{library}{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        )
    };
    let offline = ffi["rust_crates"].as_object().is_none_or(|o| o.is_empty());
    let pinned = offline || dir.join("Cargo.lock").exists();
    let cache = key.entry("ffi");
    let path = if let Some(bytes) = pinned.then(|| cache.read()).flatten() {
        let path = dir.join(&file);
        fs::write(&path, bytes).map_err(err)?;
        path
    } else {
        let path = native::cargo(dir, release, &file, offline)?;
        if pinned {
            cache.publish(&fs::read(&path).map_err(err)?)
        }
        path
    };
    Ok(Product {
        system_libs,
        _dir: temp,
        path,
        init,
    })
}

/// Dev-only fallback for JIT loading static C archives when the bundled linker
/// cannot link an MSVC-built staticlib (e.g. a Rust `staticlib` in workspace tests).
fn compile_c_static_for_jit_cargo(
    static_files: &[PathBuf],
    system_libs: &[String],
    symbols: &[String],
) -> Result<(libloading::Library, tempfile::TempDir), String> {
    let temp = tempfile::tempdir().map_err(err)?;
    let dir = temp.path();
    let mut build = String::from("const _: &str = env!(\"BF_GENERATED_ROOT\");\nfn main() {\n");
    writeln!(
        build,
        "println!(\"cargo:rustc-link-search=native={{}}\", env!(\"CARGO_MANIFEST_DIR\"));"
    )
    .unwrap();
    for (i, p) in static_files.iter().enumerate() {
        let local = format!("bf_cjit_{i}");
        let file = if cfg!(windows) {
            format!("{local}.lib")
        } else {
            format!("lib{local}.a")
        };
        fs::copy(p, dir.join(&file)).map_err(err)?;
        writeln!(build, "println!(\"cargo:rustc-link-lib=static={local}\");").unwrap();
    }
    for s in system_libs {
        writeln!(build, "println!(\"cargo:rustc-link-lib={s}\");").unwrap();
    }
    build.push('}');
    fs::write(dir.join("build.rs"), build).map_err(err)?;

    let mut lib_rs = String::from("const _: &str = env!(\"BF_GENERATED_ROOT\");\n");
    writeln!(lib_rs, "unsafe extern \"C\" {{").unwrap();
    for sym in symbols {
        writeln!(lib_rs, "    fn {sym}();").unwrap();
    }
    writeln!(lib_rs, "}}").unwrap();
    writeln!(
        lib_rs,
        "#[unsafe(no_mangle)] pub extern \"C\" fn __bf_cjit_keep() -> usize {{ let mut x = 0usize;"
    )
    .unwrap();
    for sym in symbols {
        writeln!(lib_rs, "    x ^= ({sym} as *const ()) as usize;").unwrap();
    }
    writeln!(lib_rs, "    x\n}}").unwrap();
    if cfg!(windows) {
        let mut def = String::from("EXPORTS\n");
        for sym in symbols {
            writeln!(def, "  {sym}").unwrap();
        }
        fs::write(dir.join("exports.def"), def).map_err(err)?;
        // Re-append DEF flag to build.rs for MSVC/GNU export table.
        let mut b = fs::read_to_string(dir.join("build.rs")).map_err(err)?;
        b.pop(); // remove trailing '}'
        writeln!(
            b,
            "println!(\"cargo:rustc-cdylib-link-arg=/DEF:{{}}/exports.def\", env!(\"CARGO_MANIFEST_DIR\"));"
        )
        .unwrap();
        b.push('}');
        fs::write(dir.join("build.rs"), b).map_err(err)?;
    }
    fs::write(dir.join("lib.rs"), lib_rs).map_err(err)?;

    let manifest = "[package]\nname='bf_cjit'\nversion='0.0.0'\nedition='2024'\n[workspace]\n[lib]\nname='bf_cjit'\npath='lib.rs'\ncrate-type=['cdylib']\n[profile.dev]\ndebug=0\n";
    fs::write(dir.join("Cargo.toml"), manifest).map_err(err)?;
    let out_name = format!(
        "{}bf_cjit{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let dylib = native::cargo(dir, false, &out_name, true)?;
    let lib = unsafe { libloading::Library::new(&dylib).map_err(err)? };
    Ok((lib, temp))
}

fn try_open_system_lib(name: &str) -> Option<libloading::Library> {
    let mut candidates = vec![name.to_owned()];
    if cfg!(windows) {
        if !name.ends_with(".dll") {
            candidates.push(format!("{name}.dll"));
        }
    } else if cfg!(target_os = "macos") {
        if !name.ends_with(".dylib") {
            candidates.push(format!("lib{name}.dylib"));
        }
    } else if !name.contains(".so") {
        candidates.push(format!("lib{name}.so"));
        candidates.push(format!("lib{name}.so.6"));
    }
    for cand in candidates {
        if let Ok(lib) = unsafe { libloading::Library::new(&cand) } {
            return Some(lib);
        }
    }
    None
}

pub fn jit(path: &Path, ir: &IrModule, assembly: bool) -> Result<bf_codegen::CompiledJit, String> {
    let mut rust_libs: Vec<(libloading::Library, Product)> = Vec::new();
    let mut c_libs_guard: Vec<(libloading::Library, Option<tempfile::TempDir>)> = Vec::new();
    let mut symbols: Vec<(String, *const u8)> = Vec::new();

    // 1. Load `extern "rust"` bridge shims (if any).
    for (dir, indices) in groups_filtered(path, ir, true) {
        let product = compile(&dir, ir, &indices, false, false)?;
        unsafe {
            let lib = libloading::Library::new(&product.path).map_err(err)?;
            let init = lib
                .get::<unsafe extern "C" fn(*const bf_rt::ffi_api::BfRtVtable)>(
                    product.init.as_bytes(),
                )
                .map_err(err)?;
            init(&bf_rt::FFI_API);
            for idx in indices {
                let name = format!("__bf_import_{idx}");
                let sym = lib.get::<*const u8>(name.as_bytes()).map_err(err)?;
                symbols.push((name, *sym));
            }
            rust_libs.push((lib, product));
        }
    }

    // 2. Load `extern "C"` symbols directly (dynamic libs first, then static archives Cargo-free).
    let c_groups = groups_filtered(path, ir, false);
    if !c_groups.is_empty() {
        let mut needed: BTreeSet<String> = BTreeSet::new();
        for indices in c_groups.values() {
            for &idx in indices {
                needed.insert(ir.functions[idx].foreign.as_ref().unwrap().symbol.clone());
            }
        }

        let (local_files, system_libs) = resolve_c_libs(path, ir)?;
        let (dynamic_files, static_files): (Vec<PathBuf>, Vec<PathBuf>) =
            local_files.into_iter().partition(|p| is_dynamic_lib(p));

        let mut loaded_dyn = Vec::new();
        for f in &dynamic_files {
            loaded_dyn.push(unsafe { libloading::Library::new(f).map_err(err)? });
        }
        for s in &system_libs {
            if let Some(lib) = try_open_system_lib(s) {
                loaded_dyn.push(lib);
            }
        }

        let mut resolved = BTreeSet::new();
        for lib in loaded_dyn {
            let mut used = false;
            for sym in &needed {
                if resolved.contains(sym) {
                    continue;
                }
                if let Ok(ptr) = unsafe { lib.get::<*const u8>(sym.as_bytes()) } {
                    symbols.push((sym.clone(), *ptr));
                    resolved.insert(sym.clone());
                    used = true;
                }
            }
            if used {
                c_libs_guard.push((lib, None));
            }
        }

        let unresolved: Vec<String> = needed.difference(&resolved).cloned().collect();
        if !unresolved.is_empty() && !static_files.is_empty() {
            // Try Cargo-free linking via bundled linker first; fall back to Cargo only in dev builds.
            let linked = native::link_c_jit_dylib(&static_files, &system_libs, &unresolved)
                .or_else(|standalone_err| {
                    compile_c_static_for_jit_cargo(&static_files, &system_libs, &unresolved)
                        .map_err(|_| standalone_err)
                })?;
            let (lib, temp) = linked;
            for sym in &unresolved {
                let ptr = unsafe {
                    lib.get::<*const u8>(sym.as_bytes())
                        .map_err(|e| format!("missing C symbol `{sym}`: {e}"))?
                };
                symbols.push((sym.clone(), *ptr));
                resolved.insert(sym.clone());
            }
            c_libs_guard.push((lib, Some(temp)));
        }
    }

    let guard: Box<dyn Send + Sync> = Box::new((rust_libs, c_libs_guard));
    unsafe { bf_codegen::compile_with_assembly(ir, &symbols, guard, assembly) }
}

pub fn native_source(
    path: &Path,
    ir: &IrModule,
    out: &Path,
    release: bool,
) -> Result<(String, String), String> {
    let has_rust = has_rust_imports(ir);
    let mut emitter = Emitter::new(ir);
    emitter.code = format!("use bf_rt::ffi_api::*;\n{}", abi::PRELUDE);

    // Exports only need Rust shims when `extern "rust"` bridges also exist in the module;
    // otherwise `bf-codegen::foreign` already exported native C ABI symbols in `program.o`.
    if has_rust {
        let mut names = BTreeSet::new();
        for (i, f) in ir.functions.iter().enumerate() {
            if let Some(ext) = &f.foreign
                && ext.export
            {
                if !names.insert(&ext.symbol)
                    || ext.symbol.starts_with("bf_rt_")
                    || ext.symbol.starts_with("__bf_")
                {
                    return Err(format!("duplicate or reserved export {}", ext.symbol));
                }
                emitter.export(i);
            }
        }
    }

    let mut init = String::from("fn init_bridges(){let _=API.set(bf_rt::FFI_API);");
    let mut link = String::new();
    for (dir, indices) in groups_filtered(path, ir, true) {
        let product = compile(&dir, ir, &indices, true, release)?;
        let name = &product.init;
        let file = if cfg!(windows) {
            format!("{name}.lib")
        } else {
            format!("lib{name}.a")
        };
        fs::copy(&product.path, out.join(&file)).map_err(err)?;
        writeln!(link,"println!(\"cargo:rustc-link-search=native={{}}\",env!(\"CARGO_MANIFEST_DIR\"));println!(\"cargo:rustc-link-lib=static={name}\");").unwrap();
        for lib in product.system_libs {
            writeln!(link, "println!(\"cargo:rustc-link-lib={lib}\");").unwrap();
        }
        writeln!(init,"unsafe extern \"C\" {{fn {name}(v:*const BfRtVtable);}} unsafe{{{name}(&bf_rt::FFI_API);}}").unwrap();
    }

    // Link plain C libraries directly into the final binary without compiling a Rust shim.
    if !has_rust {
        let (local_c, sys_c) = resolve_c_libs(path, ir)?;
        for (i, p) in local_c.iter().enumerate() {
            let local = format!("bf_c_direct_{i}");
            let file = if cfg!(windows) {
                format!("{local}.lib")
            } else {
                format!("lib{local}.a")
            };
            fs::copy(p, out.join(&file)).map_err(err)?;
            writeln!(
                link,
                "println!(\"cargo:rustc-link-search=native={{}}\",env!(\"CARGO_MANIFEST_DIR\"));println!(\"cargo:rustc-link-lib=static={local}\");"
            )
            .unwrap();
        }
        for s in sys_c {
            writeln!(link, "println!(\"cargo:rustc-link-lib={s}\");").unwrap();
        }
    }

    init.push('}');
    emitter.code += &init;
    Ok((emitter.code, link))
}
