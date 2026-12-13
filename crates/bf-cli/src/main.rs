//! `bf` CLI — Sprint 1 (`bf run` and `bf dump <ast|hir|perceus|clif>`).
//!
//! Commands:
//! - `bf run <file.bf> [--emit=ast,hir,perceus,clif] [--checked-overflow] [--no-checked-overflow]`
//! - `bf dump <ast|hir|perceus|clif> <file.bf> [--fn <glob>] [--pass <P>] [--json] [-o <out>]`

use bf_codegen::ClifDump;
use bf_diagnostics::{DiagnosticBag, SourceDb};
use bf_hir::HirProgram;
use bf_ir::{IrModule, LowerOptions, PerceusFnStats};
use bf_syntax::ast::Program;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

struct CompiledPipeline {
    ast: Program,
    hir: HirProgram,
    ir: IrModule,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    match args[0].as_str() {
        "run" => cmd_run(&args[1..]),
        "dump" => cmd_dump(&args[1..]),
        other => {
            eprintln!("error: unknown subcommand `{other}`\n");
            print_usage();
            ExitCode::from(2)
        }
    }
}

fn print_usage() {
    eprintln!(
        "Blowfish Compiler & Runtime (bf) — Sprint 1\n\
         \n\
         USAGE:\n\
         \x20 bf run <file.bf> [--emit=ast,hir,perceus,clif] [--checked-overflow | --no-checked-overflow]\n\
         \x20 bf dump <ast|hir|perceus|clif> <file.bf> [--fn <glob>] [--pass <pre-opt|post-opt|pre-rc|post-borrow|post-rc|post-fbip>] [--json] [-o <out>]\n"
    );
}

fn compile_file(
    path: &Path,
    checked_overflow: bool,
) -> Result<(SourceDb, DiagnosticBag, CompiledPipeline), String> {
    let bytes = fs::read(path)
        .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
    let mut db = SourceDb::new();
    let mut diags = DiagnosticBag::new();
    let file_id = match db.add_bytes(path.to_string_lossy(), &bytes) {
        Ok(id) => id,
        Err(diag) => {
            diags.push(diag);
            return Err(diags.render_all(&db));
        }
    };

    let ast = bf_syntax::parse_source(&db, file_id, &mut diags);
    if diags.has_errors() {
        return Err(diags.render_all(&db));
    }

    let hir = bf_types::check_program(&ast, &mut diags);
    if diags.has_errors() {
        return Err(diags.render_all(&db));
    }

    let ir = bf_ir::lower_program(&hir, LowerOptions { checked_overflow });
    if let Err(errs) = bf_ir::verify_module(&ir) {
        let msg = errs
            .into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return Err(msg);
    }

    Ok((db, diags, CompiledPipeline { ast, hir, ir }))
}

