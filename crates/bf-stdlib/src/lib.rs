//! Embedded Blowfish-written standard library (`stdlib/*.bf`).
//!
//! Modules live as real `.bf` source files under `stdlib/` and are embedded
//! directly into `bf` and `bf-analyzer` so standalone releases remain 100%
//! self-contained and offline. Set `BF_STDLIB_DIR` to override with a local
//! directory during standard library development.

use bf_diagnostics::{DiagnosticBag, SourceDb};
use bf_syntax::ast::{Block, Expr, ExprKind, InterpPart, Item, Program, StmtKind};
use bf_syntax::parse_source;
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;

/// Embedded `(canonical_module_name, relative_file_name, source)` table.
const EMBEDDED_MODULES: &[(&str, &str, &str)] = &[
    ("std::ascii", "ascii.bf", include_str!("../../../stdlib/ascii.bf")),
    ("std::fs", "fs.bf", include_str!("../../../stdlib/fs.bf")),
    ("std::time", "time.bf", include_str!("../../../stdlib/time.bf")),
    ("std::rand", "rand.bf", include_str!("../../../stdlib/rand.bf")),
    ("std::net", "net.bf", include_str!("../../../stdlib/net.bf")),
    ("std::http", "http.bf", include_str!("../../../stdlib/http.bf")),
    ("std::math", "math.bf", include_str!("../../../stdlib/math.bf")),
    ("std::str", "str.bf", include_str!("../../../stdlib/str.bf")),
    ("std::path", "path.bf", include_str!("../../../stdlib/path.bf")),
    ("std::iter", "iter.bf", include_str!("../../../stdlib/iter.bf")),
    ("std::json", "json.bf", include_str!("../../../stdlib/json.bf")),
];

/// Returns all Blowfish-written `std::*` module names shipped in `bf-stdlib`.
pub fn all_module_names() -> Vec<&'static str> {
    EMBEDDED_MODULES.iter().map(|(name, _, _)| *name).collect()
}

/// Looks up the Blowfish source for a `std::*` module name (e.g. `"std::math"`).
/// Honors `BF_STDLIB_DIR` if set and the matching `.bf` file exists on disk.
pub fn lookup(module_name: &str) -> Option<Cow<'static, str>> {
    let (_, rel_file, embedded) = EMBEDDED_MODULES
        .iter()
        .find(|(name, _, _)| *name == module_name)?;
    if let Some(dir) = std::env::var_os("BF_STDLIB_DIR") {
        let override_path = PathBuf::from(dir).join(rel_file);
        if let Ok(text) = std::fs::read_to_string(&override_path) {
            return Some(Cow::Owned(text));
        }
    }
    Some(Cow::Borrowed(*embedded))
}

