//! Blowfish Stage 1 front-end: UTF-8 lexing, §2.2 line-continuation filtering, and parsing.
//!
//! This crate converts validated UTF-8 source files stored in [`SourceDb`] into
//! untyped [`ast::Program`] trees consumed by downstream stages (`bf-types`,
//! `bf-stdlib`, `bf-bundle`, `bf-analyzer`, and `bf-cli`). It is organized into
//! four modules corresponding to the Stage 1 pipeline:
//!
//! - [`token`]: Token definitions and source-spanned lexical units produced by
//!   the lexer.
//! - [`lexer`]: Single-pass UTF-8 scanner, `LANGUAGE.md §2.2` line-continuation
//!   filter, and contextual `spawn` keyword rewriting.
//! - [`parser`]: Recursive-descent and flat 7-level Pratt parser enforcing
//!   Blowfish statement-termination, associativity, and precedence invariants.
//! - [`ast`]: Untyped Abstract Syntax Tree definitions and deterministic
//!   pretty-printing utilities.
//!
//! For typical callers, [`parse_source`] runs the complete lex-filter-parse
//! pipeline for a single source file. Lexical and syntactic errors are recorded
//! into the caller's [`DiagnosticBag`] without aborting, allowing a best-effort
//! [`Program`] to be returned for subsequent analysis or error reporting.

pub mod ast;
pub mod lexer;
pub mod parser;
pub mod token;

use ast::Program;
use bf_diagnostics::{DiagnosticBag, SourceDb, SourceId};

/// Lexes, filters, and parses a Blowfish source file into an untyped AST.
///
/// This is the standard entry point for Stage 1. It runs [`lexer::lex`] (which
/// scans raw UTF-8 text, applies `LANGUAGE.md §2.2` line-continuation rules, and
/// rewrites contextual `spawn` tokens) and feeds the resulting token stream into
/// [`parser::parse`].
///
/// # Arguments
///
/// * `db` - Source database containing the file to parse.
/// * `file` - Identifier of the target source file within `db`.
/// * `diags` - Diagnostic accumulator receiving any lexical or syntax errors.
///
/// # Returns
///
/// A [`Program`] representing the parsed file. When errors occur, they are
/// pushed into `diags` and a partial, best-effort AST is still returned.
pub fn parse_source(db: &SourceDb, file: SourceId, diags: &mut DiagnosticBag) -> Program {
    let tokens = lexer::lex(db, file, diags);
    parser::parse(tokens, file, diags)
}

#[cfg(test)]
mod tests {
    //! End-to-end Stage 1 tests covering lexing, §2.2 newline filtering, and parsing.

    use super::*;
    use crate::ast::{BinaryOp, Expr, ExprKind, Item, StmtKind};
    use crate::token::TokenKind;

    /// Parses `src` as a synthetic `test.bf` file and asserts that no errors were emitted.
    fn parse_ok(src: &str) -> Program {
        let mut db = SourceDb::new();
        let id = db.add_str("test.bf", src);
        let mut diags = DiagnosticBag::new();
        let prog = parse_source(&db, id, &mut diags);
        assert!(
            !diags.has_errors(),
            "unexpected parse errors:\n{}",
            diags.render_all(&db)
        );
        prog
    }

    /// Parses `src` as a synthetic `test.bf` file and returns the emitted diagnostic codes.
    fn parse_err_codes(src: &str) -> Vec<String> {
        let mut db = SourceDb::new();
        let id = db.add_str("test.bf", src);
        let mut diags = DiagnosticBag::new();
        let _ = parse_source(&db, id, &mut diags);
        diags.items().iter().map(|d| d.code.clone()).collect()
    }

    /// Verifies leading UTF-8 BOM stripping and rejection of invalid UTF-8 byte sequences.
    #[test]
    fn utf8_bom_stripping_and_invalid_utf8() {
        let mut db = SourceDb::new();
        let bom_src = "\u{FEFF}fn main() { 1 }";
        let id = db.add_bytes("bom.bf", bom_src.as_bytes()).unwrap();
        let mut diags = DiagnosticBag::new();
        let prog = parse_source(&db, id, &mut diags);
        assert!(!diags.has_errors());
        assert_eq!(prog.items.len(), 1);

        let bad = db.add_bytes("bad.bf", &[0xFF, 0xFE, 0xFD]);
        assert_eq!(bad.unwrap_err().code, "E_INVALID_UTF8");
    }

