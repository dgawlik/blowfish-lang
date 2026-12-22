//! `bf` CLI entrypoint for source bundles, capability auditing, native builds,
//! JIT execution, IR inspection, and isolated testing.
//!
//! This binary wires together four sibling modules:
//! - [`abi`] — generates Rust slot-adapter shims for foreign functions.
//! - [`bridge`] — loads `extern "C"` libraries and compiles `extern "rust"` shims.
//! - [`bundles`] — dispatches `audit`/`lock`/`pack` and stages bundles for execution.
//! - [`native`] — drives Cargo-free native linking and cached object compilation.
//!
//! # Compilation Pipeline
//! Subcommands that execute, dump, or test Blowfish code share
//! [`compile_file_at_pass`]: read source bytes into a [`SourceDb`], lex and
//! parse (optionally stripping doc tokens when `--strip-docs` is passed),
//! recursively load local `use`-referenced modules and `bf_stdlib` modules,
//! type-check into a [`HirProgram`], lower to Perceus [`IrModule`] at the
//! requested [`PerceusPass`], and verify IR invariants.
//!
//! # Commands
//! - `bf lock [path]`, `bf pack [path] [--locked] [-o archive.bfz]`
//! - `bf audit [path] [--check baseline.json] [--locked] [-o report.json]`
//! - `bf build [file.bf|path|archive.bfz] [--release] [--staticlib] [-o output]`
//! - `bf run [file.bf|path|archive.bfz] [--emit=ast,hir,perceus,clif,asm] [--checked-overflow | --no-checked-overflow]`
//! - `bf dump <ast|hir|perceus|clif|asm> [path] [--locked] [--fn <glob>] [--pass <P>] [--json] [-o <out>]`
//! - `bf test [path] [--filter <pat>] [--check-leaks] [--json] [--nocapture]`
//!
//! Internal isolated worker subcommands (used by `bf test` and `testing.expect_exit`):
//! - `bf __run-test <file.bf> <fn_name> --result-file <path>`
//! - `bf __run-thunk <file.bf> <thunk_id>`

use bf_codegen::{ClifDump, RcStatsReport, TestRunResult};
use bf_diagnostics::{DiagnosticBag, SourceDb};
use bf_hir::HirProgram;
use bf_ir::{IrModule, LowerOptions, PerceusFnStats, PerceusPass};
use bf_syntax::ast::Program;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

/// Retained intermediate artifacts produced by compiling a Blowfish entry point.
///
/// Keeping all three representations together lets `bf run`, `bf dump`, and
/// `bf test` inspect or emit AST, HIR, and Perceus IR without re-running the
/// front-end or lowering passes.
struct CompiledPipeline {
    /// Parsed syntax tree for the root source file.
    ast: Program,
    /// Type-checked high-level IR covering the root module and all loaded dependencies.
    hir: HirProgram,
    /// Lowered and verified Perceus IR stopped at the caller's chosen [`PerceusPass`].
    ir: IrModule,
}

mod abi;
mod bridge;
mod bundles;
mod native;

/// Process entry point that executes [`run_cli`] on a thread with a 16 MB stack.
///
/// Matches `bf-analyzer` so deep recursive parsing, type checking, or IR
/// lowering does not overflow Windows' default 1 MB main-thread stack.
fn main() -> ExitCode {
    // Match `bf-analyzer`: give the compiler a 16 MB stack even on Windows' 1 MB default main stack.
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(run_cli)
        .expect("failed to spawn bf main thread")
        .join()
        .expect("bf main thread panicked")
}

/// Parses global flags and dispatches the selected `bf` subcommand.
///
/// Recognizes `--strip-docs` anywhere before `--` and exports `BF_STRIP_DOCS=1`
/// so both the current process and spawned isolated workers strip doc comments
/// consistently. Arguments after `--` are left untouched for the target program.
///
/// # Returns
/// [`ExitCode::SUCCESS`] on success, [`ExitCode::FAILURE`] (`1`) for runtime
/// or compilation errors, and exit code `2` for unknown subcommands or invalid
/// CLI invocations.
fn run_cli() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Only scan for `--strip-docs` before `--` so user program arguments remain intact.
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    if args[..split].iter().any(|a| a == "--strip-docs") {
        let trailing = args.split_off(split);
        args.retain(|a| a != "--strip-docs");
        args.extend(trailing);
        // Set before workers/threads start. Isolated test and thunk workers inherit it.
        unsafe {
            std::env::set_var("BF_STRIP_DOCS", "1");
        }
    }
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    match args[0].as_str() {
        "-V" | "--version" => {
            println!("bf {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        cmd @ ("audit" | "lock" | "pack") => {
            bundles::dispatch(cmd, &args[1..]).unwrap_or_else(|e| {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            })
        }
        "build" => native::build(&args[1..]).unwrap_or_else(|e| {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }),
        "run" => cmd_run(&args[1..]),
        "dump" => cmd_dump(&args[1..]),
        "test" => cmd_test(&args[1..]),
        "__run-test" => cmd_internal_run_test(&args[1..]),
        "__run-thunk" => cmd_internal_run_thunk(&args[1..]),
        other => {
            eprintln!("error: unknown subcommand `{other}`\n");
            print_usage();
            ExitCode::from(2)
        }
    }
}

/// Prints the command-line usage synopsis to standard error.
fn print_usage() {
    eprintln!(
        "Blowfish Compiler & Runtime (bf) — Sprint 10 (all commands accept --strip-docs)\n\
         \n\
         USAGE:\n\
         \x20 bf audit [path] [--check baseline.json] [--locked] [-o report.json]\n  bf lock [path]\n  bf pack [path] [--locked] [-o archive.bfz]\n  bf build [file.bf|path|archive.bfz] [--locked] [--release] [--staticlib] [--checked-overflow | --no-checked-overflow] [--emit=ast,hir,perceus,clif,asm,obj] [-o output]\n  bf run [file.bf|path|archive.bfz] [--locked] [--emit=ast,hir,perceus,clif,asm] [--checked-overflow | --no-checked-overflow]\n\
         \x20 bf dump <ast|hir|perceus|clif|asm> [path] [--locked] [--fn <glob>] [--pass <pre-opt|post-opt|pre-rc|post-borrow|post-rc|post-fbip>] [--json] [-o <out>]\n\
         \x20 bf test [path] [--filter <pat>] [--check-leaks] [--json] [--nocapture] [--locked]\n"
    );
}

