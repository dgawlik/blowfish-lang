//! Persistent, source-only editor analysis worker.
//!
//! Reads newline-delimited JSON snapshots from `stdin` and writes JSON replies
//! to `stdout`. Each request carries a complete list of modules in dependency
//! order, with the final element serving as the root (active editor) module.
//! The worker performs no filesystem reads, package builds, JIT compilation, or
//! execution of user code.
//!
//! # Protocol
//! - **Request**: JSON array of [`Module`] objects (`[{"name", "text", "imports"}, ...]`).
//! - **Response**: `{"diagnostics": [...], "types": [...]}` on success, where
//!   all span offsets are UTF-16 code-unit offsets (matching VS Code), or
//!   `{"error": "<message>"}` on malformed input, empty snapshots, or compiler
//!   panics.
//!
//! Diagnostic severities are encoded numerically as `1` (error) and `2`
//! (warning), and `types` entries are encoded as `[start, end, name, fields]`
//! tuples for source sites in the root module.

use bf_diagnostics::{DiagnosticBag, Severity, SourceDb};
use bf_syntax::ast::{Item, Program};
use bf_types::ModuleInput;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};

/// A single source file within an editor analysis snapshot.
#[derive(Deserialize)]
struct Module {
    /// Canonical module name used for diagnostics and cross-module resolution.
    name: String,
    /// Full UTF-8 source text of the module.
    text: String,
    /// Per-module import namespace mapping local module paths (joined by `"::"`)
    /// to canonical module names.
    ///
    /// Each package has its own import namespace. Two packages can both
    /// have a local `"model"` module without referring to the same file.
    imports: HashMap<String, String>,
}

/// Rewrites non-`std` `use` declarations in `program` to canonical module names
/// using the module's local `imports` map.
///
/// Grouped imports (such as `use pkg::{a, b as c}`) are flattened into
/// individual `use` items so each entry can be resolved independently. For each
/// declaration, the longest matching prefix in `imports` is replaced with its
/// target name.
///
/// # Arguments
/// - `program`: Parsed AST whose top-level `Item::Use` nodes are rewritten in place.
/// - `imports`: Map from package-local `"::"`-delimited paths to canonical module names.
fn qualify(program: &mut Program, imports: &HashMap<String, String>) {
    if imports.is_empty() {
        return;
    }
    let mut items = Vec::new();
    for item in std::mem::take(&mut program.items) {
        let Item::Use(mut decl) = item else {
            items.push(item);
            continue;
        };
        // Standard library imports resolve against the built-in `std::*`
        // namespace rather than package-local import mappings.
        if decl.path.first().is_none_or(|p| p.node == "std") {
            items.push(Item::Use(decl));
            continue;
        }
        let group = std::mem::take(&mut decl.group);
        let mut add = |mut u: bf_syntax::ast::UseDecl| {
            let path: Vec<_> = u.path.iter().map(|p| p.node.clone()).collect();
            // Match the longest prefix first so more specific mappings override
            // shorter parent module aliases.
            for n in (1..=path.len()).rev() {
                if let Some(target) = imports.get(&path[..n].join("::")) {
                    // When rewriting the entire path without an explicit alias,
                    // preserve the original leaf segment so references in the
                    // module keep binding to the expected local name.
                    if n == path.len() && u.alias.is_none() {
                        u.alias = u.path.last().cloned();
                    }
                    u.path.drain(..n - 1);
                    u.path[0].node.clone_from(target);
                    break;
                }
            }
            items.push(Item::Use(u));
        };
        if group.is_empty() {
            add(decl);
        } else {
            // Expand grouped imports into standalone declarations so each
            // member can match a distinct entry in `imports`.
            for member in group {
                let mut u = decl.clone();
                u.path.push(member.name);
                u.alias = member.alias;
                add(u);
            }
        }
    }
    program.items = items;
}

/// Builds a closure that converts UTF-8 byte offsets in `text` to UTF-16
/// code-unit offsets.
///
/// Compiler spans are byte ranges, whereas editors such as VS Code count UTF-16
/// code units. For ASCII inputs no lookup table is allocated; for non-ASCII
/// inputs a dense byte-indexed table (including the EOF position) is built once
/// per file. Offsets past `text.len()` are clamped to EOF.
///
/// # Arguments
/// - `text`: Source text whose byte-to-UTF-16 mapping is precomputed.
///
/// # Returns
/// A total mapping function from byte offset to UTF-16 code-unit offset.
fn offsets(text: &str) -> impl Fn(usize) -> usize + use<> {
    let len = text.len();
    let mut table = Vec::new();
    if !text.is_ascii() {
        let mut pos = 0;
        for c in text.chars() {
            table.extend(std::iter::repeat_n(pos, c.len_utf8()));
            pos += c.len_utf16();
        }
        // Include the EOF position so spans ending at `text.len()` map cleanly.
        table.push(pos);
    }
    // For ASCII text `table` is empty and `unwrap_or(n)` acts as the clamped identity.
    move |n| {
        let n = n.min(len);
        table.get(n).copied().unwrap_or(n)
    }
}

