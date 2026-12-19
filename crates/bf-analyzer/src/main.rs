//! Persistent, source-only editor worker. A request is a complete snapshot in
//! dependency order. No filesystem reads, package builds, JIT or user code.
use bf_diagnostics::{DiagnosticBag, Severity, SourceDb};
use bf_syntax::ast::{Item, Program};
use bf_types::ModuleInput;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};

#[derive(Deserialize)]
struct Module {
    name: String,
    text: String,
    // Each package has its own import namespace. Two packages can both
    // have a local "model" module without referring to the same file.
    imports: HashMap<String, String>,
}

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
        if decl.path.first().is_none_or(|p| p.node == "std") {
            items.push(Item::Use(decl));
            continue;
        }
        let group = std::mem::take(&mut decl.group);
        let mut add = |mut u: bf_syntax::ast::UseDecl| {
            let path: Vec<_> = u.path.iter().map(|p| p.node.clone()).collect();
            for n in (1..=path.len()).rev() {
                if let Some(target) = imports.get(&path[..n].join("::")) {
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

// Spans in the compiler are byte ranges. VS Code counts UTF-16 code units.
// Build the conversion once per non-ASCII file, including the EOF position.
fn offsets(text: &str) -> impl Fn(usize) -> usize + use<> {
    let len = text.len();
    let mut table = Vec::new();
    if !text.is_ascii() {
        let mut pos = 0;
        for c in text.chars() {
            table.extend(std::iter::repeat_n(pos, c.len_utf8()));
            pos += c.len_utf16();
        }
        table.push(pos);
    }
    move |n| {
        let n = n.min(len);
        table.get(n).copied().unwrap_or(n)
    }
}

fn analyze(modules: Vec<Module>) -> Value {
    let Some(root) = modules.len().checked_sub(1) else {
        return json!({"error":"missing root module"});
    };
    let mut db = SourceDb::new();
    let mut diags = DiagnosticBag::new();
    let mut programs = Vec::new();
    let mut positions = Vec::new();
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

fn serve() -> io::Result<()> {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let reply = std::panic::catch_unwind(|| match serde_json::from_str(&line) {
            Ok(modules) => analyze(modules),
            Err(err) => json!({"error":err.to_string()}),
        })
        .unwrap_or_else(|_| json!({"error":"compiler failed during analysis"}));
        serde_json::to_writer(&mut out, &reply)?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}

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
