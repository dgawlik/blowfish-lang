//! Native compilation, linking, and static-library archiving driver.
//!
//! Coordinates ahead-of-time builds (`bf build`) and JIT C-archive loading
//! (`bf run` / `bf test`) using two distinct backend tiers:
//! - **Cargo-free fast path**: Ordinary executables, `--staticlib` exports,
//!   and `extern "C"` (`ffi.c_libs`) programs compile and link directly using
//!   the prebuilt runtime archives (`libbf_standalone.a` / `bf_staticlib.lib` /
//!   `libbf_staticlib.a`) and the bundled linker (`rust-lld.exe` on Windows,
//!   `zig` on Linux/macOS) located under `<exe_dir>/runtime/`.
//! - **Cargo fallback**: Programs with `extern "rust"` imports, and developer
//!   checkouts lacking a staged `runtime/` directory, synthesize a temporary
//!   Cargo crate wired to `bf-rt` and compile it via [`cargo`] against a shared
//!   target cache.
use super::*;
use std::io::Write as _;
use std::process::{Command, Stdio};

/// Converts any displayable error into a `String` for uniform error propagation.
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Returns the expected `runtime/` directory sibling to the current executable.
///
/// Bundled releases stage prebuilt runtime archives, CRT objects, the bundled
/// linker (`rust-lld.exe` or `zig`), and optionally vendored Cargo crates here.
/// Does not verify that the directory exists on disk.
///
/// # Errors
/// Returns an error if [`std::env::current_exe`] fails.
fn bundled_runtime_dir() -> Result<PathBuf, String> {
    Ok(std::env::current_exe().map_err(err)?.with_file_name("runtime"))
}

