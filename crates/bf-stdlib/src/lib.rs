//! Embedded Blowfish-written standard library (`stdlib/*.bf`).
//!
//! Standard library modules are authored as real `.bf` source files under the
//! repository's `stdlib/` directory and compiled directly into this crate via
//! `include_str!`. Both `bf` (`bf-cli`) and `bf-analyzer` consume this crate so
//! standalone releases remain 100% self-contained and work offline.
//!
//! # Public API
//! - [`all_module_names`] enumerates every shipped `std::*` module.
//! - [`lookup`] retrieves the source text for a module, honoring an optional
//!   `BF_STDLIB_DIR` environment override during standard library development.
//! - [`load_std_modules`] scans parsed user [`Program`]s for direct and
//!   transitive `std::*` references, parses the needed modules into a
//!   [`SourceDb`], and returns them in dependency order ready to prepend to
//!   downstream `ModuleInput` lists.

use bf_diagnostics::{DiagnosticBag, SourceDb};
use bf_syntax::ast::{
    Block, Expr, ExprKind, FnDecl, InterpPart, Item, Program, StmtKind, TypeArg, TypeExpr,
    TypeExprKind, TypeParam,
};
use bf_syntax::parse_source;
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;

/// Registry of embedded standard library modules as
/// `(canonical_module_name, relative_file_name, embedded_source)` triples.
///
/// This table is the single source of truth for which `std::*` modules are
/// backed by Blowfish source files in `bf-stdlib`. When `BF_STDLIB_DIR` is set,
/// `relative_file_name` is joined onto that directory to look for a local
/// override; otherwise `embedded_source` (baked in at compile time) is used.
const EMBEDDED_MODULES: &[(&str, &str, &str)] = &[
    ("std::vec", "vec.bf", include_str!("../../../stdlib/vec.bf")),
    ("std::map", "map.bf", include_str!("../../../stdlib/map.bf")),
    ("std::buffer", "buffer.bf", include_str!("../../../stdlib/buffer.bf")),
    ("std::collections", "collections.bf", include_str!("../../../stdlib/collections.bf")),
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

/// Returns the canonical names of all Blowfish-written `std::*` modules
/// shipped in `bf-stdlib`, in [`EMBEDDED_MODULES`] declaration order.
pub fn all_module_names() -> Vec<&'static str> {
    EMBEDDED_MODULES.iter().map(|(name, _, _)| *name).collect()
}

/// Looks up the Blowfish source text for a canonical `std::*` module name
/// (such as `"std::math"`).
///
/// If the `BF_STDLIB_DIR` environment variable is set and the corresponding
/// `.bf` file exists and is readable as UTF-8, that file's contents are
/// returned as [`Cow::Owned`]. Otherwise, the compile-time embedded source is
/// returned as [`Cow::Borrowed`].
///
/// # Arguments
/// - `module_name`: Canonical module name (e.g. `"std::json"`).
///
/// # Returns
/// `Some(source)` if `module_name` is registered in [`EMBEDDED_MODULES`], or
/// `None` for unknown or non-embedded modules. Because `BF_STDLIB_DIR` is only
/// consulted after matching an entry in [`EMBEDDED_MODULES`], it overrides
/// existing modules rather than introducing new ones.
pub fn lookup(module_name: &str) -> Option<Cow<'static, str>> {
    let (_, rel_file, embedded) = EMBEDDED_MODULES
        .iter()
        .find(|(name, _, _)| *name == module_name)?;
    if let Some(dir) = std::env::var_os("BF_STDLIB_DIR") {
        let override_path = PathBuf::from(dir).join(rel_file);
        // Silently fall back to the embedded copy if the override file is missing or unreadable.
        if let Ok(text) = std::fs::read_to_string(&override_path) {
            return Some(Cow::Owned(text));
        }
    }
    Some(Cow::Borrowed(*embedded))
}

/// Maps prelude collection nominal names to their backing Blowfish stdlib modules.
fn prelude_collection_module(name: &str) -> Option<&'static str> {
    match name {
        "Vec" => Some("std::vec"),
        "Map" => Some("std::map"),
        "Buffer" => Some("std::buffer"),
        _ => None,
    }
}

/// Scans a type expression for qualified `std::*` paths and prelude collection references
/// (`Vec`, `Map`, `Buffer`).
fn collect_std_from_type(ty: &TypeExpr, out: &mut Vec<String>) {
    match &ty.kind {
        TypeExprKind::Named { path, args } => {
            if path.len() >= 2 && path[0] == "std" {
                let cand = format!("std::{}", path[1]);
                if lookup(&cand).is_some() {
                    out.push(cand);
                }
            } else if path.len() == 1
                && let Some(m) = prelude_collection_module(&path[0])
            {
                out.push(m.to_string());
            }
            for a in args {
                if let TypeArg::Type(t) = a {
                    collect_std_from_type(t, out);
                }
            }
        }
        TypeExprKind::Dyn(bounds) | TypeExprKind::Tuple(bounds) => {
            for t in bounds {
                collect_std_from_type(t, out);
            }
        }
        TypeExprKind::Array { elem, .. } | TypeExprKind::Nullable(elem) => {
            collect_std_from_type(elem, out);
        }
        TypeExprKind::Record { fields, .. } => {
            for f in fields {
                collect_std_from_type(&f.ty, out);
            }
        }
        TypeExprKind::Variant { arms, .. } => {
            for arm in arms {
                for p in &arm.payload {
                    collect_std_from_type(p, out);
                }
            }
        }
        TypeExprKind::Fn { params, ret, .. } => {
            for p in params {
                collect_std_from_type(p, out);
            }
            if let Some(r) = ret {
                collect_std_from_type(r, out);
            }
        }
        TypeExprKind::Unit => {}
    }
}