/// Configures environment variables consumed by `bf_rt_testing_expect_exit`.
///
/// Sets `BF_CURRENT_SOURCE_FILE` to the canonicalized path of `file_path`
/// (falling back to the raw path if canonicalization fails) and `BF_EXE_PATH`
/// to the running `bf` executable so runtime helpers can re-spawn
/// `bf __run-thunk`.
///
/// # Side Effects
/// Mutates process environment variables. Must be called before JIT code or
/// child worker threads are started.
fn set_runtime_env(file_path: &Path) {
    let abs = fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    // SAFETY: called on the main thread before spawning JIT code or child processes.
    unsafe {
        std::env::set_var("BF_CURRENT_SOURCE_FILE", &abs);
        if let Ok(exe) = std::env::current_exe() {
            std::env::set_var("BF_EXE_PATH", exe);
        }
    }
}

/// Determines the File = Module root directory (`src/` ancestor if present, else the file's
/// parent directory) and the canonical `::`-separated module name of `entry_path`.
///
/// # Arguments
/// * `entry_path` - Path to the entry `.bf` source file.
///
/// # Returns
/// A `(mod_root, module_name)` tuple where `mod_root` is the base directory for
/// resolving local `use` declarations and `module_name` defaults to `"main"` if
/// no path stem can be derived.
fn determine_module_root_and_name(entry_path: &Path) -> (PathBuf, String) {
    let parent = entry_path.parent().unwrap_or_else(|| Path::new("."));
    let mut cur = Some(parent);
    while let Some(dir) = cur {
        if dir.file_name().and_then(|s| s.to_str()) == Some("src") {
            let rel = entry_path.strip_prefix(dir).unwrap_or(entry_path);
            let mut segs: Vec<String> = Vec::new();
            for comp in rel.components() {
                if let std::path::Component::Normal(os) = comp {
                    segs.push(os.to_string_lossy().to_string());
                }
            }
            if let Some(last) = segs.last_mut()
                && let Some(stem) = last.strip_suffix(".bf")
            {
                *last = stem.to_string();
            }
            let mod_name = if segs.is_empty() {
                "main".to_string()
            } else {
                segs.join("::")
            };
            return (dir.to_path_buf(), mod_name);
        }
        cur = dir.parent();
    }
    let root_mod_name = entry_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("main")
        .to_string();
    (parent.to_path_buf(), root_mod_name)
}

/// Resolves candidate `(canonical_module_name, file_path)` pairs referenced by a `use` / `pub use`
/// declaration under `mod_root` following File = Module (`a::b` -> `<root>/a/b.bf`).
///
/// Imports rooted at `std` are ignored here because standard-library modules
/// are loaded separately by `bf_stdlib::load_std_modules`.
///
/// # Arguments
/// * `mod_root` - Base module directory returned by [`determine_module_root_and_name`].
/// * `u` - Parsed `use` or `pub use` declaration whose target files should be located.
///
/// # Returns
/// Existing local module `(name, path)` pairs referenced by `u`. Grouped imports
/// check both the base file and per-item submodule files; ungrouped imports
/// check the full path first and fall back to the longest existing prefix.
fn resolve_use_module_files(
    mod_root: &Path,
    u: &bf_syntax::ast::UseDecl,
) -> Vec<(String, PathBuf)> {
    let parts: Vec<String> = u.path.iter().map(|s| s.node.clone()).collect();
    if parts.is_empty() || parts[0] == "std" {
        return Vec::new();
    }
    let path_for = |segs: &[String]| -> PathBuf {
        let mut p = mod_root.to_path_buf();
        for (i, s) in segs.iter().enumerate() {
            if i + 1 == segs.len() {
                p.push(format!("{s}.bf"));
            } else {
                p.push(s);
            }
        }
        p
    };

    let mut out = Vec::new();
    if !u.group.is_empty() {
        // `use a::b::{C, d}` -> load `a/b.bf`, AND for each group item check `a/b/<item>.bf` (submodules).
        let base_file = path_for(&parts);
        if base_file.exists() {
            out.push((parts.join("::"), base_file));
        }
        for it in &u.group {
            let mut sub = parts.clone();
            sub.push(it.name.node.clone());
            let sub_file = path_for(&sub);
            if sub_file.exists() {
                out.push((sub.join("::"), sub_file));
            }
        }
    } else {
        // Try full path `a/b/c.bf` first, then progressively shorter prefixes (`a/b.bf` for `use a::b::Item`).
        let full_file = path_for(&parts);
        if full_file.exists() {
            out.push((parts.join("::"), full_file));
        } else {
            for len in (1..parts.len()).rev() {
                let prefix = &parts[..len];
                let pfile = path_for(prefix);
                if pfile.exists() {
                    out.push((prefix.join("::"), pfile));
                    break;
                }
            }
        }
    }
    out
}