/// Parses, qualifies, and type-checks a dependency-ordered module snapshot.
///
/// The last module in `modules` is treated as the root (active editor) file.
/// When parsing produces no errors, referenced Blowfish-written `std::*`
/// modules are loaded via [`bf_stdlib::load_std_modules`] and prepended before
/// running [`bf_types::analyze_modules`].
///
/// # Arguments
/// - `modules`: Non-empty list of [`Module`] snapshots ordered from dependencies
///   to the root module.
///
/// # Returns
/// A JSON object with `"diagnostics"` (for all caller-supplied modules) and
/// `"types"` (for the root module only), or `{"error": "missing root module"}`
/// when `modules` is empty.
///
/// # Edge Conditions
/// - Any lex/parse error skips stdlib loading and type checking, returning an
///   empty `"types"` array alongside the syntax diagnostics.
/// - Errors from `load_std_modules` fall back to an empty stdlib list so
///   analysis can still report type diagnostics against user modules.
fn analyze(modules: Vec<Module>) -> Value {
    let Some(root) = modules.len().checked_sub(1) else {
        return json!({"error":"missing root module"});
    };
    let mut db = SourceDb::new();
    let mut diags = DiagnosticBag::new();
    let mut programs = Vec::new();
    let mut positions = Vec::new();
    // Caller-supplied modules are registered sequentially so their `SourceId`s
    // match `0..=root`, matching indices into `positions`.
    for m in &modules {
        let id = db.add_str(&m.name, &m.text);
        positions.push(offsets(&m.text));
        let tokens = bf_syntax::lexer::lex(&db, id, &mut diags);
        let mut ast = bf_syntax::parser::parse(tokens, id, &mut diags);
        qualify(&mut ast, &m.imports);
        programs.push(ast);
    }
    let mut types = Vec::new();
    if !diags.has_errors() {
        let user_refs: Vec<&Program> = programs.iter().collect();
        let std_modules =
            bf_stdlib::load_std_modules(&user_refs, &mut db, &mut diags).unwrap_or_default();
        // Skip bundled stdlib modules that are already supplied in `modules` so
        // in-editor edits to `stdlib/*.bf` shadow the embedded copies.
        let mut inputs: Vec<ModuleInput<'_>> = std_modules
            .iter()
            .filter(|(name, _)| !modules.iter().any(|m| &m.name == name))
            .map(|(name, program)| ModuleInput {
                name: name.clone(),
                program,
            })
            .collect();
        inputs.extend(
            modules
                .iter()
                .zip(&programs)
                .map(|(m, program)| ModuleInput {
                    name: m.name.clone(),
                    program,
                }),
        );
        for t in bf_types::analyze_modules(&inputs, &mut diags) {
            if t.span.file.0 as usize == root {
                let pos = &positions[root];
                types.push(json!([
                    pos(t.span.start),
                    pos(t.span.end),
                    t.name,
                    t.fields
                ]));
            }
        }
    }
    // Filter out diagnostics from auto-loaded stdlib modules whose `SourceId`s
    // were appended after `root` and therefore have no entry in `positions`.
    let diagnostics: Vec<_> = diags
        .items()
        .iter()
        .filter(|d| (d.span.file.0 as usize) <= root)
        .map(|d| {
            let file = d.span.file.0 as usize;
            let pos = &positions[file];
            json!({
                "file":file, "start":pos(d.span.start),"end":pos(d.span.end),
                "severity":if d.severity == Severity::Error {1} else {2},
                "code":d.code,"message":d.message,"notes":d.notes
            })
        })
        .collect();
    json!({"diagnostics":diagnostics,"types":types})
}