/// Scans type-parameter bounds and annotations for stdlib/prelude references.
fn collect_std_from_type_params(params: &[TypeParam], out: &mut Vec<String>) {
    for tp in params {
        match tp {
            TypeParam::Type { bounds, .. } => {
                for b in bounds {
                    collect_std_from_type(b, out);
                }
            }
            TypeParam::Const { ty, .. } => collect_std_from_type(ty, out),
            TypeParam::Row { .. } => {}
        }
    }
}

/// Scans a function declaration's signature and body for stdlib/prelude references.
fn collect_std_from_fn(f: &FnDecl, out: &mut Vec<String>) {
    if let Some(assoc) = &f.assoc_type
        && assoc.len() == 1
        && let Some(m) = prelude_collection_module(&assoc[0].node)
    {
        out.push(m.to_string());
    }
    collect_std_from_type_params(&f.type_params, out);
    for p in &f.params {
        if let Some(ty) = &p.ty {
            collect_std_from_type(ty, out);
        }
    }
    if let Some(ret) = &f.ret_type {
        collect_std_from_type(ret, out);
    }
    collect_std_from_block(&f.body, out);
}

/// Recursively traverses an expression AST node, appending any referenced
/// embedded `std::<module>` names (including prelude `Vec`/`Map`/`Buffer`) to `out`.
fn collect_std_from_expr(expr: &Expr, out: &mut Vec<String>) {
    match &expr.kind {
        ExprKind::Path(parts) => {
            if parts.len() >= 2 && parts[0] == "std" {
                let cand = format!("std::{}", parts[1]);
                if lookup(&cand).is_some() {
                    out.push(cand);
                }
            } else if parts.len() == 1
                && let Some(m) = prelude_collection_module(&parts[0])
            {
                out.push(m.to_string());
            }
        }
        ExprKind::TypeRef { path, type_args } => {
            if path.len() >= 2 && path[0] == "std" {
                let cand = format!("std::{}", path[1]);
                if lookup(&cand).is_some() {
                    out.push(cand);
                }
            } else if path.len() == 1
                && let Some(m) = prelude_collection_module(&path[0])
            {
                out.push(m.to_string());
            }
            for a in type_args {
                if let TypeArg::Type(t) = a {
                    collect_std_from_type(t, out);
                }
            }
        }
        ExprKind::Ident(name) => {
            if let Some(m) = prelude_collection_module(name) {
                out.push(m.to_string());
            }
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Try(inner)
        | ExprKind::ArrayRepeat { elem: inner, .. } => collect_std_from_expr(inner, out),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Coalesce { lhs, rhs } => {
            collect_std_from_expr(lhs, out);
            collect_std_from_expr(rhs, out);
        }
        ExprKind::Call {
            callee,
            type_args,
            args,
        } => {
            collect_std_from_expr(callee, out);
            for a in type_args {
                if let TypeArg::Type(t) = a {
                    collect_std_from_type(t, out);
                }
            }
            for a in args {
                collect_std_from_expr(&a.expr, out);
            }
        }
        ExprKind::MethodCall {
            receiver,
            method,
            type_args,
            args,
        }
        | ExprKind::OptMethodCall {
            receiver,
            method,
            type_args,
            args,
        } => {
            // Iterator/Range `.map`/`.filter` desugars onto `std::vec::Vec`.
            if matches!(method.node.as_str(), "map" | "filter") {
                out.push("std::vec".to_string());
            }
            collect_std_from_expr(receiver, out);
            for a in type_args {
                if let TypeArg::Type(t) = a {
                    collect_std_from_type(t, out);
                }
            }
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
        ExprKind::RecordLit { base, fields } => {
            if let Some(b) = base {
                collect_std_from_expr(b, out);
            }
            for f in fields {
                collect_std_from_expr(&f.value, out);
            }
        }
        ExprKind::NominalRecordLit {
            path,
            type_args,
            base,
            fields,
        } => {
            if path.len() >= 2 && path[0] == "std" {
                let cand = format!("std::{}", path[1]);
                if lookup(&cand).is_some() {
                    out.push(cand);
                }
            } else if path.len() == 1
                && let Some(m) = prelude_collection_module(&path[0])
            {
                out.push(m.to_string());
            }
            for a in type_args {
                if let TypeArg::Type(t) = a {
                    collect_std_from_type(t, out);
                }
            }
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
        ExprKind::Block(b) | ExprKind::Loop { body: b } => {
            collect_std_from_block(b, out);
        }
        ExprKind::Closure {
            params,
            ret_type,
            body,
            ..
        } => {
            for p in params {
                if let Some(ty) = &p.ty {
                    collect_std_from_type(ty, out);
                }
            }
            if let Some(ret) = ret_type {
                collect_std_from_type(ret, out);
            }
            collect_std_from_block(body, out);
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

/// Traverses every statement and optional tail expression in `block`,
/// collecting referenced embedded `std::*` module names into `out`.
fn collect_std_from_block(block: &Block, out: &mut Vec<String>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let { ty, value, .. } => {
                if let Some(t) = ty {
                    collect_std_from_type(t, out);
                }
                collect_std_from_expr(value, out);
            }
            StmtKind::Assign { value, .. } => {
                collect_std_from_expr(value, out);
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

/// Scans top-level items in `program` for direct references to embedded
/// `std::*` modules and prelude collection types (`Vec`, `Map`, `Buffer`).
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
            Item::Type(t) => {
                collect_std_from_type_params(&t.type_params, out);
                collect_std_from_type(&t.body, out);
            }
            Item::Alias(a) => {
                collect_std_from_type_params(&a.type_params, out);
                collect_std_from_type(&a.body, out);
            }
            Item::Fn(f) => collect_std_from_fn(f, out),
            Item::Impl(imp) => {
                collect_std_from_type_params(&imp.type_params, out);
                collect_std_from_type(&imp.interface, out);
                collect_std_from_type(&imp.target, out);
                for (_, ty) in &imp.associated {
                    collect_std_from_type(ty, out);
                }
                for m in &imp.methods {
                    collect_std_from_fn(m, out);
                }
            }
            Item::Interface(iface) => {
                collect_std_from_type_params(&iface.type_params, out);
                for s in &iface.supers {
                    collect_std_from_type(s, out);
                }
                for (_, bounds) in &iface.associated {
                    for b in bounds {
                        collect_std_from_type(b, out);
                    }
                }
                for m in &iface.methods {
                    collect_std_from_fn(m, out);
                }
            }
            Item::Const(c) => {
                collect_std_from_type(&c.ty, out);
                collect_std_from_expr(&c.value, out);
            }
        }
    }
}

/// Discovers, registers, and parses all Blowfish-written `std::*` modules
/// referenced (directly or transitively) by `programs`.
///
/// Returned `(module_name, program)` pairs are emitted in post-order dependency
/// order (dependencies before dependents), ready to be prepended to downstream
/// `ModuleInput` lists. Each module is loaded at most once even if referenced
/// repeatedly or involved in a mutual dependency cycle.
///
/// # Arguments
/// - `programs`: Parsed root programs whose imports and bodies seed discovery.
/// - `db`: Source database receiving each loaded stdlib module under a virtual
///   display name (`"<std::...>"`).
/// - `diags`: Diagnostic accumulator used during lexing and parsing.
///
/// # Returns
/// A deduplicated vector of `(canonical_name, parsed_program)` pairs ordered so
/// that transitive dependencies precede the modules that reference them.
///
/// # Errors
/// Returns rendered diagnostics via [`DiagnosticBag::render_all`] if
/// `diags.has_errors()` is true after parsing any loaded stdlib module (note
/// that this also triggers immediately if `diags` already contained errors
/// prior to calling this function).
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

/// Recursively loads `mod_name` and all of its transitive `std::*`
/// dependencies in post-order.
///
/// Inserts `mod_name` into `visited` before reading, parsing, or recursing so
/// duplicate references are skipped and cyclic dependencies between stdlib
/// modules terminate cleanly. Each loaded module is appended to `loaded` only
/// after its own dependencies have been loaded.
///
/// # Arguments
/// - `mod_name`: Canonical `std::*` module name to load.
/// - `db`: Source database where the module text is registered.
/// - `diags`: Diagnostic bag collecting lex/parse errors.
/// - `visited`: Set of module names already processed or currently in progress.
/// - `loaded`: Post-order accumulator of `(module_name, ast)` pairs.
///
/// # Errors
/// Returns [`DiagnosticBag::render_all`] if parsing fails (or if `diags`
/// already holds errors).
fn load_one(
    mod_name: &str,
    db: &mut SourceDb,
    diags: &mut DiagnosticBag,
    visited: &mut HashSet<String>,
    loaded: &mut Vec<(String, Program)>,
) -> Result<(), String> {
    // Mark visited upfront to deduplicate repeated references and break import cycles.
    if !visited.insert(mod_name.to_string()) {
        return Ok(());
    }
    let Some(src) = lookup(mod_name) else {
        return Ok(());
    };
    // Angle-bracketed virtual name distinguishes embedded stdlib sources from disk paths.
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
    // Append after recursing so dependencies precede dependents in `loaded`.
    loaded.push((mod_name.to_string(), ast));
    Ok(())
}