/// Recursively loads all local modules imported by `program` into `db` and `loaded`.
///
/// Modules are deduplicated via `visited` (preventing infinite recursion on
/// cyclic imports) and appended to `loaded` in post-order so transitive
/// dependencies appear before the modules that import them.
///
/// # Arguments
/// * `mod_root` - Root directory for resolving `::`-separated module paths.
/// * `program` - Parsed AST whose `Item::Use` declarations are traversed.
/// * `db` - Source database receiving each loaded module's raw bytes.
/// * `diags` - Diagnostic sink populated on decode, lex, or parse failures.
/// * `visited` - Set of canonical module names already queued or loaded.
/// * `loaded` - Output accumulator of `(canonical_name, ast)` pairs.
///
/// # Errors
/// Returns a human-readable error message (or rendered diagnostics) if a module
/// cannot be read, added to `db`, or parsed without errors.
fn load_local_modules_recursive(
    mod_root: &Path,
    program: &Program,
    db: &mut SourceDb,
    diags: &mut DiagnosticBag,
    visited: &mut std::collections::HashSet<String>,
    loaded: &mut Vec<(String, Program)>,
) -> Result<(), String> {
    let mut deps = Vec::new();
    for item in &program.items {
        if let bf_syntax::ast::Item::Use(u) = item {
            for (mod_name, mod_path) in resolve_use_module_files(mod_root, u) {
                if visited.insert(mod_name.clone()) {
                    deps.push((mod_name, mod_path));
                }
            }
        }
    }
    for (mod_name, mod_path) in deps {
        let bytes = fs::read(&mod_path)
            .map_err(|e| format!("failed to read module `{}`: {e}", mod_path.display()))?;
        let file_id = match db.add_bytes(mod_path.to_string_lossy(), &bytes) {
            Ok(id) => id,
            Err(diag) => {
                diags.push(diag);
                return Err(diags.render_all(db));
            }
        };
        let dep_ast = parse_source(db, file_id, diags);
        if diags.has_errors() {
            return Err(diags.render_all(db));
        }
        // Recurse before pushing so dependencies precede dependents in `loaded`.
        load_local_modules_recursive(mod_root, &dep_ast, db, diags, visited, loaded)?;
        loaded.push((mod_name, dep_ast));
    }
    Ok(())
}

/// Lexes and parses a single source file registered in `db`.
///
/// When `BF_STRIP_DOCS` is set (from `--strip-docs`), doc comment and module
/// doc tokens are removed prior to parsing so documentation text does not enter
/// the AST or downstream artifacts.
fn parse_source(db: &SourceDb, id: bf_diagnostics::SourceId, diags: &mut DiagnosticBag) -> Program {
    let mut tokens = bf_syntax::lexer::lex(db, id, diags);
    if std::env::var_os("BF_STRIP_DOCS").is_some() {
        use bf_syntax::token::TokenKind;
        tokens.retain(|t| !matches!(t.kind, TokenKind::DocComment(_) | TokenKind::ModuleDoc(_)));
    }
    bf_syntax::parser::parse(tokens, id, diags)
}

/// Runs the full front-end and Perceus IR pipeline for `path`, stopping at `pass`.
///
/// Reads `path`, parses it, recursively loads local and `std` module
/// dependencies, type-checks into HIR, lowers to Perceus IR with the requested
/// overflow-checking mode, and runs [`bf_ir::verify_module_at_pass`].
///
/// # Arguments
/// * `path` - Entry `.bf` file to compile.
/// * `checked_overflow` - Whether lowered integer arithmetic traps on overflow.
/// * `pass` - Target [`PerceusPass`] at which lowering and verification stop.
///
/// # Returns
/// The populated [`SourceDb`], collected [`DiagnosticBag`] (which may still
/// contain warnings), and [`CompiledPipeline`] holding AST, HIR, and IR.
///
/// # Errors
/// Returns an error string or rendered diagnostic report if reading, parsing,
/// loading modules, type-checking, or IR verification fails.
fn compile_file_at_pass(
    path: &Path,
    checked_overflow: bool,
    pass: PerceusPass,
) -> Result<(SourceDb, DiagnosticBag, CompiledPipeline), String> {
    let bytes =
        fs::read(path).map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
    let mut db = SourceDb::new();
    let mut diags = DiagnosticBag::new();
    let file_id = match db.add_bytes(path.to_string_lossy(), &bytes) {
        Ok(id) => id,
        Err(diag) => {
            diags.push(diag);
            return Err(diags.render_all(&db));
        }
    };

    let ast = parse_source(&db, file_id, &mut diags);
    if diags.has_errors() {
        return Err(diags.render_all(&db));
    }

    let (mod_root, root_mod_name) = determine_module_root_and_name(path);
    let mut visited = std::collections::HashSet::new();
    visited.insert(root_mod_name.clone());
    let mut dep_modules: Vec<(String, Program)> = Vec::new();
    load_local_modules_recursive(
        &mod_root,
        &ast,
        &mut db,
        &mut diags,
        &mut visited,
        &mut dep_modules,
    )?;

    let mut all_user_progs: Vec<&Program> = dep_modules.iter().map(|(_, p)| p).collect();
    all_user_progs.push(&ast);
    let std_modules = bf_stdlib::load_std_modules(&all_user_progs, &mut db, &mut diags)?;

    // Use the fast single-file checker when no stdlib or local imports were loaded.
    let hir = if std_modules.is_empty() && dep_modules.is_empty() {
        bf_types::check_program(&ast, &mut diags)
    } else {
        let mut inputs: Vec<bf_types::ModuleInput<'_>> = std_modules
            .iter()
            .chain(dep_modules.iter())
            .map(|(name, prog)| bf_types::ModuleInput {
                name: name.clone(),
                program: prog,
            })
            .collect();
        inputs.push(bf_types::ModuleInput {
            name: root_mod_name,
            program: &ast,
        });
        bf_types::check_modules(&inputs, &mut diags)
    };
    if diags.has_errors() {
        return Err(diags.render_all(&db));
    }

    let ir = bf_ir::lower_program_to_pass(&hir, LowerOptions { checked_overflow }, pass);
    if let Err(errs) = bf_ir::verify_module_at_pass(&ir, pass) {
        let msg = errs
            .into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return Err(msg);
    }

    Ok((db, diags, CompiledPipeline { ast, hir, ir }))
}

/// Compiles `path` through the final Perceus pass ([`PerceusPass::PostFbip`]).
///
/// Convenience wrapper around [`compile_file_at_pass`] used for execution,
/// native builds, and tests.
fn compile_file(
    path: &Path,
    checked_overflow: bool,
) -> Result<(SourceDb, DiagnosticBag, CompiledPipeline), String> {
    compile_file_at_pass(path, checked_overflow, PerceusPass::PostFbip)
}

