//! Isolate Cargo resolution and generated symbols per resolved package.
use super::*;
use abi::Emitter;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn groups(path: &Path, ir: &IrModule) -> BTreeMap<PathBuf, Vec<usize>> {
    let root = path
        .ancestors()
        .find(|p| p.ends_with("src"))
        .and_then(Path::parent)
        .map(|p| p.join("bindings"))
        .filter(|p| p.join("root").is_file());
    let mut groups = BTreeMap::<PathBuf, Vec<usize>>::new();
    for (i, f) in ir.functions.iter().enumerate() {
        if !f.foreign.as_ref().is_some_and(|e| !e.export) {
            continue;
        }
        let dir = if let Some(root) = &root {
            let prefix = f.module.split("::").next().unwrap();
            if prefix.starts_with("bf_bundle_") {
                root.join(prefix)
            } else {
                root.join(fs::read_to_string(root.join("root")).unwrap_or_default())
            }
        } else {
            PathBuf::new()
        };
        groups.entry(dir).or_default().push(i);
    }
    groups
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
        // Preserve relative mod/include paths without hashing a random
        // staging directory. Hash helpers as well as the bridge entry.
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
    // Separate library names also disambiguate rustc's internal symbols
    // when several static archives are linked into one host.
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
pub fn jit(path: &Path, ir: &IrModule, assembly: bool) -> Result<bf_codegen::CompiledJit, String> {
    let mut libs = Vec::new();
    let mut symbols = Vec::new();
    for (dir, indices) in groups(path, ir) {
        let product = compile(&dir, ir, &indices, false, false)?;
        // The compiler controls the exact exported signatures. The lease keeps
        // the dylib loaded even after a detached worker outlives CompiledJit.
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
            libs.push((lib, product));
        }
    }
    unsafe { bf_codegen::compile_with_assembly(ir, &symbols, Box::new(libs), assembly) }
}
pub fn native_source(
    path: &Path,
    ir: &IrModule,
    out: &Path,
    release: bool,
) -> Result<(String, String), String> {
    let mut emitter = Emitter::new(ir);
    emitter.code = format!("use bf_rt::ffi_api::*;\n{}", abi::PRELUDE);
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
    let mut init = String::from("fn init_bridges(){let _=API.set(bf_rt::FFI_API);");
    let mut link = String::new();
    for (dir, indices) in groups(path, ir) {
        let product = compile(&dir, ir, &indices, true, release)?;
        let name = &product.init;
        let file = if cfg!(windows) {
            format!("{name}.lib")
        } else {
            format!("lib{name}.a")
        };
        fs::copy(&product.path, out.join(&file)).map_err(err)?;
        writeln!(link,"println!(\"cargo:rustc-link-search=native={{}}\",env!(\"CARGO_MANIFEST_DIR\"));println!(\"cargo:rustc-link-lib=static={name}\");").unwrap();
        // A Rust staticlib bundles archives, but leaves system libraries
        // for the final native link step.
        for lib in product.system_libs {
            writeln!(link, "println!(\"cargo:rustc-link-lib={lib}\");").unwrap();
        }
        writeln!(init,"unsafe extern \"C\" {{fn {name}(v:*const BfRtVtable);}} unsafe{{{name}(&bf_rt::FFI_API);}}").unwrap();
    }
    init.push('}');
    emitter.code += &init;
    Ok((emitter.code, link))
}