fn collect_std_from_expr(expr: &Expr, out: &mut Vec<String>) {
    match &expr.kind {
        ExprKind::Path(parts) | ExprKind::TypeRef { path: parts, .. }
            if parts.len() >= 2 && parts[0] == "std" =>
        {
            let cand = format!("std::{}", parts[1]);
            if lookup(&cand).is_some() {
                out.push(cand);
            }
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Try(inner)
        | ExprKind::ArrayRepeat { elem: inner, .. } => collect_std_from_expr(inner, out),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Coalesce { lhs, rhs } => {
            collect_std_from_expr(lhs, out);
            collect_std_from_expr(rhs, out);
        }
        ExprKind::Call { callee, args, .. } => {
            collect_std_from_expr(callee, out);
            for a in args {
                collect_std_from_expr(&a.expr, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. }
        | ExprKind::OptMethodCall { receiver, args, .. } => {
            collect_std_from_expr(receiver, out);
            for a in args {
                collect_std_from_expr(&a.expr, out);
            }
        }
        ExprKind::FieldAccess { receiver, .. }
        | ExprKind::TupleIndex { receiver, .. }
        | ExprKind::OptFieldAccess { receiver, .. }
        | ExprKind::OptTupleIndex { receiver, .. } => collect_std_from_expr(receiver, out),
        ExprKind::Index { receiver, index } => {
            collect_std_from_expr(receiver, out);
            collect_std_from_expr(index, out);
        }
        ExprKind::TupleLit(elems) | ExprKind::ArrayLit(elems) | ExprKind::Tag { args: elems, .. } => {
            for e in elems {
                collect_std_from_expr(e, out);
            }
        }
        ExprKind::RecordLit { base, fields } | ExprKind::NominalRecordLit { base, fields, .. } => {
            if let Some(b) = base {
                collect_std_from_expr(b, out);
            }
            for f in fields {
                collect_std_from_expr(&f.value, out);
            }
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(s) = start {
                collect_std_from_expr(s, out);
            }
            if let Some(e) = end {
                collect_std_from_expr(e, out);
            }
        }
        ExprKind::InterpStr(parts) => {
            for p in parts {
                if let InterpPart::Expr(e) = p {
                    collect_std_from_expr(e, out);
                }
            }
        }
        ExprKind::Block(b) | ExprKind::Loop { body: b } | ExprKind::Closure { body: b, .. } => {
            collect_std_from_block(b, out);
        }
        ExprKind::Spawn { capacity, body, .. } => {
            if let Some(c) = capacity {
                collect_std_from_expr(c, out);
            }
            collect_std_from_block(body, out);
        }
        ExprKind::If {
            cond,
            then_block,
            else_branch,
        } => {
            collect_std_from_expr(cond, out);
            collect_std_from_block(then_block, out);
            if let Some(eb) = else_branch {
                collect_std_from_expr(eb, out);
            }
        }
        ExprKind::IfLet {
            scrutinee,
            then_block,
            else_branch,
            ..
        } => {
            collect_std_from_expr(scrutinee, out);
            collect_std_from_block(then_block, out);
            if let Some(eb) = else_branch {
                collect_std_from_expr(eb, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_std_from_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_std_from_expr(g, out);
                }
                collect_std_from_expr(&arm.body, out);
            }
        }
        ExprKind::Return { value } | ExprKind::Break { value } => {
            if let Some(e) = value {
                collect_std_from_expr(e, out);
            }
        }
        _ => {}
    }
}

fn collect_std_from_block(block: &Block, out: &mut Vec<String>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let { value, .. } | StmtKind::Assign { value, .. } => {
                collect_std_from_expr(value, out)
            }
            StmtKind::While { cond, body } => {
                collect_std_from_expr(cond, out);
                collect_std_from_block(body, out);
            }
            StmtKind::WhileLet {
                scrutinee, body, ..
            } => {
                collect_std_from_expr(scrutinee, out);
                collect_std_from_block(body, out);
            }
            StmtKind::For { iter, body, .. } => {
                collect_std_from_expr(iter, out);
                collect_std_from_block(body, out);
            }
            StmtKind::Expr(e) => collect_std_from_expr(e, out),
        }
    }
    if let Some(tail) = &block.tail_expr {
        collect_std_from_expr(tail, out);
    }
}

fn collect_std_from_program(program: &Program, out: &mut Vec<String>) {
    for item in &program.items {
        match item {
            Item::Use(u) => {
                if u.path.len() >= 2 && u.path[0].node == "std" {
                    let cand = format!("std::{}", u.path[1].node);
                    if lookup(&cand).is_some() {
                        out.push(cand);
                    }
                } else if u.path.len() == 1 && u.path[0].node == "std" {
                    for member in &u.group {
                        let cand = format!("std::{}", member.name.node);
                        if lookup(&cand).is_some() {
                            out.push(cand);
                        }
                    }
                }
            }
            Item::Fn(f) => collect_std_from_block(&f.body, out),
            Item::Impl(imp) => {
                for m in &imp.methods {
                    collect_std_from_block(&m.body, out);
                }
            }
            Item::Interface(iface) => {
                for m in &iface.methods {
                    collect_std_from_block(&m.body, out);
                }
            }
            Item::Const(c) => collect_std_from_expr(&c.value, out),
            _ => {}
        }
    }
}

/// Loads all Blowfish-written `std::*` modules referenced (directly or transitively)
/// by `programs`, returning them in dependency order ready to prepend to `ModuleInput`s.
pub fn load_std_modules(
    programs: &[&Program],
    db: &mut SourceDb,
    diags: &mut DiagnosticBag,
) -> Result<Vec<(String, Program)>, String> {
    let mut visited = HashSet::new();
    let mut loaded = Vec::new();
    let mut initial = Vec::new();
    for p in programs {
        collect_std_from_program(p, &mut initial);
    }
    for mod_name in initial {
        load_one(&mod_name, db, diags, &mut visited, &mut loaded)?;
    }
    Ok(loaded)
}

fn load_one(
    mod_name: &str,
    db: &mut SourceDb,
    diags: &mut DiagnosticBag,
    visited: &mut HashSet<String>,
    loaded: &mut Vec<(String, Program)>,
) -> Result<(), String> {
    if !visited.insert(mod_name.to_string()) {
        return Ok(());
    }
    let Some(src) = lookup(mod_name) else {
        return Ok(());
    };
    let display_path = format!("<{mod_name}>");
    let text = src.into_owned();
    let file_id = db.add_str(display_path, &text);
    let ast = parse_source(db, file_id, diags);
    if diags.has_errors() {
        return Err(diags.render_all(db));
    }
    let mut transitive = Vec::new();
    collect_std_from_program(&ast, &mut transitive);
    for dep in transitive {
        load_one(&dep, db, diags, visited, loaded)?;
    }
    loaded.push((mod_name.to_string(), ast));
    Ok(())
}