/// Implements `bf run`: compiles, JIT-loads, optionally emits IR/assembly files,
/// and executes a Blowfish program's `main` function.
///
/// Parses `--checked-overflow` / `--no-checked-overflow`, `--emit[=stages]`,
/// `--locked`, an optional input path (default `.`), and trailing arguments
/// after `--` forwarded to the program via [`bf_rt::set_args`]. Bundles are
/// resolved and staged through [`bundles::prepare`] before compilation.
///
/// # Returns
/// The target program's exit code cast to `u8`, `1` on compilation, codegen,
/// emission, or runtime errors, and `2` on invalid CLI arguments.
fn cmd_run(args: &[String]) -> ExitCode {
    let mut locked = false;
    let mut file: Option<PathBuf> = None;
    let mut emit_stages: Vec<String> = Vec::new();
    let mut checked_overflow = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--checked-overflow" => checked_overflow = true,
            "--no-checked-overflow" => checked_overflow = false,
            arg if arg == "--emit" || arg.starts_with("--emit=") => {
                let stages = if let Some(v) = arg.strip_prefix("--emit=") {
                    v
                } else {
                    i += 1;
                    args.get(i).map_or("", String::as_str)
                };
                for stage in stages.split(',') {
                    if !matches!(stage, "ast" | "hir" | "perceus" | "clif" | "asm") {
                        eprintln!("invalid emit stage `{stage}`");
                        return ExitCode::from(2);
                    }
                    emit_stages.push(stage.to_owned());
                }
            }
            "--locked" => locked = true,
            "--" => break,
            flag if flag.starts_with('-') => {
                eprintln!("error: unknown flag `{flag}` for `bf run`");
                return ExitCode::from(2);
            }
            path => {
                if file.replace(PathBuf::from(path)).is_some() {
                    eprintln!("unexpected argument {path}. Pass program arguments after --");
                    return ExitCode::from(2);
                }
            }
        }
        i += 1;
    }

    let mut file_path = file.unwrap_or_else(|| PathBuf::from("."));
    // Preserve the user-supplied path so `--emit` output filenames are not derived from the staged temp dir.
    let original_path = file_path.clone();
    let stage = match bundles::prepare(&file_path, false, locked) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(s) = &stage {
        file_path = s.entry.clone();
    }
    // When `--` broke the loop above, `i` points at `--`; otherwise `i + 1..` is empty.
    bf_rt::set_args(args.get(i + 1..).unwrap_or_default());

    set_runtime_env(&file_path);

    let (db, diags, compiled) = match compile_file(&file_path, checked_overflow) {
        Ok(res) => res,
        Err(msg) => {
            eprint!("{msg}");
            return ExitCode::from(1);
        }
    };

    if !diags.items().is_empty() {
        eprint!("{}", diags.render_all(&db));
    }

    let jit = match bridge::jit(
        &file_path,
        &compiled.ir,
        emit_stages.iter().any(|s| s == "asm"),
    ) {
        Ok(j) => j,
        Err(msg) => {
            eprintln!("codegen error: {msg}");
            return ExitCode::from(1);
        }
    };

    if !emit_stages.is_empty() {
        let stem = original_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("out");
        for st in &emit_stages {
            let content = match st.as_str() {
                "ast" => bf_syntax::ast::format_program(&compiled.ast, None),
                "hir" => bf_hir::format_program(&compiled.hir, None),
                "perceus" => bf_ir::format_module(&compiled.ir, None),
                "clif" => format_clif(&jit.clif, "post-opt", None),
                "asm" => format_clif(&jit.clif, "asm", None),
                _ => unreachable!("emit stages validated before compilation"),
            };
            let out_name = format!("{stem}.{st}");
            if let Err(e) = fs::write(&out_name, content) {
                eprintln!("error: failed to write `{out_name}`: {e}");
                return ExitCode::from(1);
            }
        }
    }

    match jit.run_main() {
        Ok(code) => ExitCode::from(code as u8),
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::from(1)
        }
    }
}