fn cmd_run(args: &[String]) -> ExitCode {
    let mut file: Option<PathBuf> = None;
    let mut emit_stages: Vec<String> = Vec::new();
    let mut checked_overflow = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--checked-overflow" => checked_overflow = true,
            "--no-checked-overflow" => checked_overflow = false,
            s if s.starts_with("--emit=") => {
                for st in s["--emit=".len()..].split(',') {
                    if !st.is_empty() {
                        emit_stages.push(st.to_string());
                    }
                }
            }
            "--emit" => {
                i += 1;
                if i < args.len() {
                    for st in args[i].split(',') {
                        if !st.is_empty() {
                            emit_stages.push(st.to_string());
                        }
                    }
                }
            }
            "--" => break,
            flag if flag.starts_with('-') => {
                eprintln!("error: unknown flag `{flag}` for `bf run`");
                return ExitCode::from(2);
            }
            path => {
                if file.is_none() {
                    file = Some(PathBuf::from(path));
                }
            }
        }
        i += 1;
    }

    let Some(file_path) = file else {
        eprintln!("error: `bf run` requires a `.bf` file path");
        return ExitCode::from(2);
    };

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

    let jit = match bf_codegen::compile_jit(&compiled.ir) {
        Ok(j) => j,
        Err(msg) => {
            eprintln!("codegen error: {msg}");
            return ExitCode::from(1);
        }
    };

    if !emit_stages.is_empty() {
        let stem = file_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("out");
        for st in &emit_stages {
            let content = match st.as_str() {
                "ast" => bf_syntax::ast::format_program(&compiled.ast, None),
                "hir" => bf_hir::format_program(&compiled.hir, None),
                "perceus" => bf_ir::format_module(&compiled.ir, None),
                "clif" => format_clif(&jit.clif, "post-opt", None),
                other => {
                    eprintln!("error: unknown `--emit` stage `{other}` (expected ast, hir, perceus, clif)");
                    return ExitCode::from(2);
                }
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

fn cmd_dump(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("error: `bf dump` requires a stage (`ast`, `hir`, `perceus`, `clif`)");
        return ExitCode::from(2);
    }
    let stage = args[0].as_str();
    if !matches!(stage, "ast" | "hir" | "perceus" | "clif") {
        eprintln!("error: unsupported dump stage `{stage}` (expected `ast`, `hir`, `perceus`, or `clif`)");
        return ExitCode::from(2);
    }

    let mut file: Option<PathBuf> = None;
    let mut fn_glob: Option<String> = None;
    let mut pass: Option<String> = None;
    let mut as_json = false;
    let mut out_path: Option<PathBuf> = None;
    let mut checked_overflow = true;

    let mut i = 1;
    while i < args.len() {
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
                if file.is_none() {
                    file = Some(PathBuf::from(path));
                }
            }
        }
        i += 1;
    }

    let Some(file_path) = file else {
        eprintln!("error: `bf dump {stage}` requires a `.bf` file path");
        return ExitCode::from(2);
    };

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

    let filter_box: Option<Box<dyn Fn(&str) -> bool>> = fn_glob
        .as_ref()
        .map(|pat| {
            let p = pat.clone();
            Box::new(move |name: &str| glob_match(&p, name)) as Box<dyn Fn(&str) -> bool>
        });
    let filter_ref = filter_box.as_deref();

    let output = match stage {
        "ast" => {
            if as_json {
                serde_json::to_string_pretty(&compiled.ast).unwrap()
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
            let pass_name = pass.as_deref().unwrap_or("post-fbip");
            if !matches!(pass_name, "pre-rc" | "post-borrow" | "post-rc" | "post-fbip") {
                eprintln!(
                    "error: unknown perceus pass `{pass_name}` (expected pre-rc, post-borrow, post-rc, post-fbip)"
                );
                return ExitCode::from(2);
            }
            if as_json {
                #[derive(Serialize)]
                struct PerceusFnJson {
                    name: String,
                    pass: String,
                    effects: Vec<String>,
                    stats: PerceusFnStats,
                    ir: String,
                }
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
                    .filter(|f| filter_ref.is_none_or(|flt| flt(&f.name)))
                    .map(|f| PerceusFnJson {
                        name: f.name.clone(),
                        pass: pass_name.to_string(),
                        effects: f.effects.iter().map(|e| e.to_string()).collect(),
                        stats: f.stats(),
                        ir: bf_ir::format_function_to_string(f, &compiled.ir.string_table),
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
        "clif" => {
            let pass_name = pass.as_deref().unwrap_or("post-opt");
            if !matches!(pass_name, "pre-opt" | "post-opt") {
                eprintln!("error: unknown clif pass `{pass_name}` (expected pre-opt or post-opt)");
                return ExitCode::from(2);
            }
            let jit = match bf_codegen::compile_jit(&compiled.ir) {
                Ok(j) => j,
                Err(msg) => {
                    eprintln!("codegen error: {msg}");
                    return ExitCode::from(1);
                }
            };
            if as_json {
                #[derive(Serialize)]
                struct ClifFnJson {
                    name: String,
                    pass: String,
                    clif_inst_count: usize,
                    clif: String,
                }
                #[derive(Serialize)]
                struct ClifDumpJson {
                    stage: &'static str,
                    pass: String,
                    functions: Vec<ClifFnJson>,
                }
                let functions = jit
                    .clif
                    .functions
                    .iter()
                    .filter(|f| filter_ref.is_none_or(|flt| flt(&f.name)))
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
                format_clif(&jit.clif, pass_name, filter_ref)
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

fn format_clif(
    dump: &ClifDump,
    pass_name: &str,
    fn_filter: Option<&dyn Fn(&str) -> bool>,
) -> String {
    let mut out = String::new();
    for f in &dump.functions {
        if let Some(flt) = fn_filter
            && !flt(&f.name)
        {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("; fn {} ({pass_name})\n", f.name));
        let text = if pass_name == "pre-opt" {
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

/// Simple `*` and `?` wildcard glob matcher for `--fn <glob>`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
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