    /// Verifies case-based identifier classification, `#Tag` sigils, and Unicode XID identifiers.
    #[test]
    fn ident_case_and_tags() {
        let mut db = SourceDb::new();
        let id = db.add_str("ids.bf", "foo _bar Int MAX_N #Ok #Overflow ąbć");
        let mut diags = DiagnosticBag::new();
        let toks = lexer::lex(&db, id, &mut diags);
        assert!(!diags.has_errors());
        let kinds: Vec<TokenKind> = toks.into_iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Ident("foo".into()),
                TokenKind::Ident("_bar".into()),
                TokenKind::PascalIdent("Int".into()),
                TokenKind::PascalIdent("MAX_N".into()),
                TokenKind::Tag("Ok".into()),
                TokenKind::Tag("Overflow".into()),
                TokenKind::Ident("ąbć".into()),
                TokenKind::Eof,
            ]
        );
    }

    /// Verifies nesting depth tracking for `/* ... */` block comments and unterminated detection.
    #[test]
    fn nested_block_comments() {
        let prog = parse_ok(
            "/* outer /* inner */ still outer */\nfn main() { /* a /* b */ c */ 42 }",
        );
        assert_eq!(prog.items.len(), 1);

        let codes = parse_err_codes("/* unclosed /* nested */");
        assert!(codes.contains(&"E_UNTERMINATED_COMMENT".to_string()));
    }

    /// Verifies all four `LANGUAGE.md §2.2` implicit/explicit line-continuation contexts.
    #[test]
    fn line_continuation_rules() {
        // 1. Inside parens, 2. After binary op, 3. Before `.`, 4. Backslash continuation.
        let prog = parse_ok(
            r#"
fn demo(x: Int) -> Int {
    let a = (
        1
        + 2
        - 3
    )
    let b = a +
        10
    let c = b
        .trunc_to_i32()
    let d = c \
        + 1
    d
}
"#,
        );
        let Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        assert_eq!(f.body.stmts.len(), 4);
        assert!(f.body.tail_expr.is_some());
    }

    /// Ensures a newline before `(` terminates the prior statement rather than parsing a call.
    #[test]
    fn asi_terminates_before_lparen() {
        // `foo()\n(1 + 2)` MUST parse as two separate items (stmt `foo()` + tail `(1 + 2)`),
        // never `foo()(1 + 2)`.
        let prog = parse_ok(
            r#"
fn demo() -> Int {
    foo()
    (1 + 2)
}
"#,
        );
        let Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        assert_eq!(f.body.stmts.len(), 1);
        assert!(matches!(
            f.body.tail_expr.as_deref().map(|e| &e.kind),
            Some(ExprKind::Binary {
                op: BinaryOp::Add,
                ..
            })
        ));
    }

    /// Verifies rejection of chained comparisons and unparenthesized mixed `and`/`or` expressions.
    #[test]
    fn precedence_traps_rejected() {
        let cmp_codes = parse_err_codes("fn f(a: Int, b: Int, c: Int) -> Bool { a < b < c }");
        assert!(cmp_codes.contains(&"E_NON_ASSOC_CMP".to_string()));

        let logic_codes = parse_err_codes("fn f(a: Bool, b: Bool, c: Bool) -> Bool { a and b or c }");
        assert!(logic_codes.contains(&"E_MIXED_LOGIC_OP".to_string()));

        // Parenthesized mixing and homogeneous chains are valid.
        parse_ok("fn f(a: Bool, b: Bool, c: Bool) -> Bool { (a and b) or c }");
        parse_ok("fn f(a: Bool, b: Bool, c: Bool) -> Bool { a and b and c }");
    }

    /// Ensures `42.method()` lexes as an integer followed by `.` rather than a malformed float.
    #[test]
    fn method_call_on_int_literal_not_float() {
        let prog = parse_ok("fn f() -> i32 { 42.trunc_to_i32() }");
        let Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        assert!(matches!(
            f.body.tail_expr.as_deref().map(|e| &e.kind),
            Some(ExprKind::MethodCall { .. })
        ));
    }

    /// Ensures a bare `return` followed by a newline parses with `value: None`.
    #[test]
    fn return_and_break_newline_termination() {
        let prog = parse_ok(
            r#"
fn f() {
    return
    let x = 1
}
"#,
        );
        let Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        assert_eq!(f.body.stmts.len(), 2);
        assert!(matches!(
            &f.body.stmts[0].kind,
            StmtKind::Expr(Expr {
                kind: ExprKind::Return { value: None },
                ..
            })
        ));
    }

    /// Verifies mode-stack interpolated strings, CRLF normalization, escapes, and error cases.
    #[test]
    fn mode_stack_string_interpolation_and_escapes() {
        // Nested interpolated strings, nested `{ ... }` blocks, literal `\{`, bare `}`, CRLF -> LF.
        let prog = parse_ok(
            "fn demo(name: Str, x: Int) -> Str {\r\n\
             let a = \"hello {name} and {\"nested {x + 1}\"}!\"\r\n\
             let b = \"block={ { let t = 2\r\n t * 3 } }\"\r\n\
             let c = \"literal \\{brace} and bare }\"\r\n\
             let d = \"line1\r\nline2 \\u{1F421}\"\r\n\
             a\r\n\
             }",
        );
        let Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        assert_eq!(f.body.stmts.len(), 4);
        assert!(matches!(
            &f.body.stmts[0].kind,
            StmtKind::Let {
                value: Expr {
                    kind: ExprKind::InterpStr(parts),
                    ..
                },
                ..
            } if parts.len() == 5
        ));
        assert!(matches!(
            &f.body.stmts[2].kind,
            StmtKind::Let {
                value: Expr {
                    kind: ExprKind::StrLit(s),
                    ..
                },
                ..
            } if s == "literal {brace} and bare }"
        ));
        assert!(matches!(
            &f.body.stmts[3].kind,
            StmtKind::Let {
                value: Expr {
                    kind: ExprKind::StrLit(s),
                    ..
                },
                ..
            } if s == "line1\nline2 \u{1F421}"
        ));

        // Empty interpolation `{}` and surrogate `\u{D800}` must be rejected.
        let empty_codes = parse_err_codes("fn f() -> Str { \"bad {}\" }");
        assert!(empty_codes.contains(&"E_PARSE_INTERP".to_string()));

        let surr_codes = parse_err_codes("fn f() -> Str { \"\\u{D800}\" }");
        assert!(surr_codes.contains(&"E_INVALID_UNICODE_SCALAR".to_string()));
    }

    /// Verifies raw `b"..."` literals disable interpolation and reject non-ASCII/Unicode escapes.
    #[test]
    fn bytes_literals_and_validation() {
        let prog = parse_ok(r#"fn f() -> Bytes { b"\xDE\xAD\xBE\xEF{not_interp}" }"#);
        let Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        assert!(matches!(
            f.body.tail_expr.as_deref().map(|e| &e.kind),
            Some(ExprKind::BytesLit(b)) if b == b"\xDE\xAD\xBE\xEF{not_interp}"
        ));

        // Non-ASCII raw char and `\u{...}` inside `b"..."` must fail.
        let non_ascii = parse_err_codes("fn f() -> Bytes { b\"ą\" }");
        assert!(non_ascii.contains(&"E_INVALID_BYTES_CHAR".to_string()));

        let uni_err = parse_err_codes(r#"fn f() -> Bytes { b"\u{2764}" }"#);
        assert!(uni_err.contains(&"E_INVALID_ESCAPE".to_string()));
    }

    /// Verifies all six range expression forms, `for` loops, and invalid range rejections.
    #[test]
    fn ranges_and_for_loops() {
        let prog = parse_ok(
            r#"
fn ranges(b: Bytes) {
    let r1 = 0..10
    let r2 = 1..=5
    let r3 = 3..
    let r4 = ..8
    let r5 = ..=8
    let r6 = ..
    for i in 0..10 {
        let _ = b.slice(r1)
    }
    for i in 1..=5 {
        let _ = b.slice(..)
    }
}
"#,
        );
        let Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        assert_eq!(f.body.stmts.len(), 8);

        // Non-associative ranges and missing RHS for `..=` must fail.
        let chained = parse_err_codes("fn f() { let x = 0..5..10 }");
        assert!(chained.contains(&"E_NON_ASSOC_RANGE".to_string()));

        let bad_incl = parse_err_codes("fn f() { let x = 0..= }");
        assert!(bad_incl.contains(&"E_PARSE_RANGE".to_string()));
    }

    /// Verifies `//!`/`///` doc-comment attachment (ignoring `////`), `use` groups, and `mut` args.
    #[test]
    fn doc_comments_and_use_groups_and_mut_args() {
        let prog = parse_ok(
            r#"
//! Module header doc
//! Second line

use std::collections::{Vec, Map}

//// Regular comment (not a doc)
/// Function doc line 1
/// Function doc line 2
fn demo(mut xs: Vec[Int]) {
    xs[0] = 42
    helper(mut xs, xs.len())
}
"#,
        );
        assert_eq!(prog.module_docs, vec!["Module header doc", "Second line"]);
        let Item::Use(u) = &prog.items[0] else {
            panic!("expected use");
        };
        assert_eq!(u.group.len(), 2);
        let Item::Fn(f) = &prog.items[1] else {
            panic!("expected fn");
        };
        assert_eq!(f.docs, vec!["Function doc line 1", "Function doc line 2"]);
    }

    /// Integration test for nominal/opaque types, row lacks constraints, `?.`/`??`, and patterns.
    #[test]
    fn sprint3_nominal_types_rows_lacks_opt_chain_and_patterns() {
        let prog = parse_ok(
            r#"
const MAX_PORT: Int = 65535

pub type ServerConfig = {
    /// Hostname
    host: Str,
    port?: Int,
    tls_cert?: Str,
}

pub opaque type Account = { id: u64, balance: Int }
pub type UserId = u64
pub type Shape = [ #Circle(Float) | #Rect(Float, Float) ]
pub type Box[T] = { val?: T }
pub alias Result[T, E] = [ #Ok(T) | #Err(E) ]

fn endpoint[r \ {debug}](cfg: { host: Str, port?: Int, ..r }) -> Str {
    let p = cfg.port ?? 8080
    cfg.host
}

fn demo(x: ServerConfig?, pair: ((Int, Str), Bool), res: [#Ok(Int) | #Empty | ..r]) {
    let h = x?.host
    let n = x?.host?.len()
    let t0 = pair.0.1
    let u = ServerConfig { host: "127.0.0.1" }
    let u2 = ServerConfig { ..u, port: 3000 }
    let anon = { a: 1, b: "two" }
    let anon2 = { ..anon, a: 2 }
    let (mut left, right) = (1, "ok")
    let single = (42,)
    let arr: [Int; 3] = [1, 2, 3]
    let rep = [0; 4]
    while let #Ok(v) = res {
        break
    }
    let _ = match res {
        #Ok(n) if n > 0 => n
        #Empty | #Timeout => 0
        other => 1
    }
    let _ = match u {
        ServerConfig { host: "localhost", port: null, .. } => 0
        { host, port: p, .. } if p != null => 1
        _ => 2
    }
    let _ = match arr {
        [first, ..rest] => first
        _ => 0
    }
    let _ = match -3.5 {
        -3.5 => 1
        MAX_PORT => 2
        _ => 3
    }
}
"#,
        );
        assert_eq!(prog.items.len(), 9);
        let dump = ast::format_program(&prog, None);
        assert!(dump.contains("pub opaque type Account"));
        assert!(dump.contains("fn endpoint[r \\ {debug}]"));
        assert!(dump.contains("x?.host?.len()"));
        assert!(dump.contains("pair.0.1"));
        assert!(dump.contains("while let #Ok(v) = res"));
        assert!(dump.contains("#Empty | #Timeout => 0"));
        assert!(dump.contains("[first, ..rest] => first"));
    }

    /// Integration test for const generics, associated functions, `use` aliases, and effect closures.
    #[test]
    fn sprint4_const_generics_assoc_fns_use_and_closures() {
        let prog = parse_ok(
            r#"
pub use net::http::{
    Client,
    get as http_get
}
use math::vector as vec

const BASE: usize = 4
const LUT: [u8; BASE * 2] = [0; BASE * 2]

pub type Matrix[T, const R: usize, const C: usize] = {
    rows: [[T; C]; R],
}

pub fn Matrix.zeros[const R: usize, const C: usize]() -> Matrix[Int, R, C] {
    Matrix { rows: [[0; C]; R] }
}

fn prepend[T, const N: usize](head: T, tail: [T; N]) -> [T; N + 1] {
    let mut out = [head; N + 1]
    out
}

effect fn apply[T, R](x: T, f: effect<io> fn(T) -> R) -> R {
    let m = Matrix[Int, 2, 2 + 1].zeros()
    let cb = effect fn(v: T) -> R { f(v) }
    if check(fn(k) { Matrix { rows: [[k; 1]; 1] } }) {
        cb(x)
    } else {
        f(x)
    }
}
"#,
        );
        assert_eq!(prog.items.len(), 8);
        let dump = ast::format_program(&prog, None);
        assert!(dump.contains("pub fn Matrix.zeros[const R: usize, const C: usize]"));
        assert!(dump.contains("[T; (N + 1)]"));
        assert!(dump.contains("[head; (N + 1)]"));
        assert!(dump.contains("Matrix[Int, 2, (2 + 1)].zeros()"));
    }
}