/// Implements `bf dump <stage>`: prints or writes AST, HIR, Perceus IR, CLIF,
/// or native assembly for a file or bundle.
///
/// Supports `--fn <glob>` filtering via [`glob_match`], `--pass <name>` for
/// `perceus` (`pre-rc`, `post-borrow`, `post-rc`, `post-fbip`) and `clif`
/// (`pre-opt`, `post-opt`), `--json` structured output, `-o <out>` file output,
/// `--locked`, and overflow-checking flags. Library bundles are accepted via
/// [`bundles::prepare_build`] with `library = true`.
///
/// # Returns
/// [`ExitCode::SUCCESS`] on success, `1` on compile/codegen/write failure, and
/// `2` on invalid stage, pass, or flag arguments.
fn cmd_dump(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("error: `bf dump` requires a stage (`ast`, `hir`, `perceus`, `clif`, `asm`)");
        return ExitCode::from(2);
    }
    let stage = args[0].as_str();
    if !matches!(stage, "ast" | "hir" | "perceus" | "clif" | "asm") {
        eprintln!(
            "error: unsupported dump stage `{stage}` (expected `ast`, `hir`, `perceus`, `clif`, or `asm`)"
        );
        return ExitCode::from(2);
    }

    let mut locked = false;
    let mut file: Option<PathBuf> = None;
    let mut fn_glob: Option<String> = None;
    let mut pass: Option<String> = None;
    let mut as_json = false;
    let mut out_path: Option<PathBuf> = None;
    let mut checked_overflow = true;

    let mut i = 1;
    while i < args.len() {
        if matches!(args[i].as_str(), "--fn" | "--pass" | "-o")
            && args.get(i + 1).is_none_or(|a| a.starts_with('-'))
        {
            eprintln!("missing value for {}", args[i]);
            return ExitCode::from(2);
        }
        match args[i].as_str() {
            "--fn" => {
                i += 1;
                fn_glob = args.get(i).cloned();
            }
            s if s.starts_with("--fn=") => {
                fn_glob = Some(s["--fn=".len()..].to_string());
            }
            "--pass" => {
                i += 1;
                pass = args.get(i).cloned();
            }
            s if s.starts_with("--pass=") => {
                pass = Some(s["--pass=".len()..].to_string());
            }
            "--locked" => locked = true,
            "--json" => as_json = true,
            "-o" => {
                i += 1;
                out_path = args.get(i).map(PathBuf::from);
            }
            "--checked-overflow" => checked_overflow = true,
            "--no-checked-overflow" => checked_overflow = false,
            flag if flag.starts_with('-') => {
                eprintln!("error: unknown flag `{flag}` for `bf dump`");
                return ExitCode::from(2);
            }
            path => {
                if file.is_some() {
                    eprintln!("unexpected argument {path}");
                    return ExitCode::from(2);
                } else {
                    file = Some(PathBuf::from(path));
                }
            }
        }
        i += 1;
    }

    if pass.is_some() && !matches!(stage, "perceus" | "clif") {
        eprintln!("--pass requires perceus or clif");
        return ExitCode::from(2);
    }
    let input = file.unwrap_or_else(|| PathBuf::from("."));
    let staged = match bundles::prepare_build(&input, locked, true) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let file_path = staged.as_ref().map_or(input, |s| s.entry.clone());
    let selected_perceus_pass = if stage == "perceus" {
        let pass_name = pass.as_deref().unwrap_or("post-fbip");
        match PerceusPass::from_name(pass_name) {
            Some(p) => p,
            None => {
                eprintln!(
                    "error: unknown perceus pass `{pass_name}` (expected pre-rc, post-borrow, post-rc, post-fbip)"
                );
                return ExitCode::from(2);
            }
        }
    } else {
        PerceusPass::PostFbip
    };

    let (db, diags, compiled) =
        match compile_file_at_pass(&file_path, checked_overflow, selected_perceus_pass) {
            Ok(res) => res,
            Err(msg) => {
                eprint!("{msg}");
                return ExitCode::from(1);
            }
        };
    if !diags.items().is_empty() {
        eprint!("{}", diags.render_all(&db));
    }

    let filter = fn_glob
        .as_deref()
        .map(|pat| move |name: &str| glob_match(pat, name));
    let filter_ref = filter.as_ref().map(|f| f as &dyn Fn(&str) -> bool);

    let output = match stage {
        "ast" => {
            if as_json {
                let mut ast = compiled.ast.clone();
                if let Some(matches) = filter_ref {
                    ast.items.retain(
                        |i| matches!(i,bf_syntax::ast::Item::Fn(f) if matches(&f.name.node)),
                    );
                }
                serde_json::to_string_pretty(&ast).unwrap()
            } else {
                bf_syntax::ast::format_program(&compiled.ast, filter_ref)
            }
        }
        "hir" => {
            if as_json {
                let funcs: Vec<_> = compiled
                    .hir
                    .functions
                    .iter()
                    .filter(|f| filter_ref.is_none_or(|flt| flt(&f.name)))
                    .collect();
                serde_json::to_string_pretty(&funcs).unwrap()
            } else {
                bf_hir::format_program(&compiled.hir, filter_ref)
            }
        }
        "perceus" => {
            let pass_name = selected_perceus_pass.as_str();
            if as_json {
                /// JSON representation of a single function in `bf dump perceus --json`.
                #[derive(Serialize)]
                struct PerceusFnJson {
                    name: String,
                    pass: String,
                    effects: Vec<String>,
                    stats: PerceusFnStats,
                    ir: String,
                }
                /// Top-level JSON envelope emitted by `bf dump perceus --json`.
                #[derive(Serialize)]
                struct PerceusDumpJson {
                    stage: &'static str,
                    pass: String,
                    functions: Vec<PerceusFnJson>,
                }
                let functions = compiled
                    .ir
                    .functions
                    .iter()
                    .filter(|f| {
                        // Hide compiler-generated `expect_exit` thunks unless explicitly matched via `--fn`.
                        if filter_ref.is_none() && f.name.starts_with("__bf_expect_exit_thunk_") {
                            return false;
                        }
                        filter_ref.is_none_or(|flt| flt(&f.name))
                    })
                    .map(|f| PerceusFnJson {
                        name: f.name.clone(),
                        pass: pass_name.to_string(),
                        effects: f.effects.iter().map(|e| e.to_string()).collect(),
                        stats: f.stats(),
                        ir: bf_ir::format_function_to_string(
                            f,
                            &compiled.ir.string_table,
                            &compiled.ir.bytes_table,
                        ),
                    })
                    .collect();
                serde_json::to_string_pretty(&PerceusDumpJson {
                    stage: "perceus",
                    pass: pass_name.to_string(),
                    functions,
                })
                .unwrap()
            } else {
                bf_ir::format_module(&compiled.ir, filter_ref)
            }
        }
        "asm" | "clif" => {
            let pass_name = pass.as_deref().unwrap_or("post-opt");
            if !matches!(pass_name, "pre-opt" | "post-opt") {
                eprintln!("error: unknown clif pass `{pass_name}` (expected pre-opt or post-opt)");
                return ExitCode::from(2);
            }
            // Compile assembly via `native::object` (release mode) to reuse the object cache
            // and reflect optimized machine code; inspect CLIF directly without emitting an object.
            let listing = if stage == "asm" {
                native::object(&db, &compiled.ir, true, checked_overflow).map(|obj| obj.clif)
            } else {
                bf_codegen::inspect_clif(&compiled.ir)
            };
            let listing = match listing {
                Ok(j) => j,
                Err(msg) => {
                    eprintln!("codegen error: {msg}");
                    return ExitCode::from(1);
                }
            };
            if stage == "asm" && as_json {
                let functions: Vec<_> = listing
                    .functions
                    .iter()
                    .filter(|f| {
                        filter_ref.map_or(!f.name.starts_with("__bf_expect_exit_thunk_"), |flt| {
                            flt(&f.name)
                        })
                    })
                    .map(|f| {
                        serde_json::json!({
                            "name":f.name,
                            "asm":f.asm,
                            "code_size":f.code_size,
                            "clif_inst_count":f.post_opt_inst_count
                        })
                    })
                    .collect();
                serde_json::to_string_pretty(&serde_json::json!({
                    "stage":"asm",
                    "architecture":std::env::consts::ARCH,
                    "functions":functions
                }))
                .unwrap()
            } else if stage == "asm" {
                format_clif(&listing, "asm", filter_ref)
            } else if as_json {
                /// JSON representation of a single function in `bf dump clif --json`.
                #[derive(Serialize)]
                struct ClifFnJson {
                    name: String,
                    pass: String,
                    clif_inst_count: usize,
                    clif: String,
                }
                /// Top-level JSON envelope emitted by `bf dump clif --json`.
                #[derive(Serialize)]
                struct ClifDumpJson {
                    stage: &'static str,
                    pass: String,
                    functions: Vec<ClifFnJson>,
                }
                let functions = listing
                    .functions
                    .iter()
                    .filter(|f| {
                        if filter_ref.is_none() && f.name.starts_with("__bf_expect_exit_thunk_") {
                            return false;
                        }
                        filter_ref.is_none_or(|flt| flt(&f.name))
                    })
                    .map(|f| {
                        let (clif, count) = if pass_name == "pre-opt" {
                            (f.pre_opt.clone(), f.pre_opt_inst_count)
                        } else {
                            (f.post_opt.clone(), f.post_opt_inst_count)
                        };
                        ClifFnJson {
                            name: f.name.clone(),
                            pass: pass_name.to_string(),
                            clif_inst_count: count,
                            clif,
                        }
                    })
                    .collect();
                serde_json::to_string_pretty(&ClifDumpJson {
                    stage: "clif",
                    pass: pass_name.to_string(),
                    functions,
                })
                .unwrap()
            } else {
                format_clif(&listing, pass_name, filter_ref)
            }
        }
        _ => unreachable!(),
    };

    if let Some(out) = out_path {
        if let Err(e) = fs::write(&out, &output) {
            eprintln!("error: failed to write `{}`: {e}", out.display());
            return ExitCode::from(1);
        }
    } else {
        print!("{output}");
    }
    ExitCode::SUCCESS
}

