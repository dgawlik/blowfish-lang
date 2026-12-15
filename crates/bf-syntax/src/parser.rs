//! Recursive-descent + flat 7-level Pratt parser for Blowfish Sprint 1.
//!
//! Enforces LANGUAGE.md §2.2–§2.4 syntax invariants:
//! - Statement termination before `(` and `[` across newlines outside grouping delimiters.
//! - Non-associative comparisons (`a < b < c` -> `E_NON_ASSOC_CMP`).
//! - Disallowed unparenthesized mixing of `and` & `or` (`a and b or c` -> `E_MIXED_LOGIC_OP`).
//! - No assignment-as-expression (`x = 1` is only valid as a statement).

use crate::ast::*;
use crate::token::{Token, TokenKind};
use bf_diagnostics::{DiagnosticBag, SourceId, Span, Spanned};

pub fn parse(tokens: Vec<Token>, file: SourceId, diags: &mut DiagnosticBag) -> Program {
    let mut parser = Parser {
        tokens,
        pos: 0,
        file,
        diags,
        in_header_expr: false,
    };
    parser.parse_program()
}

struct Parser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    file: SourceId,
    diags: &'a mut DiagnosticBag,
    /// When true (inside `if`/`while`/`for`/`match` headers), a bare `{` begins the body block
    /// rather than a block-expression endpoint of an open-ended range (`a..`).
    in_header_expr: bool,
}

