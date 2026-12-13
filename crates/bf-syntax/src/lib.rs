//! Blowfish Stage 1: UTF-8 Lexer, §2.2 Line-Continuation Filter, and RD/Pratt Parser.

pub mod ast;
pub mod lexer;
pub mod parser;
pub mod token;

use ast::Program;
use bf_diagnostics::{DiagnosticBag, SourceDb, SourceId};

/// Convenience entry point: lexes, applies §2.2 line-continuation filtering, and parses a file.
pub fn parse_source(db: &SourceDb, file: SourceId, diags: &mut DiagnosticBag) -> Program {
    let tokens = lexer::lex(db, file, diags);
    parser::parse(tokens, file, diags)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{BinaryOp, Expr, ExprKind, Item, StmtKind};
    use crate::token::TokenKind;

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

    fn parse_err_codes(src: &str) -> Vec<String> {
        let mut db = SourceDb::new();
        let id = db.add_str("test.bf", src);
        let mut diags = DiagnosticBag::new();
        let _ = parse_source(&db, id, &mut diags);
        diags.items().iter().map(|d| d.code.clone()).collect()
    }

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

    #[test]
    fn nested_block_comments() {
        let prog = parse_ok(
            "/* outer /* inner */ still outer */\nfn main() { /* a /* b */ c */ 42 }",
        );
        assert_eq!(prog.items.len(), 1);

        let codes = parse_err_codes("/* unclosed /* nested */");
        assert!(codes.contains(&"E_UNTERMINATED_COMMENT".to_string()));
    }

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
}