// -----------------------------------------------------------------------------
// `bf test` — Isolated Worker Test Runner (`RUNTIME.md §6.1`)
// -----------------------------------------------------------------------------

/// Report entry for a single executed test function (or file-level compile failure).
#[derive(Serialize)]
struct TestCaseReport {
    /// Display path of the test file (remapped to the bundle's `test_dir` when staged).
    file: String,
    /// Test function name, or `"<compile>"` when the file failed to compile.
    name: String,
    /// Outcome string (`"passed"` or `"failed"`).
    status: &'static str,
    /// Wall-clock worker execution time in milliseconds (`0` for compile failures).
    duration_ms: u64,
    /// Optional failure, leak-check, or worker-termination message.
    message: Option<String>,
    /// Perceus reference-counting delta recorded inside the test worker, if completed.
    rc_stats: Option<RcStatsReport>,
    /// Captured standard output from the test worker, omitted when empty or absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout: Option<String>,
    /// Captured standard error from the test worker, omitted when empty or absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr: Option<String>,
}

/// Top-level JSON summary emitted by `bf test --json`.
#[derive(Serialize)]
struct TestSuiteReport {
    /// Number of test cases that passed (including leak checks when enabled).
    passed: usize,
    /// Number of failed test cases and file-level compilation failures.
    failed: usize,
    /// Total reported entries (`passed + failed`).
    total: usize,
    /// Whether `--check-leaks` was active for this run.
    check_leaks: bool,
    /// Per-test outcome records in discovery order.
    tests: Vec<TestCaseReport>,
}

/// Discovers test files to execute from a file or directory root.
///
/// If `root` is a file, returns it directly regardless of suffix. Otherwise,
/// recursively collects all `*_test.bf` files under `root` in sorted order.
///
/// # Errors
/// Returns an error string if `root` does not exist or directory traversal fails.
fn discover_test_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    if root.is_file() {
        return Ok(vec![root.to_path_buf()]);
    }
    if !root.exists() {
        return Err(format!("test path `{}` does not exist", root.display()));
    }
    let mut files = Vec::new();
    collect_test_files_recursive(root, &mut files)?;
    files.sort();
    Ok(files)
}