/// Runs the persistent stdin/stdout JSON-lines request loop until EOF.
///
/// Each line is deserialized into `Vec<Module>` and passed to [`analyze`].
/// Panics and JSON deserialization failures are isolated per request and
/// returned as `{"error": ...}` objects so the worker process remains alive.
///
/// # Errors
/// Returns an `io::Error` if reading from `stdin`, serializing JSON, or writing
/// and flushing `stdout` fails.
fn serve() -> io::Result<()> {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        // Catch compiler panics so one malformed or pathological snapshot
        // cannot tear down the long-lived editor worker.
        let reply = std::panic::catch_unwind(|| match serde_json::from_str(&line) {
            Ok(modules) => analyze(modules),
            Err(err) => json!({"error":err.to_string()}),
        })
        .unwrap_or_else(|_| json!({"error":"compiler failed during analysis"}));
        serde_json::to_writer(&mut out, &reply)?;
        writeln!(out)?;
        // Flush immediately so the editor does not block waiting on buffered output.
        out.flush()?;
    }
    Ok(())
}

/// Process entry point that launches [`serve`] on a thread with a 16 MiB stack.
///
/// # Errors
/// Returns an `io::Error` if spawning the worker thread fails or if [`serve`]
/// encounters an I/O error.
///
/// # Panics
/// Panics if the worker thread itself panics outside [`serve`]'s per-request
/// `catch_unwind` boundary.
fn main() -> io::Result<()> {
    // Match the compiler's recursion needs even on Windows' small main stack.
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(serve)?
        .join()
        .expect("analyzer thread")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Constructs a [`Module`] test fixture from string slices and import pairs.
    fn module(name: &str, text: &str, imports: &[(&str, &str)]) -> Module {
        Module {
            name: name.into(),
            text: text.into(),
            imports: imports
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        }
    }

    #[test]
    fn package_local_modules_with_identical_names_stay_distinct() {
        let reply = analyze(vec![
            module("numbers", "pub fn get() -> Int { 42 }", &[]),
            module("labels", r#"pub fn get() -> Str { "abc" }"#, &[]),
            module(
                "left",
                "pub use model::{get as read}",
                &[("model", "numbers")],
            ),
            module(
                "right",
                "pub use model::get as read",
                &[("model", "labels")],
            ),
            module(
                "main",
                "use a\nuse b as text\nfn f() -> (Int, Str) { (a.read(),text.read()) }",
                &[("a", "left"), ("b", "right")],
            ),
        ]);
        assert_eq!(reply["diagnostics"], json!([]));
        assert!(
            reply["types"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t[2] == "Str")
        );
    }

    #[test]
    fn unicode_and_eof_offsets_are_utf16() {
        let src = "a🐟é\r\n";
        let map = offsets(src);
        for (byte, _) in src.char_indices() {
            assert_eq!(map(byte), src[..byte].encode_utf16().count());
        }
        assert_eq!(map(src.len()), 6);
        assert_eq!(map(usize::MAX), 6);
    }

    #[test]
    fn syntax_errors_do_not_poison_later_snapshots() {
        let bad = analyze(vec![module("main", "fn foo( {", &[])]);
        assert!(!bad["diagnostics"].as_array().unwrap().is_empty());
        assert_eq!(bad["types"], json!([]));
        let good = analyze(vec![module("main", "fn foo() {}", &[])]);
        assert_eq!(good["diagnostics"], json!([]));
    }

    #[test]
    fn blowfish_written_stdlib_analyzes_cleanly() {
        let reply = analyze(vec![module(
            "main",
            "use std::math\nuse std::path\nuse std::str\nuse std::fs\nfn demo() -> Str { let g = math.gcd(12, 8); let p = path.join(\"src\", \"main.bf\"); str.trim(p) }\neffect fn check() -> Bool { fs.exists(\"a.bf\") }\n",
            &[],
        )]);
        assert_eq!(reply["diagnostics"], json!([]));
        assert!(
            reply["types"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t[2] == "Str")
        );
        // Editing stdlib/*.bf directly with module name `std::fs` and `std::json` must produce zero errors.
        let std_edit = analyze(vec![module(
            "std::fs",
            include_str!("../../../stdlib/fs.bf"),
            &[],
        )]);
        assert_eq!(std_edit["diagnostics"], json!([]));
        let json_edit = analyze(vec![module(
            "std::json",
            include_str!("../../../stdlib/json.bf"),
            &[],
        )]);
        assert!(
            json_edit["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d["severity"] != 1),
            "unexpected error in stdlib/json.bf: {json_edit}"
        );
        let json_user = analyze(vec![module(
            "main",
            "use std::json\nfn roundtrip(s: Str) -> Str { match json.parse(s) { #Ok(v) => json.stringify(v)\n #JsonError(e) => e } }\n",
            &[],
        )]);
        assert_eq!(json_user["diagnostics"], json!([]));
    }
}