/// Links `dir/program.o` into a standalone executable using the bundled linker
/// and precompiled runtime archive (`libbf_standalone.a`), requiring no Cargo.
///
/// Selects platform-specific linker front-ends, CRT startup/teardown objects,
/// and system libraries:
/// - **macOS**: Invokes `zig build-exe` with the bundled Zig lib directory and
///   links `-lc` plus requested system libraries (disabling compiler-rt/ubsan).
/// - **Windows**: Invokes `rust-lld.exe` in GNU/MinGW flavor (`-flavor gnu`)
///   statically against `crt2.o`/`crtbegin.o`/`crtend.o` and MinGW/Win32 libs.
/// - **Linux**: Invokes `zig ld.lld` to produce a fully static PIE binary
///   (`--no-dynamic-linker -z noexecstack`) against musl/libunwind archives.
///
/// # Arguments
/// * `runtime` - Path to the staged `runtime/` directory containing the linker,
///   CRT objects, and `libbf_standalone.a`.
/// * `dir` - Temporary working directory already containing `program.o`.
/// * `out` - Final destination path for the linked executable.
/// * `local_c_libs` - Local C archive or object paths resolved from `ffi.c_libs`.
/// * `system_c_libs` - Bare system library names passed as `-l<name>`.
///
/// # Side Effects
/// Runs the bundled linker in `dir`, writes a temporary executable inside `dir`,
/// and copies the finished binary to `out`.
///
/// # Errors
/// Returns an error if the bundled linker cannot be spawned, exits non-zero
/// (including its stderr), or if copying the output binary fails.
fn link_standalone(
    runtime: &Path,
    dir: &Path,
    out: &Path,
    local_c_libs: &[PathBuf],
    system_c_libs: &[String],
) -> Result<(), String> {
    let exe = dir.join(if cfg!(windows) { "app.exe" } else { "app" });
    let mut ld = Command::new(runtime.join(if cfg!(windows) { "rust-lld.exe" } else { "zig" }));
    ld.current_dir(dir);
    if cfg!(target_os = "macos") {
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
        .args(local_c_libs)
        .arg(runtime.join("libbf_standalone.a"));
        for sys in system_c_libs {
            ld.arg(format!("-l{sys}"));
        }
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
            .args(local_c_libs)
            .arg(runtime.join("libbf_standalone.a"));
        if cfg!(windows) {
            ld.arg("-L").arg(runtime);
            for sys in system_c_libs {
                ld.arg(format!("-l{sys}"));
            }
            ld.args([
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
            for sys in system_c_libs {
                ld.arg(format!("-l{sys}"));
            }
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

/// Packages `dir/program.o`, the prebuilt staticlib runtime, and optional local
/// C archives into a standalone `.lib` / `.a` archive without Cargo.
///
/// On Windows, `rust-lld.exe -flavor link /lib` merges all inputs directly. On
/// Unix, `zig ar` is used with `--format=darwin` (macOS) or `--format=gnu`
/// (Linux): when no local C archives are present, `program.o` is simply added
/// to a copy of `staticlib_rt`; otherwise an MRI script (`-M`) flattens the
/// runtime and every local archive into a single archive so nested `.a` files
/// are not embedded verbatim.
///
/// # Arguments
/// * `runtime` - Path to the staged `runtime/` directory containing the archiver.
/// * `staticlib_rt` - Path to the prebuilt staticlib runtime (`bf_staticlib.lib`
///   or `libbf_staticlib.a`).
/// * `dir` - Temporary working directory already containing `program.o`.
/// * `out` - Final destination path for the output static library.
/// * `local_c_libs` - Optional local C archive files to merge into the output.
///
/// # Side Effects
/// Runs the bundled archiver in `dir`, copies input archives into `dir` as
/// needed, and copies the resulting archive to `out`.
///
/// # Errors
/// Returns an error if the bundled archiver cannot be started, exits non-zero,
/// or if any file copy or stdin write fails.
fn archive_staticlib(
    runtime: &Path,
    staticlib_rt: &Path,
    dir: &Path,
    out: &Path,
    local_c_libs: &[PathBuf],
) -> Result<(), String> {
    if cfg!(windows) {
        let tmp_lib = dir.join("out.lib");
        let mut cmd = Command::new(runtime.join("rust-lld.exe"));
        cmd.current_dir(dir)
            .args(["-flavor", "link", "/lib"])
            .arg(format!("/out:{}", tmp_lib.display()))
            .arg("program.o")
            .arg(staticlib_rt)
            .args(local_c_libs);
        let result = cmd
            .output()
            .map_err(|e| format!("cannot start bundled archiver: {e}"))?;
        if !result.status.success() {
            return Err(format!(
                "staticlib archive failed ({}): {}",
                result.status,
                String::from_utf8_lossy(&result.stderr)
            ));
        }
        fs::copy(tmp_lib, out).map_err(err)?;
    } else {
        let tmp_a = dir.join("out.a");
        let fmt = if cfg!(target_os = "macos") {
            "--format=darwin"
        } else {
            "--format=gnu"
        };
        if local_c_libs.is_empty() {
            fs::copy(staticlib_rt, &tmp_a).map_err(err)?;
            let result = Command::new(runtime.join("zig"))
                .current_dir(dir)
                .args(["ar", fmt, "rcs", "out.a", "program.o"])
                .output()
                .map_err(|e| format!("cannot start bundled archiver: {e}"))?;
            if !result.status.success() {
                return Err(format!(
                    "staticlib archive failed ({}): {}",
                    result.status,
                    String::from_utf8_lossy(&result.stderr)
                ));
            }
        } else {
            // Use an MRI script so `ar` unpacks and merges archive members rather
            // than inserting `rt.a` and `c{i}.a` as nested archive entries.
            fs::copy(staticlib_rt, dir.join("rt.a")).map_err(err)?;
            let mut mri = String::from("CREATE out.a\nADDLIB rt.a\nADDMOD program.o\n");
            for (i, lib) in local_c_libs.iter().enumerate() {
                let local = format!("c{i}.a");
                fs::copy(lib, dir.join(&local)).map_err(err)?;
                mri.push_str(&format!("ADDLIB {local}\n"));
            }
            mri.push_str("SAVE\nEND\n");
            let mut child = Command::new(runtime.join("zig"))
                .current_dir(dir)
                .args(["ar", fmt, "-M"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("cannot start bundled archiver: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(mri.as_bytes()).map_err(err)?;
            }
            let result = child.wait_with_output().map_err(err)?;
            if !result.status.success() {
                return Err(format!(
                    "staticlib archive failed ({}): {}",
                    result.status,
                    String::from_utf8_lossy(&result.stderr)
                ));
            }
        }
        fs::copy(tmp_a, out).map_err(err)?;
    }
    Ok(())
}

/// Links static C archives into a temporary shared library for `bf run` / `bf test`
/// using the bundled linker (Cargo-free) and loads it into the current process.
///
/// Only the requested `symbols` are explicitly exported:
/// - **Windows**: Generates a module-definition (`exports.def`) file and links
///   `bf_cjit.dll` with `rust-lld.exe -flavor link /dll /noentry`.
/// - **macOS**: Links `libbf_cjit.dylib` with `zig build-lib -dynamic`,
///   passing `-Wl,-exported_symbol,_<sym>` for each requested symbol.
/// - **Linux**: Returns an error because statically linked Linux binaries
///   cannot `dlopen` foreign shared objects.
///
/// # Arguments
/// * `static_files` - Local static C archive paths to link into the dylib.
/// * `system_libs` - System library names required by `static_files`.
/// * `symbols` - Unmangled C ABI symbol names to export from the dylib.
///
/// # Returns
/// A `(library, tempdir)` pair. Callers must keep the `TempDir` alive for as
/// long as the returned [`libloading::Library`] remains loaded and referenced.
///
/// # Errors
/// Returns an error on static Linux, if the bundled linker is missing or fails,
/// if creating the temporary directory or export file fails, or if loading the
/// resulting shared library fails.
pub fn link_c_jit_dylib(
    static_files: &[PathBuf],
    system_libs: &[String],
    symbols: &[String],
) -> Result<(libloading::Library, tempfile::TempDir), String> {
    let runtime = bundled_runtime_dir()?;
    let temp = tempfile::tempdir().map_err(err)?;
    let dir = temp.path();

    if cfg!(windows) {
        let lld = runtime.join("rust-lld.exe");
        if !lld.is_file() {
            return Err("bundled rust-lld.exe not found".into());
        }
        let mut def = String::from("EXPORTS\n");
        for s in symbols {
            def.push_str("  ");
            def.push_str(s);
            def.push('\n');
        }
        let def_path = dir.join("exports.def");
        fs::write(&def_path, def).map_err(err)?;
        let dll = dir.join("bf_cjit.dll");
        let machine = if cfg!(target_arch = "aarch64") {
            "/machine:arm64"
        } else {
            "/machine:x64"
        };
        let mut ld = Command::new(&lld);
        ld.current_dir(dir)
            .args([
                "-flavor",
                "link",
                "/dll",
                "/noentry",
                // Satisfy CRT float-use marker references emitted by C/MSVC objects without a DLL entry point.
                "/alternatename:_fltused=__ImageBase",
                machine,
            ])
            .arg(format!("/def:{}", def_path.display()))
            .arg(format!("/out:{}", dll.display()))
            .arg(format!("/libpath:{}", runtime.display()))
            .args(static_files);
        for sys in system_libs {
            ld.arg(format!("lib{sys}.a"));
        }
        for lib in [
            "libmingw32.a",
            "libbuiltins.a",
            "libunwind.a",
            "libmoldname.a",
            "libmingwex.a",
            "libmsvcrt.a",
            "libadvapi32.a",
            "libshell32.a",
            "libuser32.a",
            "libkernel32.a",
            "libntdll.a",
            "libws2_32.a",
            "libbcrypt.a",
            "libbcryptprimitives.a",
            "libuserenv.a",
            "libsynchronization.a",
        ] {
            ld.arg(runtime.join(lib));
        }
        let res = ld.output().map_err(err)?;
        if !res.status.success() {
            return Err(format!(
                "JIT C link failed: {}",
                String::from_utf8_lossy(&res.stderr)
            ));
        }
        let lib = unsafe { libloading::Library::new(&dll).map_err(err)? };
        Ok((lib, temp))
    } else if cfg!(target_os = "macos") {
        let zig = runtime.join("zig");
        if !zig.is_file() {
            return Err("bundled zig linker not found".into());
        }
        let target = if cfg!(target_arch = "aarch64") {
            "aarch64-macos.11.0"
        } else {
            "x86_64-macos.11.0"
        };
        let dylib = dir.join("libbf_cjit.dylib");
        let mut ld = Command::new(&zig);
        ld.current_dir(dir)
            .args([
                "build-lib",
                "-dynamic",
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
            .arg(format!("-femit-bin={}", dylib.display()))
            .args(static_files);
        for s in symbols {
            ld.arg(format!("-Wl,-exported_symbol,_{s}"));
        }
        for sys in system_libs {
            ld.arg(format!("-l{sys}"));
        }
        let res = ld.output().map_err(err)?;
        if !res.status.success() {
            return Err(format!(
                "JIT C link failed: {}",
                String::from_utf8_lossy(&res.stderr)
            ));
        }
        let lib = unsafe { libloading::Library::new(&dylib).map_err(err)? };
        Ok((lib, temp))
    } else {
        Err("static Linux JIT cannot dlopen foreign shared objects; use `bf build` instead".into())
    }
}

/// Compiles `ir` to a native object artifact with content-addressed disk caching.
///
/// Cache entries live under the `"objects"` namespace of `bf_bundle::cache` and
/// are keyed by:
/// - [`bf_codegen::object_target`] (triple, ISA features, and flags),
/// - `release`, `checked`, and whether `BF_STRIP_DOCS` is set,
/// - all source texts in `db`, and
/// - the JSON-serialized `ir`.
///
/// `object_target` is computed unconditionally before checking the cache so
/// target-verification diagnostics are never hidden by a cache hit.
///
/// # Arguments
/// * `db` - Source database providing all source files folded into the cache key.
/// * `ir` - Lowered Perceus IR module to compile.
/// * `release` - Enables Cranelift release optimizations when `true`.
/// * `checked` - Recorded in the cache key to distinguish overflow-checking modes.
///
/// # Returns
/// The cached or freshly compiled [`bf_codegen::NativeObject`] containing the
/// object bytes, serialized metadata, and CLIF dump.
///
/// # Side Effects
/// Reads from and (on cache miss) best-effort publishes to the disk cache.
///
/// # Errors
/// Returns an error if target resolution, IR serialization, or Cranelift
/// object compilation fails.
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
    key.add(serde_json::to_vec(ir).map_err(err)?);
    let cached = key.entry("objects");
    if let Some(obj) = cached.read().and_then(|b| serde_json::from_slice(&b).ok()) {
        return Ok(obj);
    }
    let obj = bf_codegen::compile_object(ir, release)?;
    cached.publish(&serde_json::to_vec(&obj).map_err(err)?);
    Ok(obj)
}

/// CLI entrypoint for `bf build`.
///
/// Parses build flags (`--staticlib`, `--locked`, `--release`,
/// `--checked-overflow` / `--no-checked-overflow`, `-o <path>`, `--emit <stages>`,
/// and an optional positional input defaulting to `.`), stages any bundle input,
/// compiles the program to Perceus IR and a native object file, writes any
/// requested intermediate outputs (`out.with_extension(stage)`), and produces
/// the final binary or static library.
///
/// Checked arithmetic defaults to enabled in debug builds and disabled under
/// `--release` unless explicitly overridden. Valid `--emit` stages are `obj`,
/// `o`, `ast`, `hir`, `perceus`, `clif`, and `asm`.
///
/// Backend selection follows this precedence:
/// 1. **Cargo-free executable**: When building an executable without
///    `extern "rust"` imports and `runtime/libbf_standalone.a` is present.
/// 2. **Cargo-free staticlib**: When building `--staticlib` without
///    `extern "rust"` imports and `runtime/bf_staticlib.lib` /
///    `runtime/libbf_staticlib.a` is present.
/// 3. **Cargo fallback**: Generates a temporary `bf_program` crate referencing
///    either the bundled vendored `crates/bf-rt` or the workspace `bf-rt` crate,
///    emits `bf_native_descriptor` (and `main` for executables) plus FFI bridge
///    glue from [`bridge::native_source`], and builds it via [`cargo`].
///
/// # Arguments
/// * `args` - Raw command-line arguments following `bf build`.
///
/// # Returns
/// [`ExitCode::SUCCESS`] after writing the final executable or static library.
///
/// # Side Effects
/// Renders compiler diagnostics to stderr, may update `bundle.lock` when
/// building an unlocked bundle directory, reads/writes the object cache,
/// creates temporary build directories, invokes the bundled linker/archiver or
/// `cargo`, and writes `--emit` sidecar files plus the final output artifact.
///
/// # Errors
/// Returns an error on invalid flags or emit stages, missing `-o`/`--emit`
/// values, bundle/compile failures, executables missing `main`, missing Rust
/// toolchain support for `extern "rust"` in Cargo-free releases, linking or
/// archiving failures, or I/O errors.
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

    let runtime = bundled_runtime_dir()?;
    let has_rust = bridge::has_rust_imports(&p.ir);
    let (local_c_libs, system_c_libs) = bridge::resolve_c_libs(source, &p.ir)?;

    if !library && !has_rust && runtime.join("libbf_standalone.a").is_file() {
        link_standalone(&runtime, dir, &out, &local_c_libs, &system_c_libs)?;
        return Ok(ExitCode::SUCCESS);
    }

    let staticlib_rt = runtime.join(if cfg!(windows) {
        "bf_staticlib.lib"
    } else {
        "libbf_staticlib.a"
    });
    if library && !has_rust && staticlib_rt.is_file() {
        archive_staticlib(&runtime, &staticlib_rt, dir, &out, &local_c_libs)?;
        return Ok(ExitCode::SUCCESS);
    }

    // Cargo fallback: used for `extern "rust"` bridges or dev builds without staged `runtime/`.
    fs::write(dir.join("metadata.json"), native.metadata).map_err(err)?;
    let workspace_rt = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("bf-rt");
    let rt = if runtime.join("Cargo.lock").is_file() {
        fs::copy(runtime.join("Cargo.lock"), dir.join("Cargo.lock")).map_err(err)?;
        let vendor = runtime.join("vendor");
        fs::create_dir(dir.join(".cargo")).map_err(err)?;
        fs::write(
            dir.join(".cargo/config.toml"),
            format!("[source.crates-io]\nreplace-with='bundled'\n[source.bundled]\ndirectory={vendor:?}\n"),
        )
        .map_err(err)?;
        runtime.join("crates/bf-rt")
    } else if workspace_rt.is_dir() {
        workspace_rt
    } else {
        return Err(
            "this standalone release is Cargo-free and supports pure Blowfish, `extern \"C\"`, and `--staticlib` directly; `extern \"rust\"` requires building from a Rust workspace with Cargo".into(),
        );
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
    fs::write(
        dir.join("build.rs"),
        format!(
            r#"const _: &str=env!("BF_GENERATED_ROOT"); fn main(){{ cc::Build::new().object("program.o").compile("bf_native_code"); {links} }}"#
        ),
    )
    .map_err(err)?;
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

/// Runs `cargo build` for a generated crate against a shared, locked target cache.
///
/// Uses `BF_CACHE_DIR` (falling back to `<temp_dir>/blowfish-native`) as the
/// shared `--target-dir` so dependencies stay warm across builds. An exclusive
/// file lock on `<cache>/build.lock` serializes concurrent invocations, and
/// `BF_GENERATED_ROOT` is exported so generated `build.rs` and `program.rs`
/// files invalidate cached crate outputs when rebuilt from a new directory.
/// Passes `--locked` automatically whenever `dir/Cargo.lock` exists.
///
/// # Arguments
/// * `dir` - Directory containing the generated `Cargo.toml` and sources.
/// * `release` - Adds `--release` and resolves output under `release/` instead
///   of `debug/`.
/// * `file` - Expected artifact filename inside `<cache>/<profile>/`.
/// * `offline` - Adds `--offline` to prevent network access.
///
/// # Returns
/// The absolute path to `<cache>/<profile>/<file>`.
///
/// # Side Effects
/// Creates `cache` if missing, acquires `build.lock` for the duration of the
/// `cargo build` invocation (released when this function returns), and spawns
/// `cargo` as a subprocess.
///
/// # Errors
/// Returns an error if creating/resolving the cache directory or lock file
/// fails, if `cargo` cannot be spawned, or if `cargo build` exits non-zero
/// (returning its stderr).
pub fn cargo(dir: &Path, release: bool, file: &str, offline: bool) -> Result<PathBuf, String> {
    let cache = PathBuf::from(std::env::var_os("BF_CACHE_DIR").unwrap_or_else(|| {
        std::env::temp_dir()
            .join("blowfish-native")
            .into_os_string()
    }));
    fs::create_dir_all(&cache).map_err(err)?;
    let cache = std::path::absolute(cache).map_err(err)?;
    // Serialize writers to the shared target directory; Cargo itself also locks
    // the profile directory, and this outer lock avoids contention across builds.
    let lock = fs::File::create(cache.join("build.lock")).map_err(err)?;
    lock.lock().map_err(err)?;
    let mut cmd = Command::new("cargo");
    // Expose the generated crate path so `env!("BF_GENERATED_ROOT")` busts stale artifacts.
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
        return Err(String::from_utf8_lossy(&result.stderr).into_owned());
    }
    let profile = if release { "release" } else { "debug" };
    Ok(cache.join(profile).join(file))
}