/// Recursively appends all `*_test.bf` files beneath `dir` to `out`.
///
/// Skips `target`, `.git`, and `node_modules` directories to avoid traversing
/// build artifacts or external metadata trees.
fn collect_test_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory `{}`: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read directory entry: {e}"))?;
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && matches!(name, "target" | ".git" | "node_modules")
            {
                continue;
            }
            collect_test_files_recursive(&path, out)?;
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.ends_with("_test.bf")
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Implements `bf test`: discovers, compiles, and executes zero-argument `test_*`
/// functions in isolated subprocess workers.
///
/// Each test runs in a fresh `bf __run-test` child process so crashes, panics,
/// exit assertions, and Perceus reference-counting statistics are isolated per
/// test case. When `--check-leaks` is set, passing tests fail if allocations
/// or sidecar buffers remain unbalanced or `live_bytes != 0`.
///
/// Accepts `--filter <pat>` (substring or wildcard glob), `--check-leaks`,
/// `--json`, `--nocapture` (ignored in JSON mode so stdout stays valid JSON),
/// `--locked`, and an optional target path (default `.`).
///
/// # Returns
/// [`ExitCode::SUCCESS`] if all tests pass, `1` if any test or compilation
/// fails (or the current executable cannot be located), and `2` on invalid CLI
/// arguments or missing test paths.
fn cmd_test(args: &[String]) -> ExitCode {
    let mut target_path: Option<PathBuf> = None;
    let mut filter: Option<String> = None;
    let mut check_leaks = false;
    let mut as_json = false;
    let mut nocapture = false;
    let mut locked = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--filter" => {
                i += 1;
                filter = args.get(i).cloned();
                if filter.as_ref().is_none_or(|v| v.starts_with('-')) {
                    eprintln!("--filter requires a pattern");
                    return ExitCode::from(2);
                }
            }
            s if s.starts_with("--filter=") => {
                filter = Some(s["--filter=".len()..].to_string());
            }
            "--check-leaks" => check_leaks = true,
            "--json" => as_json = true,
            "--nocapture" => nocapture = true,
            "--locked" => locked = true,
            flag if flag.starts_with('-') => {
                eprintln!("error: unknown flag `{flag}` for `bf test`");
                return ExitCode::from(2);
            }
            path => {
                if target_path.is_some() {
                    eprintln!("unexpected argument {path}");
                    return ExitCode::from(2);
                } else {
                    target_path = Some(PathBuf::from(path));
                }
            }
        }
        i += 1;
    }

    let mut root = target_path.unwrap_or_else(|| PathBuf::from("."));
    let stage = match bundles::prepare(&root, true, locked) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(s) = &stage {
        root = s.entry.clone();
    }
    let files = match discover_test_files(&root) {
        Ok(f) => f,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: failed to locate current executable: {e}");
            return ExitCode::from(1);
        }
    };

    let mut reports: Vec<TestCaseReport> = Vec::new();
    let mut passed_count = 0usize;
    let mut failed_count = 0usize;
    let mut worker_seq = 0usize;

    for file in &files {
        // Remap staged temporary paths back to the bundle's relative `test_dir` with POSIX separators.
        let file_label = if let Some(stage) = &stage {
            stage
                .test_dir
                .join(file.strip_prefix(&root).unwrap_or(file))
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/")
        } else {
            file.to_string_lossy().to_string()
        };
        // Tests always compile with checked integer arithmetic enabled.
        let compiled = match compile_file(file, true) {
            Ok((_, _, c)) => c,
            Err(err_msg) => {
                failed_count += 1;
                if !as_json {
                    println!("test {file_label}::<compile> ... FAILED");
                    eprintln!("{err_msg}");
                }
                reports.push(TestCaseReport {
                    file: file_label,
                    name: "<compile>".to_string(),
                    status: "failed",
                    duration_ms: 0,
                    message: Some(err_msg),
                    rc_stats: None,
                    stdout: None,
                    stderr: None,
                });
                continue;
            }
        };

        let test_fns: Vec<String> = compiled
            .hir
            .functions
            .iter()
            .filter(|f| f.is_test && f.params.is_empty())
            .map(|f| f.name.clone())
            .filter(|name| {
                filter
                    .as_deref()
                    .is_none_or(|pat| name.contains(pat) || glob_match(pat, name))
            })
            .collect();

        for fn_name in test_fns {
            worker_seq += 1;
            // Scope the IPC result file by parent PID and counter so concurrent runs never collide.
            let result_file = std::env::temp_dir().join(format!(
                "bf_test_res_{}_{}.json",
                std::process::id(),
                worker_seq
            ));
            let _ = fs::remove_file(&result_file);

            let start = Instant::now();
            let mut cmd = Command::new(&exe);
            cmd.args([
                "__run-test",
                &file.to_string_lossy(),
                &fn_name,
                "--result-file",
                &result_file.to_string_lossy(),
            ]);
            // Keep child output piped in `--json` mode so worker prints cannot corrupt the JSON stream.
            if nocapture && !as_json {
                cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
            } else {
                cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
            }

            let out_res = cmd.output();
            let duration_ms = start.elapsed().as_millis() as u64;

            let report = match out_res {
                Err(e) => TestCaseReport {
                    file: file_label.clone(),
                    name: fn_name.clone(),
                    status: "failed",
                    duration_ms,
                    message: Some(format!("failed to spawn test worker: {e}")),
                    rc_stats: None,
                    stdout: None,
                    stderr: None,
                },
                Ok(out) => {
                    let captured_stdout = if out.stdout.is_empty() {
                        None
                    } else {
                        Some(String::from_utf8_lossy(&out.stdout).into_owned())
                    };
                    let captured_stderr = if out.stderr.is_empty() {
                        None
                    } else {
                        Some(String::from_utf8_lossy(&out.stderr).into_owned())
                    };
                    if let Ok(json_text) = fs::read_to_string(&result_file) {
                        let _ = fs::remove_file(&result_file);
                        match serde_json::from_str::<TestRunResult>(&json_text) {
                            Ok(res) => {
                                let mut ok = res.passed;
                                let mut msg = res.message;
                                // Treat any unbalanced heap/sidecar allocation or residual live bytes as a failure.
                                if ok && check_leaks {
                                    let s = res.rc_stats;
                                    if s.allocs != s.frees
                                        || s.sidecars_alloc != s.sidecars_freed
                                        || s.live_bytes != 0
                                    {
                                        ok = false;
                                        msg = Some(format!(
                                            "memory leak detected (--check-leaks): allocs={}, frees={}, live_bytes={}, sidecars_alloc={}, sidecars_freed={}",
                                            s.allocs,
                                            s.frees,
                                            s.live_bytes,
                                            s.sidecars_alloc,
                                            s.sidecars_freed
                                        ));
                                    }
                                }
                                TestCaseReport {
                                    file: file_label.clone(),
                                    name: fn_name.clone(),
                                    status: if ok { "passed" } else { "failed" },
                                    duration_ms,
                                    message: msg,
                                    rc_stats: Some(res.rc_stats),
                                    stdout: captured_stdout,
                                    stderr: captured_stderr,
                                }
                            }
                            Err(e) => TestCaseReport {
                                file: file_label.clone(),
                                name: fn_name.clone(),
                                status: "failed",
                                duration_ms,
                                message: Some(format!("corrupted worker result JSON: {e}")),
                                rc_stats: None,
                                stdout: captured_stdout,
                                stderr: captured_stderr,
                            },
                        }
                    } else {
                        let code = out.status.code().unwrap_or(-1);
                        let stderr = captured_stderr
                            .as_deref()
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let msg = if stderr.is_empty() {
                            format!("worker terminated with exit code {code}")
                        } else {
                            format!("worker terminated with exit code {code}: {stderr}")
                        };
                        TestCaseReport {
                            file: file_label.clone(),
                            name: fn_name.clone(),
                            status: "failed",
                            duration_ms,
                            message: Some(msg),
                            rc_stats: None,
                            stdout: captured_stdout,
                            stderr: None,
                        }
                    }
                }
            };

            if report.status == "passed" {
                passed_count += 1;
            } else {
                failed_count += 1;
            }
            if !as_json {
                let tag = if report.status == "passed" {
                    "ok"
                } else {
                    "FAILED"
                };
                println!(
                    "test {}::{} ... {} ({}ms)",
                    report.file, report.name, tag, report.duration_ms
                );
                if let Some(s) = &report.stdout {
                    print!("{s}");
                    if !s.ends_with('\n') {
                        println!();
                    }
                }
                if let Some(s) = &report.stderr {
                    eprint!("{s}");
                    if !s.ends_with('\n') {
                        eprintln!();
                    }
                }
                if let Some(m) = &report.message {
                    eprintln!("  {m}");
                }
            }
            reports.push(report);
        }
    }

    let total = passed_count + failed_count;
    if as_json {
        let suite = TestSuiteReport {
            passed: passed_count,
            failed: failed_count,
            total,
            check_leaks,
            tests: reports,
        };
        println!("{}", serde_json::to_string_pretty(&suite).unwrap());
    } else {
        let overall = if failed_count == 0 { "ok" } else { "FAILED" };
        println!("\ntest result: {overall}. {passed_count} passed; {failed_count} failed");
    }

    if failed_count == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// Internal isolated worker: `bf __run-test <file.bf> <fn_name> --result-file <path>`.
