//! Native link driver. Cargo invokes the host's configured linker and
//! packages the Cranelift object with the same runtime used by the JIT.
use super::*;
use std::process::Command;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Ordinary programs only need the matching startup archive and linker.
/// Use absolute paths throughout so neither PATH nor the current project
/// selects a linker or supplies an implicit library search directory.
fn link_standalone(runtime: &Path, dir: &Path, out: &Path) -> Result<(), String> {
    let exe = dir.join(if cfg!(windows) { "app.exe" } else { "app" });
    let mut ld = Command::new(runtime.join(if cfg!(windows) { "rust-lld.exe" } else { "zig" }));
    ld.current_dir(dir);
    if cfg!(target_os = "macos") {
        // Zig's Mach-O linker uses its bundled libSystem stub. No SDK,
        // compiler runtime, or host architecture detection is required.
        let target = if cfg!(target_arch = "aarch64") {
            "aarch64-macos.11.0"
        } else {
            "x86_64-macos.11.0"
        };
        ld.args([
            "build-exe",
            "-O",
            "ReleaseFast",
            "-target",
            target,
            "-lc",
            "-fno-compiler-rt",
            "-fno-ubsan-rt",
            "--zig-lib-dir",
        ])
        .arg(runtime.join("lib"))
        .args(["-femit-bin=app", "program.o"])
        .arg(runtime.join("libbf_standalone.a"));
    } else if cfg!(windows) {
        let machine = if cfg!(target_arch = "aarch64") {
            "arm64pe"
        } else {
            "i386pep"
        };
        ld.args([
            "-flavor",
            "gnu",
            "-m",
            machine,
            "-Bstatic",
            "--no-insert-timestamp",
        ])
        .arg(runtime.join("crt2.o"))
        .arg(runtime.join("crtbegin.o"));
    } else {
        ld.args([
            "ld.lld",
            "-static",
            "-pie",
            "--no-dynamic-linker",
            "-z",
            "noexecstack",
        ])
        .arg(runtime.join("rcrt1.o"))
        .arg(runtime.join("crti.o"))
        .arg(runtime.join("crtbeginS.o"));
    }
    if !cfg!(target_os = "macos") {
        ld.args(["--gc-sections", "-s", "-o"])
            .arg(&exe)
            .arg("program.o")
            .arg(runtime.join("libbf_standalone.a"));
        if cfg!(windows) {
            ld.arg("-L")
                .arg(runtime)
                .args([
                    "-lmingw32",
                    "-lbuiltins",
                    "-lunwind",
                    "-lmoldname",
                    "-lmingwex",
                    "-lmsvcrt",
                    "-ladvapi32",
                    "-lshell32",
                    "-luser32",
                    "-lkernel32",
                    "-lntdll",
                    "-lws2_32",
                    "-lbcrypt",
                    "-lbcryptprimitives",
                    "-luserenv",
                    "-lsynchronization",
                ])
                .arg(runtime.join("crtend.o"));
        } else {
            for file in ["libunwind.a", "libc.a", "crtendS.o", "crtn.o"] {
                ld.arg(runtime.join(file));
            }
        }
    }
    let result = ld
        .output()
        .map_err(|e| format!("cannot start bundled linker: {e}"))?;
    if !result.status.success() {
        return Err(format!(
            "native link failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    fs::copy(exe, out).map_err(err)?;
    Ok(())
}
pub fn object(
    db: &SourceDb,
    ir: &IrModule,
    release: bool,
    checked: bool,
) -> Result<bf_codegen::NativeObject, String> {
    let mut key = bf_bundle::cache::Key::new();
    key.add(bf_codegen::object_target(ir, release)?);
    key.add([
        release as u8,
        checked as u8,
        std::env::var_os("BF_STRIP_DOCS").is_some() as u8,
    ]);
    for source in db.sources() {
        key.add(source)
    }
    // Includes concrete instantiations and every reachable dependency.
    key.add(serde_json::to_vec(ir).map_err(err)?);
    let cached = key.entry("objects");
    if let Some(obj) = cached.read().and_then(|b| serde_json::from_slice(&b).ok()) {
        return Ok(obj);
    }
    let obj = bf_codegen::compile_object(ir, release)?;
    cached.publish(&serde_json::to_vec(&obj).map_err(err)?);
    Ok(obj)
}
pub fn build(args: &[String]) -> Result<ExitCode, String> {
    let mut input = None;
    let mut output = None;
    let mut release = false;
    let mut checked = None;
    let mut library = false;
    let mut locked = false;
    let mut emit = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--staticlib" => library = true,
            "--locked" => locked = true,
            "--release" => release = true,
            "--checked-overflow" => checked = Some(true),
            "--no-checked-overflow" => checked = Some(false),
            "-o" => {
                output = Some(PathBuf::from(
                    it.next()
                        .filter(|v| !v.starts_with('-'))
                        .ok_or("missing output path")?,
                ))
            }
            "--emit" => emit.extend(it.next().ok_or("missing emit stage")?.split(',')),
            s if s.starts_with("--emit=") => emit.extend(s[7..].split(',')),
            s if !s.starts_with('-') && input.is_none() => input = Some(PathBuf::from(s)),
            _ => return Err(format!("invalid build argument {a}")),
        }
    }
    if let Some(st) = emit
        .iter()
        .find(|&&s| !matches!(s, "obj" | "o" | "ast" | "hir" | "perceus" | "clif" | "asm"))
    {
        return Err(format!("invalid emit stage {st}"));
    }
    let path = input.unwrap_or_else(|| PathBuf::from("."));
    let stage = bundles::prepare_build(&path, locked, library)?;
    let source = stage.as_ref().map_or(path.as_path(), |s| &s.entry);
    let (db, diags, p) = compile_file(source, checked.unwrap_or(!release))?;
    if !diags.items().is_empty() {
        eprint!("{}", diags.render_all(&db))
    }
    if !library && p.ir.main_fn.is_none() {
        return Err("executable requires main".into());
    }
    let native = object(&db, &p.ir, release, checked.unwrap_or(!release))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("out");
    let out = output.unwrap_or_else(|| {
        PathBuf::from(if library {
            format!(
                "{}{stem}{}",
                std::env::consts::DLL_PREFIX,
                if cfg!(windows) { ".lib" } else { ".a" }
            )
        } else {
            format!("{stem}{}", std::env::consts::EXE_SUFFIX)
        })
    });
    for st in emit {
        let bytes = match st {
            "obj" | "o" => native.object.clone(),
            "ast" => bf_syntax::ast::format_program(&p.ast, None).into_bytes(),
            "hir" => bf_hir::format_program(&p.hir, None).into_bytes(),
            "perceus" => bf_ir::format_module(&p.ir, None).into_bytes(),
            "asm" => format_clif(&native.clif, "asm", None).into_bytes(),
            "clif" => format_clif(&native.clif, "post-opt", None).into_bytes(),
            _ => return Err(format!("invalid emit stage {st}")),
        };
        fs::write(out.with_extension(st), bytes).map_err(err)?;
    }
    let tmp = tempfile::tempdir().map_err(err)?;
    let dir = tmp.path();
    fs::write(dir.join("program.o"), native.object).map_err(err)?;
    let runtime = std::env::current_exe()
        .map_err(err)?
        .with_file_name("runtime");
    if !library
        && p.ir.functions.iter().all(|f| f.foreign.is_none())
        && runtime.join("libbf_standalone.a").is_file()
    {
        link_standalone(&runtime, dir, &out)?;
        return Ok(ExitCode::SUCCESS);
    }
    fs::write(dir.join("metadata.json"), native.metadata).map_err(err)?;
    // Installed toolchains carry the Rust runtime and its locked dependencies
    // beside bf. A development build can use the original workspace directly.
    let rt = if runtime.join("Cargo.lock").is_file() {
        fs::copy(runtime.join("Cargo.lock"), dir.join("Cargo.lock")).map_err(err)?;
        let vendor = runtime.join("vendor");
        fs::create_dir(dir.join(".cargo")).map_err(err)?;
        fs::write(
            dir.join(".cargo/config.toml"),
            format!("[source.crates-io]\nreplace-with='bundled'\n[source.bundled]\ndirectory={vendor:?}\n"),
        ).map_err(err)?;
        runtime.join("crates/bf-rt")
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("bf-rt")
    };
    let target = if library {
        "[lib]\npath='program.rs'\ncrate-type=['staticlib']"
    } else {
        "[[bin]]\nname='bf_program'\npath='program.rs'"
    };
    let manifest = format!(
        "[package]\nname='bf_program'\nversion='0.0.0'\nedition='2024'\n[workspace]\n{target}\n[dependencies.bf-rt]\npath={rt:?}\n[build-dependencies]\ncc='1'\n[profile.dev]\ndebug=0\n"
    );
    fs::write(dir.join("Cargo.toml"), manifest).map_err(err)?;
    let (ffi, links) = bridge::native_source(source, &p.ir, dir, release)?;
    fs::write(dir.join("build.rs"),format!(r#"const _: &str=env!("BF_GENERATED_ROOT"); fn main(){{ cc::Build::new().object("program.o").compile("bf_native_code"); {links} }}"#)).map_err(err)?;
    let mut source = String::from(
        r#"
const _: &str=env!("BF_GENERATED_ROOT");
#[unsafe(no_mangle)]
pub extern "C" fn bf_native_descriptor(index:usize)->usize{
 static TABLE:std::sync::OnceLock<bf_rt::arena::NativeDescriptors>=std::sync::OnceLock::new();
 TABLE.get_or_init(||bf_rt::arena::NativeDescriptors::load(include_bytes!("metadata.json"))).get(index)
}
"#,
    );
    source.push_str(&ffi);
    if !library {
        source.push_str(
            r#"
unsafe extern "C" { fn bf_main_trampoline()->i32; }
fn main(){
 bf_rt::bf_rt_init();init_bridges();
 bf_rt::set_args(&std::env::args().skip(1).collect::<Vec<_>>());
 std::process::exit(unsafe{bf_main_trampoline()});
}
"#,
        )
    }
    fs::write(dir.join("program.rs"), source).map_err(err)?;
    let file = if library {
        if cfg!(windows) {
            "bf_program.lib"
        } else {
            "libbf_program.a"
        }
    } else if cfg!(windows) {
        "bf_program.exe"
    } else {
        "bf_program"
    };
    let product = cargo(dir, release, file, true)?;
    fs::copy(product, &out).map_err(err)?;
    Ok(ExitCode::SUCCESS)
}

// Keep dependencies warm across builds. Cargo serializes writers to a
// target directory. Copy the artifact before releasing our outer lock.
pub fn cargo(dir: &Path, release: bool, file: &str, offline: bool) -> Result<PathBuf, String> {
    let cache = PathBuf::from(std::env::var_os("BF_CACHE_DIR").unwrap_or_else(|| {
        std::env::temp_dir()
            .join("blowfish-native")
            .into_os_string()
    }));
    fs::create_dir_all(&cache).map_err(err)?;
    let cache = std::path::absolute(cache).map_err(err)?;
    let lock = fs::File::create(cache.join("build.lock")).map_err(err)?;
    lock.lock().map_err(err)?;
    // Generated crates have stable package names so Cargo can reuse their
    // dependencies. Force Cargo to notice a new source root even if another
    // build finished after this one staged its files.
    let mut cmd = Command::new("cargo");
    cmd.env("BF_GENERATED_ROOT", dir);
    cmd.current_dir(dir)
        .args(["build", "--quiet", "--target-dir"])
        .arg(&cache);
    if release {
        cmd.arg("--release");
    }
    if offline {
        cmd.arg("--offline");
    }
    if dir.join("Cargo.lock").exists() {
        cmd.arg("--locked");
    }
    let result = cmd.output().map_err(err)?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).to_string());
    }
    let dst = dir.join(file);
    fs::copy(
        cache
            .join(if release { "release" } else { "debug" })
            .join(file),
        &dst,
    )
    .map_err(err)?;
    Ok(dst)
}