impl<'a> Parser<'a> {
    fn cur(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("EOF token always present"))
    }

    fn kind(&self) -> &TokenKind {
        &self.cur().kind
    }

    fn span(&self) -> Span {
        self.cur().span
    }

    fn bump(&mut self) -> Token {
        let tok = self.cur().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn at_eof(&self) -> bool {
        matches!(self.kind(), TokenKind::Eof)
    }

    fn skip_seps(&mut self) {
        while matches!(self.kind(), TokenKind::Newline | TokenKind::Semi) {
            self.bump();
        }
    }

    fn skip_newlines(&mut self) {
        while matches!(self.kind(), TokenKind::Newline) {
            self.bump();
        }
    }

    fn eat(&mut self, expected: &TokenKind) -> Option<Token> {
        if self.kind() == expected {
            Some(self.bump())
        } else {
            None
        }
    }

    fn expect(&mut self, expected: &TokenKind) -> Option<Token> {
        if self.kind() == expected {
            Some(self.bump())
        } else {
            self.diags.error(
                "E_PARSE_EXPECTED",
                format!("expected `{expected}`, found `{}`", self.kind()),
                self.span(),
            );
            None
        }
    }

    fn expect_ident(&mut self) -> Option<Spanned<String>> {
        let tok = self.cur().clone();
        match tok.kind {
            TokenKind::Ident(name) => {
                self.bump();
                Some(Spanned::new(name, tok.span))
            }
            _ => {
                self.diags.error(
                    "E_PARSE_EXPECTED",
                    format!("expected identifier, found `{}`", tok.kind),
                    tok.span,
                );
                None
            }
        }
    }

    fn expect_any_ident(&mut self) -> Option<Spanned<String>> {
        let tok = self.cur().clone();
        match tok.kind {
            TokenKind::Ident(name) | TokenKind::PascalIdent(name) => {
                self.bump();
                Some(Spanned::new(name, tok.span))
            }
            _ => {
                self.diags.error(
                    "E_PARSE_EXPECTED",
                    format!("expected identifier, found `{}`", tok.kind),
                    tok.span,
                );
                None
            }
        }
    }

    fn parse_program(&mut self) -> Program {
        let mut module_docs = Vec::new();
        let mut items = Vec::new();

        self.skip_seps();
        while let TokenKind::ModuleDoc(text) = self.kind().clone() {
            self.bump();
            module_docs.push(text);
            self.skip_seps();
        }

        while !self.at_eof() {
            let mut docs = Vec::new();
            while let TokenKind::DocComment(text) = self.kind().clone() {
                self.bump();
                docs.push(text);
                self.skip_newlines();
            }
            if self.at_eof() {
                break;
            }
            match self.parse_item(docs) {
                Some(item) => items.push(item),
                None => {
                    // Synchronize to the next top-level item boundary.
                    self.recover_item();
                }
            }
            self.skip_seps();
        }

        Program { module_docs, items }
    }

    fn recover_item(&mut self) {
        while !self.at_eof() {
            if matches!(
                self.kind(),
                TokenKind::KwFn | TokenKind::KwEffect | TokenKind::KwPub | TokenKind::KwUse
            ) {
                break;
            }
            self.bump();
        }
    }

    fn parse_item(&mut self, docs: Vec<String>) -> Option<Item> {
        let start = self.span();
        let is_pub = self.eat(&TokenKind::KwPub).is_some();

        match self.kind() {
            TokenKind::KwUse => self.parse_use(is_pub, start).map(Item::Use),
            TokenKind::KwEffect | TokenKind::KwFn => {
                self.parse_fn(docs, is_pub, start).map(Item::Fn)
            }
            other => {
                self.diags.error(
                    "E_PARSE_ITEM",
                    format!("expected top-level item (`fn`, `effect fn`, `use`), found `{other}`"),
                    self.span(),
                );
                self.bump();
                None
            }
        }
    }

    fn parse_use(&mut self, is_pub: bool, start: Span) -> Option<UseDecl> {
        self.expect(&TokenKind::KwUse)?;
        let mut path = Vec::new();
        let mut group = Vec::new();
        let mut alias = None;

        path.push(self.expect_any_ident()?);
        let mut end = path.last().unwrap().span;

        while self.eat(&TokenKind::ColonColon).is_some() {
            if self.eat(&TokenKind::LBrace).is_some() {
                if !matches!(self.kind(), TokenKind::RBrace) {
                    loop {
                        let name = self.expect_any_ident()?;
                        let item_alias = if self.eat(&TokenKind::KwAs).is_some() {
                            Some(self.expect_any_ident()?)
                        } else {
                            None
                        };
                        group.push(UseImportItem {
                            name,
                            alias: item_alias,
                        });
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                        if matches!(self.kind(), TokenKind::RBrace) {
                            break;
                        }
                    }
                }
                if let Some(rb) = self.expect(&TokenKind::RBrace) {
                    end = rb.span;
                }
                break;
            }
            let seg = self.expect_any_ident()?;
            end = seg.span;
            path.push(seg);
        }

        if group.is_empty() && self.eat(&TokenKind::KwAs).is_some() {
            let a = self.expect_any_ident()?;
            end = a.span;
            alias = Some(a);
        }

        Some(UseDecl {
            is_pub,
            path,
            alias,
            group,
            span: start.merge(end),
        })
    }

    fn parse_effect_spec(&mut self) -> Option<EffectSpec> {
        let start = self.expect(&TokenKind::KwEffect)?.span;
        let mut end = start;
        let explicit_tags = if self.eat(&TokenKind::Lt).is_some() {
            let mut tags = Vec::new();
            if !matches!(self.kind(), TokenKind::Gt) {
                loop {
                    tags.push(self.expect_ident()?);
                    if self.eat(&TokenKind::Comma).is_none() {
                        break;
                    }
                    if matches!(self.kind(), TokenKind::Gt) {
                        break;
                    }
                }
            }
            if let Some(gt) = self.expect(&TokenKind::Gt) {
                end = gt.span;
            }
            Some(tags)
        } else {
            None
        };
        Some(EffectSpec {
            explicit_tags,
            span: start.merge(end),
        })
    }

    fn parse_fn(&mut self, docs: Vec<String>, is_pub: bool, start: Span) -> Option<FnDecl> {
        let effect = if matches!(self.kind(), TokenKind::KwEffect) {
            Some(self.parse_effect_spec()?)
        } else {
            None
        };
        self.expect(&TokenKind::KwFn)?;
        let name = self.expect_ident()?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        if !matches!(self.kind(), TokenKind::RParen) {
            loop {
                let p_start = self.span();
                let is_mut = self.eat(&TokenKind::KwMut).is_some();
                let p_name = self.expect_ident()?;
                let ty = if self.eat(&TokenKind::Colon).is_some() {
                    Some(self.parse_type_expr()?)
                } else {
                    None
                };
                let p_end = ty.as_ref().map(|t| t.span).unwrap_or(p_name.span);
                params.push(Param {
                    is_mut,
                    name: p_name,
                    ty,
                    span: p_start.merge(p_end),
                });
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
                if matches!(self.kind(), TokenKind::RParen) {
                    break;
                }
            }
        }
        self.expect(&TokenKind::RParen)?;

        let ret_type = if self.eat(&TokenKind::Arrow).is_some() {
            Some(self.parse_type_expr()?)
        } else {
            None
        };

        let body = self.parse_block()?;
        let span = start.merge(body.span);
        Some(FnDecl {
            docs,
            is_pub,
            effect,
            name,
            params,
            ret_type,
            body,
            span,
        })
    }

    fn parse_type_expr(&mut self) -> Option<TypeExpr> {
        let mut ty = self.parse_base_type_expr()?;
        while let Some(q) = self.eat(&TokenKind::Question) {
            let span = ty.span.merge(q.span);
            ty = TypeExpr {
                kind: TypeExprKind::Nullable(Box::new(ty)),
                span,
            };
        }
        Some(ty)
    }

    fn parse_base_type_expr(&mut self) -> Option<TypeExpr> {
        let start = self.span();
        match self.kind().clone() {
            TokenKind::KwEffect | TokenKind::KwFn => {
                let effect = if matches!(self.kind(), TokenKind::KwEffect) {
                    Some(self.parse_effect_spec()?)
                } else {
                    None
                };
                self.expect(&TokenKind::KwFn)?;
                self.expect(&TokenKind::LParen)?;
                let mut params = Vec::new();
                if !matches!(self.kind(), TokenKind::RParen) {
                    loop {
                        params.push(self.parse_type_expr()?);
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                        if matches!(self.kind(), TokenKind::RParen) {
                            break;
                        }
                    }
                }
                let mut end = self.expect(&TokenKind::RParen)?.span;
                let ret = if self.eat(&TokenKind::Arrow).is_some() {
                    let r = self.parse_type_expr()?;
                    end = r.span;
                    Some(Box::new(r))
                } else {
                    None
                };
                Some(TypeExpr {
                    kind: TypeExprKind::Fn {
                        effect,
                        params,
                        ret,
                    },
                    span: start.merge(end),
                })
            }
            TokenKind::LParen => {
                self.bump();
                let end = self.expect(&TokenKind::RParen)?.span;
                Some(TypeExpr {
                    kind: TypeExprKind::Unit,
                    span: start.merge(end),
                })
            }
            TokenKind::LBracket => {
                self.bump();
                let mut arms = Vec::new();
                while let TokenKind::Tag(tag) = self.kind().clone() {
                    let arm_start = self.bump().span;
                    let mut payload = Vec::new();
                    let mut arm_end = arm_start;
                    if self.eat(&TokenKind::LParen).is_some() {
                        if !matches!(self.kind(), TokenKind::RParen) {
                            loop {
                                payload.push(self.parse_type_expr()?);
                                if self.eat(&TokenKind::Comma).is_none() {
                                    break;
                                }
                                if matches!(self.kind(), TokenKind::RParen) {
                                    break;
                                }
                            }
                        }
                        if let Some(rp) = self.expect(&TokenKind::RParen) {
                            arm_end = rp.span;
                        }
                    }
                    arms.push(VariantTypeArm {
                        tag,
                        payload,
                        span: arm_start.merge(arm_end),
                    });
                    if self.eat(&TokenKind::Pipe).is_none() {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RBracket)?.span;
                Some(TypeExpr {
                    kind: TypeExprKind::Variant { arms },
                    span: start.merge(end),
                })
            }
            TokenKind::Ident(first) | TokenKind::PascalIdent(first) => {
                let mut end = self.bump().span;
                let mut path = vec![first];
                while self.eat(&TokenKind::ColonColon).is_some() {
                    let seg = self.expect_any_ident()?;
                    end = seg.span;
                    path.push(seg.node);
                }
                let mut args = Vec::new();
                if self.eat(&TokenKind::LBracket).is_some() {
                    if !matches!(self.kind(), TokenKind::RBracket) {
                        loop {
                            args.push(self.parse_type_expr()?);
                            if self.eat(&TokenKind::Comma).is_none() {
                                break;
                            }
                            if matches!(self.kind(), TokenKind::RBracket) {
                                break;
                            }
                        }
                    }
                    if let Some(rb) = self.expect(&TokenKind::RBracket) {
                        end = rb.span;
                    }
                }
                Some(TypeExpr {
                    kind: TypeExprKind::Named { path, args },
                    span: start.merge(end),
                })
            }
            other => {
                self.diags.error(
                    "E_PARSE_TYPE",
                    format!("expected type expression, found `{other}`"),
                    start,
                );
                None
            }
        }
    }

    fn parse_block(&mut self) -> Option<Block> {
        let start = self.expect(&TokenKind::LBrace)?.span;
        let mut stmts = Vec::new();
        let mut tail_expr: Option<Box<Expr>> = None;

        self.skip_seps();
        while !matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
            let stmt = match self.parse_stmt() {
                Some(s) => s,
                None => {
                    self.recover_stmt();
                    self.skip_seps();
                    continue;
                }
            };

            let had_sep = matches!(self.kind(), TokenKind::Newline | TokenKind::Semi);
            let ended_with_semi = matches!(self.kind(), TokenKind::Semi);
            self.skip_seps();

            if matches!(self.kind(), TokenKind::RBrace) {
                // An expression without a trailing `;` at the end of a block is the tail value.
                // (Even if followed by a newline before `}`.)
                match stmt.kind {
                    StmtKind::Expr(expr) if !ended_with_semi => {
                        tail_expr = Some(Box::new(expr));
                    }
                    _ => stmts.push(stmt),
                }
                break;
            }

            // Require a newline or `;` between consecutive statements unless the previous
            // statement ended with a block-terminated construct (`if`, `while`, `loop`, `match`, `{}`).
            if !had_sep && !stmt_ends_with_block(&stmt) {
                self.diags.error(
                    "E_PARSE_STMT_SEP",
                    format!(
                        "expected newline or `;` after statement, found `{}`",
                        self.kind()
                    ),
                    self.span(),
                );
            }
            stmts.push(stmt);
        }

        let end = self
            .expect(&TokenKind::RBrace)
            .map(|t| t.span)
            .unwrap_or(start);
        Some(Block {
            stmts,
            tail_expr,
            span: start.merge(end),
        })
    }

    fn recover_stmt(&mut self) {
        while !matches!(
            self.kind(),
            TokenKind::Newline | TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
        ) {
            self.bump();
        }
    }

    fn parse_stmt(&mut self) -> Option<Stmt> {
        let start = self.span();
        match self.kind() {
            TokenKind::KwLet => {
                self.bump();
                let is_mut = self.eat(&TokenKind::KwMut).is_some();
                let name = self.expect_ident()?;
                let ty = if self.eat(&TokenKind::Colon).is_some() {
                    Some(self.parse_type_expr()?)
                } else {
                    None
                };
                self.expect(&TokenKind::Eq)?;
                let value = self.parse_expr()?;
                let span = start.merge(value.span);
                Some(Stmt {
                    kind: StmtKind::Let {
                        is_mut,
                        name,
                        ty,
                        value,
                    },
                    span,
                })
            }
            TokenKind::KwWhile => {
                self.bump();
                let cond = self.parse_header_expr()?;
                let body = self.parse_block()?;
                let span = start.merge(body.span);
                Some(Stmt {
                    kind: StmtKind::While { cond, body },
                    span,
                })
            }
            TokenKind::KwFor => {
                self.bump();
                let pattern = self.parse_pattern()?;
                self.expect(&TokenKind::KwIn)?;
                let iter = self.parse_header_expr()?;
                let body = self.parse_block()?;
                let span = start.merge(body.span);
                Some(Stmt {
                    kind: StmtKind::For {
                        pattern,
                        iter,
                        body,
                    },
                    span,
                })
            }
            _ => {
                let expr = self.parse_expr()?;
                if matches!(self.kind(), TokenKind::Eq) {
                    let eq_span = self.bump().span;
                    let rhs = self.parse_expr()?;
                    if let Some(target) = expr_to_place(&expr) {
                        let span = target.span.merge(rhs.span);
                        return Some(Stmt {
                            kind: StmtKind::Assign { target, value: rhs },
                            span,
                        });
                    }
                    self.diags.error(
                        "E_ASSIGN_TARGET",
                        "invalid assignment target (expected variable, field, or index place)",
                        eq_span,
                    );
                }
                let span = expr.span;
                Some(Stmt {
                    kind: StmtKind::Expr(expr),
                    span,
                })
            }
        }
    }

    fn parse_header_expr(&mut self) -> Option<Expr> {
        let prev = self.in_header_expr;
        self.in_header_expr = true;
        let res = self.parse_expr();
        self.in_header_expr = prev;
        res
    }

    /// Entry point for expression parsing (flat 7-level hierarchy, LANGUAGE.md §2.3).
    fn parse_expr(&mut self) -> Option<Expr> {
        self.parse_range()
    }

    /// Level 7: First-class ranges (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`), non-associative.
    fn parse_range(&mut self) -> Option<Expr> {
        // Prefix/bare ranges: `..`, `..hi`, `..=hi`
        if matches!(self.kind(), TokenKind::DotDot | TokenKind::DotDotEq) {
            let op_tok = self.bump();
            let inclusive = matches!(op_tok.kind, TokenKind::DotDotEq);
            if self.starts_range_endpoint() {
                let end = self.parse_coalesce()?;
                let span = op_tok.span.merge(end.span);
                let expr = Expr {
                    kind: ExprKind::Range {
                        start: None,
                        end: Some(Box::new(end)),
                        inclusive,
                    },
                    span,
                };
                self.reject_chained_range();
                return Some(expr);
            }
            if inclusive {
                self.diags.error(
                    "E_PARSE_RANGE",
                    "inclusive range `..=` requires an upper bound expression",
                    op_tok.span,
                );
                return None;
            }
            return Some(Expr {
                kind: ExprKind::Range {
                    start: None,
                    end: None,
                    inclusive: false,
                },
                span: op_tok.span,
            });
        }

        let lhs = self.parse_coalesce()?;
        if !matches!(self.kind(), TokenKind::DotDot | TokenKind::DotDotEq) {
            return Some(lhs);
        }
        let op_tok = self.bump();
        let inclusive = matches!(op_tok.kind, TokenKind::DotDotEq);
        let (end, span) = if self.starts_range_endpoint() {
            let rhs = self.parse_coalesce()?;
            let sp = lhs.span.merge(rhs.span);
            (Some(Box::new(rhs)), sp)
        } else if inclusive {
            self.diags.error(
                "E_PARSE_RANGE",
                "inclusive range `..=` requires an upper bound expression",
                op_tok.span,
            );
            return None;
        } else {
            (None, lhs.span.merge(op_tok.span))
        };

        self.reject_chained_range();
        Some(Expr {
            kind: ExprKind::Range {
                start: Some(Box::new(lhs)),
                end,
                inclusive,
            },
            span,
        })
    }

    fn starts_range_endpoint(&self) -> bool {
        if self.in_header_expr && matches!(self.kind(), TokenKind::LBrace) {
            return false;
        }
        // Range operators themselves cannot start an endpoint (catches `a.. ..b`).
        if matches!(self.kind(), TokenKind::DotDot | TokenKind::DotDotEq) {
            return false;
        }
        self.starts_expr()
    }

    fn reject_chained_range(&mut self) {
        if matches!(self.kind(), TokenKind::DotDot | TokenKind::DotDotEq) {
            let op_span = self.bump().span;
            self.diags.error(
                "E_NON_ASSOC_RANGE",
                "range operators `..` / `..=` are non-associative and cannot be chained",
                op_span,
            );
            if self.starts_range_endpoint() {
                let _ = self.parse_coalesce();
            }
        }
    }

    /// Level 6: Null-coalescing `??` (right-associative: `a ?? b ?? c` = `a ?? (b ?? c)`).
    fn parse_coalesce(&mut self) -> Option<Expr> {
        let lhs = self.parse_logic()?;
        if self.eat(&TokenKind::QQ).is_some() {
            let rhs = self.parse_coalesce()?;
            let span = lhs.span.merge(rhs.span);
            Some(Expr {
                kind: ExprKind::Coalesce {
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            })
        } else {
            Some(lhs)
        }
    }

    /// Level 5: `and` / `or` — left-associative, but mixing `and` and `or` without parentheses
    /// is a compile-time error (`E_MIXED_LOGIC_OP`) per LANGUAGE.md §2.3.
    fn parse_logic(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_cmp()?;
        let mut chain_op: Option<BinaryOp> = None;

        loop {
            let op = match self.kind() {
                TokenKind::KwAnd => BinaryOp::And,
                TokenKind::KwOr => BinaryOp::Or,
                _ => break,
            };
            let op_span = self.bump().span;
            if let Some(prev) = chain_op {
                if prev != op {
                    self.diags.error(
                        "E_MIXED_LOGIC_OP",
                        "mixing `and` and `or` without parentheses is disallowed; add explicit parentheses",
                        op_span,
                    );
                }
            } else {
                chain_op = Some(op);
            }
            let rhs = self.parse_cmp()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }

        Some(lhs)
    }

    /// Level 4: Comparisons — strictly non-associative (`a < b < c` -> `E_NON_ASSOC_CMP`).
    fn parse_cmp(&mut self) -> Option<Expr> {
        let lhs = self.parse_add()?;
        let Some(op) = self.peek_cmp_op() else {
            return Some(lhs);
        };
        self.bump();
        let rhs = self.parse_add()?;
        let span = lhs.span.merge(rhs.span);
        let mut expr = Expr {
            kind: ExprKind::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            span,
        };

        while let Some(extra_op) = self.peek_cmp_op() {
            let op_span = self.bump().span;
            self.diags.error(
                "E_NON_ASSOC_CMP",
                "comparison operators are non-associative and cannot be chained; use `and` (e.g. `a < b and b < c`)",
                op_span,
            );
            let extra_rhs = self.parse_add()?;
            let span = expr.span.merge(extra_rhs.span);
            expr = Expr {
                kind: ExprKind::Binary {
                    op: extra_op,
                    lhs: Box::new(expr),
                    rhs: Box::new(extra_rhs),
                },
                span,
            };
        }

        Some(expr)
    }

    fn peek_cmp_op(&self) -> Option<BinaryOp> {
        match self.kind() {
            TokenKind::EqEq => Some(BinaryOp::Eq),
            TokenKind::BangEq => Some(BinaryOp::Ne),
            TokenKind::Lt => Some(BinaryOp::Lt),
            TokenKind::LtEq => Some(BinaryOp::Le),
            TokenKind::Gt => Some(BinaryOp::Gt),
            TokenKind::GtEq => Some(BinaryOp::Ge),
            _ => None,
        }
    }

    /// Level 3: Additive `+`, `-` (left-associative).
    fn parse_add(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.kind() {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_mul()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Some(lhs)
    }

    /// Level 2: Multiplicative `*`, `/`, `%` (left-associative).
    fn parse_mul(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.kind() {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_unary()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Some(lhs)
    }

    /// Level 1a: Prefix unary `-`, `not`.
    fn parse_unary(&mut self) -> Option<Expr> {
        let start = self.span();
        match self.kind() {
            TokenKind::Minus => {
                self.bump();
                let operand = self.parse_unary()?;
                let span = start.merge(operand.span);
                Some(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(operand),
                    },
                    span,
                })
            }
            TokenKind::KwNot => {
                self.bump();
                let operand = self.parse_unary()?;
                let span = start.merge(operand.span);
                Some(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(operand),
                    },
                    span,
                })
            }
            _ => self.parse_postfix(),
        }
    }

    /// Level 1b: Postfix `.field`, `.method[T](args)`, `[T](args)`, `(args)`, `[idx]`, `?`.
    /// Note: Newlines before `(` or `[` are NOT skipped here so §2.2 statement termination holds.
    fn parse_postfix(&mut self) -> Option<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.kind() {
                TokenKind::Dot => {
                    self.bump();
                    let member = self.expect_ident()?;
                    if matches!(self.kind(), TokenKind::LBracket) && self.looks_like_type_args_call()
                    {
                        let type_args = self.parse_type_arg_list()?;
                        self.expect(&TokenKind::LParen)?;
                        let (args, rp_span) = self.parse_call_arg_list()?;
                        let span = expr.span.merge(rp_span);
                        expr = Expr {
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: member,
                                type_args,
                                args,
                            },
                            span,
                        };
                    } else if self.eat(&TokenKind::LParen).is_some() {
                        let (args, rp_span) = self.parse_call_arg_list()?;
                        let span = expr.span.merge(rp_span);
                        expr = Expr {
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: member,
                                type_args: Vec::new(),
                                args,
                            },
                            span,
                        };
                    } else {
                        let span = expr.span.merge(member.span);
                        expr = Expr {
                            kind: ExprKind::FieldAccess {
                                receiver: Box::new(expr),
                                field: member,
                            },
                            span,
                        };
                    }
                }
                TokenKind::LBracket => {
                    if self.looks_like_type_args_call() {
                        let type_args = self.parse_type_arg_list()?;
                        self.expect(&TokenKind::LParen)?;
                        let (args, rp_span) = self.parse_call_arg_list()?;
                        let span = expr.span.merge(rp_span);
                        expr = Expr {
                            kind: ExprKind::Call {
                                callee: Box::new(expr),
                                type_args,
                                args,
                            },
                            span,
                        };
                    } else {
                        self.bump(); // `[`
                        let index = self.parse_expr()?;
                        let rb = self.expect(&TokenKind::RBracket)?;
                        let span = expr.span.merge(rb.span);
                        expr = Expr {
                            kind: ExprKind::Index {
                                receiver: Box::new(expr),
                                index: Box::new(index),
                            },
                            span,
                        };
                    }
                }
                TokenKind::LParen => {
                    self.bump();
                    let (args, rp_span) = self.parse_call_arg_list()?;
                    let span = expr.span.merge(rp_span);
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            type_args: Vec::new(),
                            args,
                        },
                        span,
                    };
                }
                TokenKind::Question => {
                    let q = self.bump();
                    let span = expr.span.merge(q.span);
                    expr = Expr {
                        kind: ExprKind::Try(Box::new(expr)),
                        span,
                    };
                }
                _ => break,
            }
        }
        Some(expr)
    }

    /// Disambiguates generic call `foo[T](args)` from indexing `arr[i]` per LANGUAGE.md §9:
    /// scans forward from `[` across balanced `[...]` and checks whether `(` immediately follows `]`.
    fn looks_like_type_args_call(&self) -> bool {
        if !matches!(self.kind(), TokenKind::LBracket) {
            return false;
        }
        let mut depth = 0usize;
        let mut idx = self.pos;
        while idx < self.tokens.len() {
            match self.tokens[idx].kind {
                TokenKind::LBracket => depth += 1,
                TokenKind::RBracket => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return matches!(
                            self.tokens.get(idx + 1).map(|t| &t.kind),
                            Some(TokenKind::LParen)
                        );
                    }
                }
                TokenKind::Eof => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    fn parse_type_arg_list(&mut self) -> Option<Vec<TypeExpr>> {
        self.expect(&TokenKind::LBracket)?;
        let mut args = Vec::new();
        if !matches!(self.kind(), TokenKind::RBracket) {
            loop {
                args.push(self.parse_type_expr()?);
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
                if matches!(self.kind(), TokenKind::RBracket) {
                    break;
                }
            }
        }
        self.expect(&TokenKind::RBracket)?;
        Some(args)
    }

    fn parse_call_arg_list(&mut self) -> Option<(Vec<CallArg>, Span)> {
        let mut args = Vec::new();
        if !matches!(self.kind(), TokenKind::RParen) {
            loop {
                let arg_start = self.span();
                let is_mut = self.eat(&TokenKind::KwMut).is_some();
                let expr = self.parse_expr()?;
                let span = arg_start.merge(expr.span);
                args.push(CallArg { is_mut, expr, span });
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
                if matches!(self.kind(), TokenKind::RParen) {
                    break;
                }
            }
        }
        let rp = self.expect(&TokenKind::RParen)?;
        Some((args, rp.span))
    }

    fn parse_expr_arg_list(&mut self) -> Option<(Vec<Expr>, Span)> {
        let mut args = Vec::new();
        if !matches!(self.kind(), TokenKind::RParen) {
            loop {
                args.push(self.parse_expr()?);
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
                if matches!(self.kind(), TokenKind::RParen) {
                    break;
                }
            }
        }
        let rp = self.expect(&TokenKind::RParen)?;
        Some((args, rp.span))
    }

    fn parse_primary(&mut self) -> Option<Expr> {
        let tok = self.cur().clone();
        match tok.kind {
            TokenKind::IntLit(v) => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::IntLit(v),
                    span: tok.span,
                })
            }
            TokenKind::FloatLit(v) => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::FloatLit(v),
                    span: tok.span,
                })
            }
            TokenKind::KwTrue => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::BoolLit(true),
                    span: tok.span,
                })
            }
            TokenKind::KwFalse => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::BoolLit(false),
                    span: tok.span,
                })
            }
            TokenKind::CharLit(c) => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::CharLit(c),
                    span: tok.span,
                })
            }
            TokenKind::StrLit(s) => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::StrLit(s),
                    span: tok.span,
                })
            }
            TokenKind::BytesLit(b) => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::BytesLit(b),
                    span: tok.span,
                })
            }
            TokenKind::InterpStart(first_chunk) => {
                self.bump();
                let mut parts = Vec::new();
                if !first_chunk.is_empty() {
                    parts.push(InterpPart::Literal(first_chunk));
                }
                let mut end = tok.span;
                loop {
                    if matches!(
                        self.kind(),
                        TokenKind::InterpMid(_) | TokenKind::InterpEnd(_)
                    ) {
                        self.diags.error(
                            "E_PARSE_INTERP",
                            "empty string interpolation `{}` is not allowed; escape a literal brace with `\\{`",
                            self.span(),
                        );
                    } else {
                        let e = self.parse_expr()?;
                        parts.push(InterpPart::Expr(e));
                    }
                    match self.cur().clone().kind {
                        TokenKind::InterpMid(chunk) => {
                            end = self.bump().span;
                            if !chunk.is_empty() {
                                parts.push(InterpPart::Literal(chunk));
                            }
                        }
                        TokenKind::InterpEnd(chunk) => {
                            end = self.bump().span;
                            if !chunk.is_empty() {
                                parts.push(InterpPart::Literal(chunk));
                            }
                            break;
                        }
                        other => {
                            self.diags.error(
                                "E_PARSE_INTERP",
                                format!("expected `}}` to close string interpolation, found `{other}`"),
                                self.span(),
                            );
                            break;
                        }
                    }
                }
                Some(Expr {
                    kind: ExprKind::InterpStr(parts),
                    span: tok.span.merge(end),
                })
            }
            TokenKind::KwNull => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::NullLit,
                    span: tok.span,
                })
            }
            TokenKind::KwEffect | TokenKind::KwFn => self.parse_closure(),
            TokenKind::PascalIdent(first) => {
                self.bump();
                let mut parts = vec![first];
                let mut end = tok.span;
                while self.eat(&TokenKind::ColonColon).is_some() {
                    let seg = self.expect_any_ident()?;
                    end = seg.span;
                    parts.push(seg.node);
                }
                Some(Expr {
                    kind: ExprKind::TypeRef {
                        path: parts,
                        type_args: Vec::new(),
                    },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::Ident(first) => {
                self.bump();
                if matches!(self.kind(), TokenKind::ColonColon) {
                    let mut parts = vec![first];
                    let mut end = tok.span;
                    while self.eat(&TokenKind::ColonColon).is_some() {
                        let seg = self.expect_any_ident()?;
                        end = seg.span;
                        parts.push(seg.node);
                    }
                    let is_type_path = parts
                        .last()
                        .and_then(|s| s.chars().next())
                        .is_some_and(|c| c.is_uppercase());
                    if is_type_path {
                        Some(Expr {
                            kind: ExprKind::TypeRef {
                                path: parts,
                                type_args: Vec::new(),
                            },
                            span: tok.span.merge(end),
                        })
                    } else {
                        Some(Expr {
                            kind: ExprKind::Path(parts),
                            span: tok.span.merge(end),
                        })
                    }
                } else {
                    Some(Expr {
                        kind: ExprKind::Ident(first),
                        span: tok.span,
                    })
                }
            }
            TokenKind::Tag(name) => {
                self.bump();
                if self.eat(&TokenKind::LParen).is_some() {
                    let (args, rp_span) = self.parse_expr_arg_list()?;
                    Some(Expr {
                        kind: ExprKind::Tag { name, args },
                        span: tok.span.merge(rp_span),
                    })
                } else {
                    Some(Expr {
                        kind: ExprKind::Tag {
                            name,
                            args: Vec::new(),
                        },
                        span: tok.span,
                    })
                }
            }
            TokenKind::LParen => {
                self.bump();
                if let Some(rp) = self.eat(&TokenKind::RParen) {
                    return Some(Expr {
                        kind: ExprKind::UnitLit,
                        span: tok.span.merge(rp.span),
                    });
                }
                let inner = self.parse_expr()?;
                let rp = self.expect(&TokenKind::RParen)?;
                Some(Expr {
                    kind: inner.kind,
                    span: tok.span.merge(rp.span),
                })
            }
            TokenKind::LBrace => {
                let block = self.parse_block()?;
                let span = block.span;
                Some(Expr {
                    kind: ExprKind::Block(block),
                    span,
                })
            }
            TokenKind::KwIf => self.parse_if(),
            TokenKind::KwMatch => self.parse_match(),
            TokenKind::KwLoop => {
                self.bump();
                let body = self.parse_block()?;
                let span = tok.span.merge(body.span);
                Some(Expr {
                    kind: ExprKind::Loop { body },
                    span,
                })
            }
            TokenKind::KwBreak => {
                self.bump();
                let value = if self.starts_expr() {
                    Some(Box::new(self.parse_expr()?))
                } else {
                    None
                };
                let end = value.as_ref().map(|v| v.span).unwrap_or(tok.span);
                Some(Expr {
                    kind: ExprKind::Break { value },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::KwContinue => {
                self.bump();
                Some(Expr {
                    kind: ExprKind::Continue,
                    span: tok.span,
                })
            }
            TokenKind::KwReturn => {
                self.bump();
                let value = if self.starts_expr() {
                    Some(Box::new(self.parse_expr()?))
                } else {
                    None
                };
                let end = value.as_ref().map(|v| v.span).unwrap_or(tok.span);
                Some(Expr {
                    kind: ExprKind::Return { value },
                    span: tok.span.merge(end),
                })
            }
            other => {
                self.diags.error(
                    "E_PARSE_EXPR",
                    format!("expected expression, found `{other}`"),
                    tok.span,
                );
                self.bump();
                None
            }
        }
    }

    fn parse_closure(&mut self) -> Option<Expr> {
        let start = self.span();
        let effect = if matches!(self.kind(), TokenKind::KwEffect) {
            Some(self.parse_effect_spec()?)
        } else {
            None
        };
        self.expect(&TokenKind::KwFn)?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        if !matches!(self.kind(), TokenKind::RParen) {
            loop {
                let p_start = self.span();
                let is_mut = self.eat(&TokenKind::KwMut).is_some();
                let p_name = self.expect_ident()?;
                let ty = if self.eat(&TokenKind::Colon).is_some() {
                    Some(self.parse_type_expr()?)
                } else {
                    None
                };
                let p_end = ty.as_ref().map(|t| t.span).unwrap_or(p_name.span);
                params.push(Param {
                    is_mut,
                    name: p_name,
                    ty,
                    span: p_start.merge(p_end),
                });
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
                if matches!(self.kind(), TokenKind::RParen) {
                    break;
                }
            }
        }
        self.expect(&TokenKind::RParen)?;
        let ret_type = if self.eat(&TokenKind::Arrow).is_some() {
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        let span = start.merge(body.span);
        Some(Expr {
            kind: ExprKind::Closure {
                effect,
                params,
                ret_type,
                body,
            },
            span,
        })
    }

    fn starts_expr(&self) -> bool {
        matches!(
            self.kind(),
            TokenKind::IntLit(_)
                | TokenKind::FloatLit(_)
                | TokenKind::KwTrue
                | TokenKind::KwFalse
                | TokenKind::CharLit(_)
                | TokenKind::StrLit(_)
                | TokenKind::BytesLit(_)
                | TokenKind::InterpStart(_)
                | TokenKind::KwNull
                | TokenKind::Ident(_)
                | TokenKind::PascalIdent(_)
                | TokenKind::Tag(_)
                | TokenKind::LParen
                | TokenKind::LBrace
                | TokenKind::Minus
                | TokenKind::KwNot
                | TokenKind::DotDot
                | TokenKind::DotDotEq
                | TokenKind::KwFn
                | TokenKind::KwEffect
                | TokenKind::KwIf
                | TokenKind::KwMatch
                | TokenKind::KwLoop
                | TokenKind::KwBreak
                | TokenKind::KwContinue
                | TokenKind::KwReturn
        )
    }

    fn parse_if(&mut self) -> Option<Expr> {
        let start = self.expect(&TokenKind::KwIf)?.span;
        if self.eat(&TokenKind::KwLet).is_some() {
            let pattern = self.parse_pattern()?;
            self.expect(&TokenKind::Eq)?;
            let scrutinee = self.parse_header_expr()?;
            let then_block = self.parse_block()?;
            let else_branch = self.parse_optional_else()?;
            let end = else_branch
                .as_ref()
                .map(|e| e.span)
                .unwrap_or(then_block.span);
            return Some(Expr {
                kind: ExprKind::IfLet {
                    pattern,
                    scrutinee: Box::new(scrutinee),
                    then_block,
                    else_branch,
                },
                span: start.merge(end),
            });
        }

        let cond = self.parse_header_expr()?;
        let then_block = self.parse_block()?;
        let else_branch = self.parse_optional_else()?;
        let end = else_branch
            .as_ref()
            .map(|e| e.span)
            .unwrap_or(then_block.span);
        Some(Expr {
            kind: ExprKind::If {
                cond: Box::new(cond),
                then_block,
                else_branch,
            },
            span: start.merge(end),
        })
    }

    fn parse_optional_else(&mut self) -> Option<Option<Box<Expr>>> {
        // Allow `else` on the same line or immediately following a newline after `}`.
        let saved = self.pos;
        self.skip_newlines();
        if self.eat(&TokenKind::KwElse).is_some() {
            let branch = if matches!(self.kind(), TokenKind::KwIf) {
                self.parse_if()?
            } else {
                let block = self.parse_block()?;
                let span = block.span;
                Expr {
                    kind: ExprKind::Block(block),
                    span,
                }
            };
            Some(Some(Box::new(branch)))
        } else {
            self.pos = saved;
            Some(None)
        }
    }

    fn parse_match(&mut self) -> Option<Expr> {
        let start = self.expect(&TokenKind::KwMatch)?.span;
        let scrutinee = self.parse_header_expr()?;
        self.expect(&TokenKind::LBrace)?;
        let mut arms = Vec::new();
        self.skip_seps();
        while !matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
            let pattern = self.parse_pattern()?;
            self.expect(&TokenKind::FatArrow)?;
            let body = self.parse_expr()?;
            let arm_span = pattern.span.merge(body.span);
            arms.push(MatchArm {
                pattern,
                body,
                span: arm_span,
            });
            let _ = self.eat(&TokenKind::Comma);
            self.skip_seps();
        }
        let end = self
            .expect(&TokenKind::RBrace)
            .map(|t| t.span)
            .unwrap_or(start);
        Some(Expr {
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span: start.merge(end),
        })
    }

    fn parse_pattern(&mut self) -> Option<Pattern> {
        let tok = self.cur().clone();
        match tok.kind {
            TokenKind::Ident(ref s) if s == "_" => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::Wildcard,
                    span: tok.span,
                })
            }
            TokenKind::KwMut => {
                self.bump();
                let name = self.expect_ident()?;
                Some(Pattern {
                    kind: PatternKind::Binding {
                        is_mut: true,
                        name: name.node,
                    },
                    span: tok.span.merge(name.span),
                })
            }
            TokenKind::Ident(name) => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::Binding {
                        is_mut: false,
                        name,
                    },
                    span: tok.span,
                })
            }
            TokenKind::Minus => {
                self.bump();
                match self.cur().clone().kind {
                    TokenKind::IntLit(val) => {
                        let end = self.bump().span;
                        Some(Pattern {
                            kind: PatternKind::IntLit { neg: true, val },
                            span: tok.span.merge(end),
                        })
                    }
                    other => {
                        self.diags.error(
                            "E_PARSE_PATTERN",
                            format!("expected integer literal after `-` in pattern, found `{other}`"),
                            self.span(),
                        );
                        None
                    }
                }
            }
            TokenKind::IntLit(val) => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::IntLit { neg: false, val },
                    span: tok.span,
                })
            }
            TokenKind::KwTrue => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::BoolLit(true),
                    span: tok.span,
                })
            }
            TokenKind::KwFalse => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::BoolLit(false),
                    span: tok.span,
                })
            }
            TokenKind::CharLit(c) => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::CharLit(c),
                    span: tok.span,
                })
            }
            TokenKind::StrLit(s) => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::StrLit(s),
                    span: tok.span,
                })
            }
            TokenKind::KwNull => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::NullLit,
                    span: tok.span,
                })
            }
            TokenKind::LParen => {
                self.bump();
                let rp = self.expect(&TokenKind::RParen)?;
                Some(Pattern {
                    kind: PatternKind::UnitLit,
                    span: tok.span.merge(rp.span),
                })
            }
            TokenKind::Tag(name) => {
                self.bump();
                let mut args = Vec::new();
                let mut end = tok.span;
                if self.eat(&TokenKind::LParen).is_some() {
                    if !matches!(self.kind(), TokenKind::RParen) {
                        loop {
                            args.push(self.parse_pattern()?);
                            if self.eat(&TokenKind::Comma).is_none() {
                                break;
                            }
                            if matches!(self.kind(), TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    if let Some(rp) = self.expect(&TokenKind::RParen) {
                        end = rp.span;
                    }
                }
                Some(Pattern {
                    kind: PatternKind::Tag { name, args },
                    span: tok.span.merge(end),
                })
            }
            other => {
                self.diags.error(
                    "E_PARSE_PATTERN",
                    format!("expected pattern, found `{other}`"),
                    tok.span,
                );
                let _ = self.file;
                None
            }
        }
    }
}

fn expr_to_place(expr: &Expr) -> Option<Place> {
    let mut projs = Vec::new();
    let mut cur = expr;
    loop {
        match &cur.kind {
            ExprKind::Ident(name) => {
                projs.reverse();
                return Some(Place {
                    base: Spanned::new(name.clone(), cur.span),
                    projections: projs,
                    span: expr.span,
                });
            }
            ExprKind::FieldAccess { receiver, field } => {
                projs.push(PlaceProj::Field(field.clone()));
                cur = receiver;
            }
            ExprKind::Index { receiver, index } => {
                projs.push(PlaceProj::Index((**index).clone()));
                cur = receiver;
            }
            _ => return None,
        }
    }
}

fn stmt_ends_with_block(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::While { .. } | StmtKind::For { .. } => true,
        StmtKind::Expr(e) => expr_ends_with_block(e),
        _ => false,
    }
}

fn expr_ends_with_block(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Block(_)
        | ExprKind::Loop { .. }
        | ExprKind::Match { .. } => true,
        ExprKind::If { else_branch, .. } | ExprKind::IfLet { else_branch, .. } => match else_branch
        {
            None => true,
            Some(el) => expr_ends_with_block(el),
        },
        _ => false,
    }
}