///
/// Compiles `file.bf` with checked overflow, JIT-executes `fn_name`, and
/// serializes the [`TestRunResult`] (including RC stats) to `<result-file>`.
///
/// # Side Effects
/// Calls [`set_runtime_env`] and best-effort writes the JSON result file.
///
/// # Returns
/// [`ExitCode::SUCCESS`] when the test passes, `1` on test/compile/JIT failure,
/// and `2` if the internal invocation shape is invalid.
fn cmd_internal_run_test(args: &[String]) -> ExitCode {
    if args.len() < 4 || args[2] != "--result-file" {
        eprintln!("error: invalid internal `__run-test` invocation");
        return ExitCode::from(2);
    }
    let file_path = PathBuf::from(&args[0]);
    let fn_name = &args[1];
    let result_file = PathBuf::from(&args[3]);

    set_runtime_env(&file_path);

    let (_, _, compiled) = match compile_file(&file_path, true) {
        Ok(res) => res,
        Err(msg) => {
            eprint!("{msg}");
            return ExitCode::from(1);
        }
    };
    let jit = match bridge::jit(&file_path, &compiled.ir, false) {
        Ok(j) => j,
        Err(msg) => {
            eprintln!("codegen error: {msg}");
            return ExitCode::from(1);
        }
    };
    match jit.run_test(fn_name) {
        Ok(res) => {
            let passed = res.passed;
            if let Ok(text) = serde_json::to_string(&res) {
                let _ = fs::write(&result_file, text);
            }
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::from(1)
        }
    }
}

/// Internal isolated worker for `testing.expect_exit`: `bf __run-thunk <file.bf> <thunk_id>`.
///
/// Compiles `file.bf` with checked overflow, JIT-executes the lifted thunk
/// identified by `thunk_id`, and returns the thunk's exit code directly to the
/// parent runtime helper.
///
/// # Returns
/// The thunk's exit code cast to `u8`, `1` on compile/codegen/runtime error,
/// and `2` on invalid argument count or non-integer `thunk_id`.
fn cmd_internal_run_thunk(args: &[String]) -> ExitCode {
    if args.len() < 2 {
        eprintln!("error: invalid internal `__run-thunk` invocation");
        return ExitCode::from(2);
    }
    let file_path = PathBuf::from(&args[0]);
    let Ok(thunk_id) = args[1].parse::<usize>() else {
        eprintln!("error: invalid thunk id `{}`", args[1]);
        return ExitCode::from(2);
    };

    set_runtime_env(&file_path);

    let (_, _, compiled) = match compile_file(&file_path, true) {
        Ok(res) => res,
        Err(msg) => {
            eprint!("{msg}");
            return ExitCode::from(1);
        }
    };
    let jit = match bridge::jit(&file_path, &compiled.ir, false) {
        Ok(j) => j,
        Err(msg) => {
            eprintln!("codegen error: {msg}");
            return ExitCode::from(1);
        }
    };
    match jit.run_thunk(thunk_id) {
        Ok(code) => ExitCode::from(code as u8),
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::from(1)
        }
    }
}

/// Formats selected sections of a [`ClifDump`] with `; fn <name> (<pass>)` headers.
///
/// Selects `asm`, `pre-opt`, or `post-opt` text per function based on
/// `pass_name`. Compiler-generated `__bf_expect_exit_thunk_*` functions are
/// omitted unless an explicit `fn_filter` is provided.
fn format_clif(
    dump: &ClifDump,
    pass_name: &str,
    fn_filter: Option<&dyn Fn(&str) -> bool>,
) -> String {
    let mut out = String::new();
    for f in &dump.functions {
        if fn_filter.is_none() && f.name.starts_with("__bf_expect_exit_thunk_") {
            continue;
        }
        if let Some(flt) = fn_filter
            && !flt(&f.name)
        {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("; fn {} ({pass_name})\n", f.name));
        let text = if pass_name == "asm" {
            &f.asm
        } else if pass_name == "pre-opt" {
            &f.pre_opt
        } else {
            &f.post_opt
        };
        out.push_str(text);
        if !text.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// Simple `*` and `?` wildcard glob matcher for `--fn <glob>` / `--filter <pat>`.
///
/// Uses iterative single-star backtracking (`star_pi` / `star_ti`) instead of
/// recursion so matching runs in bounded space without exponential blowup.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    // Record the most recent `*` position and the text index where it began matching.
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
