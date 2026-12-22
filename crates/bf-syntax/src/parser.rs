//! Recursive-descent + flat 7-level Pratt parser for Blowfish Stage 1.
//!
//! This module consumes the filtered token stream produced by `crate::lexer`
//! and constructs an untyped [`Program`] AST for downstream compiler stages
//! (`bf-types`, `bf-stdlib`, `bf-bundle`, `bf-analyzer`, and `bf-cli`). It is
//! invoked through [`parse`] (or via `crate::parse_source`).
//!
//! # Enforced Syntax Invariants (`LANGUAGE.md §2.2–§2.4`)
//!
//! - **Statement termination**: Newlines before `(` and `[` outside grouping
//!   delimiters terminate statements rather than continuing postfix chains.
//! - **Flat 7-level expression precedence**:
//!   1. Prefix unary (`-`, `not`) and postfix (`.`, `?.`, calls, indexing, `?`)
//!   2. Multiplicative (`*`, `/`, `%`, left-associative)
//!   3. Additive (`+`, `-`, left-associative)
//!   4. Comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`, strictly non-associative,
//!      emitting `E_NON_ASSOC_CMP` on chains like `a < b < c`)
//!   5. Logical (`and`, `or`, left-associative; unparenthesized mixing emits
//!      `E_MIXED_LOGIC_OP`)
//!   6. Null-coalescing (`??`, right-associative)
//!   7. Ranges (`..`, `..=`, non-associative, emitting `E_NON_ASSOC_RANGE`)
//! - **Statement-only assignment**: `x = 1` is only valid as a statement and
//!   never as an expression.
//!
//! # Disambiguation & Recovery
//!
//! Contextual lookahead helpers resolve ambiguities without reserving extra
//! keywords or requiring turbofish syntax (generic calls `f[T](x)`, generic
//! type refs `T[U].f`, nominal record literals `T[U] { ... }`, anonymous
//! records vs. blocks, `const` vs. type generic arguments, and `if`/`while`/
//! `for`/`match` headers where a bare `{` starts the body block). Errors are
//! accumulated in [`DiagnosticBag`], and synchronization at item
//! ([`Parser::recover_item`]) and statement ([`Parser::recover_stmt`])
//! boundaries lets parsing continue to return a best-effort [`Program`].

use crate::ast::*;
use crate::token::{Token, TokenKind};
use bf_diagnostics::{DiagnosticBag, SourceId, Span, Spanned};

/// Parses a lexed and line-continuation-filtered token stream into a [`Program`].
///
/// The input `tokens` slice is expected to end with a [`TokenKind::Eof`]
/// sentinel as guaranteed by `crate::lexer::lex`. Any syntax errors encountered
/// are appended to `diags` without aborting, and a partial, best-effort AST is
/// returned.
///
/// # Arguments
///
/// * `tokens` - Token sequence emitted by `crate::lexer::lex`.
/// * `file` - Source file identifier associated with the token stream.
/// * `diags` - Diagnostic accumulator receiving parse errors.
///
/// # Returns
///
/// The parsed [`Program`] containing module doc comments and top-level items.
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

/// Stateful recursive-descent parser walking a buffered token stream.
///
/// Holds cursor state, diagnostic reporting context, and the `in_header_expr`
/// mode flag used to prevent control-flow headers from greedily consuming body
/// blocks as range endpoints or nominal record literals.
struct Parser<'a> {
    /// Complete token sequence ending with [`TokenKind::Eof`].
    tokens: Vec<Token>,
    /// Index of the current lookahead token inside `tokens`.
    pos: usize,
    /// Source file identifier for the tokens being parsed.
    file: SourceId,
    /// Shared diagnostic bag receiving syntax errors.
    diags: &'a mut DiagnosticBag,
    /// When true (inside `if`/`while`/`for`/`match` headers), a bare `{` begins the body block
    /// rather than a block-expression endpoint of an open-ended range (`a..`) or a nominal
    /// record literal (`Type { ... }`).
    in_header_expr: bool,
}

impl<'a> Parser<'a> {
    // --- Cursor & token helpers ---

    /// Returns the current token, saturating at the trailing EOF token.
    ///
    /// # Panics
    ///
    /// Panics if `tokens` is empty (violating the EOF sentinel invariant).
    fn cur(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("EOF token always present"))
    }

    /// Returns the [`TokenKind`] of the current token.
    fn kind(&self) -> &TokenKind {
        &self.cur().kind
    }

    /// Returns the source [`Span`] of the current token.
    fn span(&self) -> Span {
        self.cur().span
    }

    /// Consumes and returns the current token, clamping `pos` at the EOF sentinel.
    fn bump(&mut self) -> Token {
        let tok = self.cur().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    /// Returns `true` when the parser is positioned at [`TokenKind::Eof`].
    fn at_eof(&self) -> bool {
        matches!(self.kind(), TokenKind::Eof)
    }

    /// Advances past any contiguous newline and semicolon statement separators.
    fn skip_seps(&mut self) {
        while matches!(self.kind(), TokenKind::Newline | TokenKind::Semi) {
            self.bump();
        }
    }

    /// Advances past any contiguous newline tokens without consuming semicolons.
    fn skip_newlines(&mut self) {
        while matches!(self.kind(), TokenKind::Newline) {
            self.bump();
        }
    }

    /// Consumes and returns the current token if its kind equals `expected`.
    fn eat(&mut self, expected: &TokenKind) -> Option<Token> {
        if self.kind() == expected {
            Some(self.bump())
        } else {
            None
        }
    }

    /// Consumes the current token if it matches `expected`, otherwise emits `E_PARSE_EXPECTED`.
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

    /// Consumes a lowercase/value identifier token or emits `E_PARSE_EXPECTED`.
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

    /// Consumes an uppercase type/const identifier token or emits `E_PARSE_EXPECTED`.
    fn expect_pascal_ident(&mut self) -> Option<Spanned<String>> {
        let tok = self.cur().clone();
        match tok.kind {
            TokenKind::PascalIdent(name) => {
                self.bump();
                Some(Spanned::new(name, tok.span))
            }
            _ => {
                self.diags.error(
                    "E_PARSE_EXPECTED",
                    format!("expected uppercase type/const identifier, found `{}`", tok.kind),
                    tok.span,
                );
                None
            }
        }
    }

    /// Consumes either a lowercase or uppercase identifier token, or emits `E_PARSE_EXPECTED`.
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

    // --- Top-level program, items, & FFI ---

    /// Parses leading `//!` module doc comments followed by zero or more top-level items.
    ///
    /// Recovers to the next item keyword via [`Self::recover_item`] whenever an
    /// item or `extern` declaration fails to parse.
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
            // Peek past `pub` so `pub extern "C" fn ...` dispatches to `parse_extern`
            // rather than `parse_item`.
            if matches!(self.kind(), TokenKind::KwExtern)
                || (self.kind() == &TokenKind::KwPub
                    && self
                        .tokens
                        .get(self.pos + 1)
                        .is_some_and(|t| t.kind == TokenKind::KwExtern))
            {
                if self.parse_extern(docs, &mut items).is_none() {
                    self.recover_item();
                }
                self.skip_seps();
                continue;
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

    /// Parses a foreign function declaration block or exported `pub extern "C" fn`.
    ///
    /// Only two ABI forms are accepted (others emit `E_FFI_ABI`):
    /// - `extern "C" { ... }` / `pub extern "C" fn ...` (no `from` source)
    /// - `extern "rust" from "<source>" { ... }` (import block only)
    ///
    /// Foreign imports must be signature-only (`E_FFI_BODY` if a body is given)
    /// and are assigned an implicit unannotated [`EffectSpec`] when none is
    /// written. Parsed functions are appended directly to `items`.
    fn parse_extern(&mut self, docs: Vec<String>, items: &mut Vec<Item>) -> Option<()> {
        let start = self.span();
        let export = self.eat(&TokenKind::KwPub).is_some();
        self.expect(&TokenKind::KwExtern)?;
        let TokenKind::StrLit(abi) = self.kind().clone() else {
            self.diags
                .error("E_FFI_ABI", "expected foreign ABI string", self.span());
            return None;
        };
        self.bump();
        // `from` is a contextual keyword accepted only on foreign imports.
        let source = if matches!(self.kind(),TokenKind::Ident(s) if s=="from") {
            self.bump();
            let TokenKind::StrLit(s) = self.kind().clone() else {
                self.diags
                    .error("E_FFI_ABI", "expected source string", self.span());
                return None;
            };
            self.bump();
            Some(s)
        } else {
            None
        };
        if !matches!(
            (abi.as_str(), export, source.is_some()),
            ("C", _, false) | ("rust", false, true)
        ) {
            self.diags.error(
                "E_FFI_ABI",
                "expected extern C or extern rust from a crate or bridge",
                start,
            );
        }
        let foreign = Foreign {
            abi,
            source,
            export,
        };
        if export {
            let mut f = self.parse_fn(docs, true, start, false)?;
            f.foreign = Some(foreign);
            items.push(Item::Fn(f));
            return Some(());
        }
        self.expect(&TokenKind::LBrace)?;
        loop {
            self.skip_seps();
            let docs = self.member_docs();
            if self.eat(&TokenKind::RBrace).is_some() {
                break;
            }
            let mut f = self.parse_fn(docs, false, self.span(), true)?;
            if !f.signature_only {
                self.diags
                    .error("E_FFI_BODY", "foreign imports cannot have a body", f.span)
            }
            f.foreign = Some(foreign.clone());
            // Default foreign imports to an unannotated effect marker so callers treat them as effectful.
            if f.effect.is_none() {
                f.effect = Some(EffectSpec {
                    explicit_tags: None,
                    span: f.span,
                });
            }
            items.push(Item::Fn(f));
        }
        Some(())
    }

    /// Skips tokens until EOF or a keyword that can begin a top-level item.
    ///
    /// Synchronizes on `fn`, `effect`, `pub`, `use`, `type`, `opaque`, `alias`,
    /// and `const`.
    fn recover_item(&mut self) {
        while !self.at_eof() {
            if matches!(
                self.kind(),
                TokenKind::KwFn
                    | TokenKind::KwEffect
                    | TokenKind::KwPub
                    | TokenKind::KwUse
                    | TokenKind::KwType
                    | TokenKind::KwOpaque
                    | TokenKind::KwAlias
                    | TokenKind::KwConst
            ) {
                break;
            }
            self.bump();
        }
    }

    /// Parses a single top-level item, attaching any preceding `docs`.
    ///
    /// Dispatches `interface`, non-`pub` `impl`, `use`, `opaque type` / `type`
    /// (with optional contextual `repr(C)` prefix), `alias`, `const`, and
    /// `fn` / `effect fn`. Emits `E_PARSE_ITEM` and consumes one token on an
    /// unexpected starter token so callers always make forward progress.
    fn parse_item(&mut self, docs: Vec<String>) -> Option<Item> {
        let start = self.span();
        let mut is_pub = self.eat(&TokenKind::KwPub).is_some();
        // `repr(C)` is recognized contextually rather than as a reserved keyword.
        if matches!(self.kind(),TokenKind::Ident(s) if s=="repr") {
            self.bump();
            self.expect(&TokenKind::LParen)?;
            if self.expect_pascal_ident()?.node != "C" {
                self.diags
                    .error("E_REPR_C", "only repr(C) is supported", start)
            }
            self.expect(&TokenKind::RParen)?;
            self.skip_newlines();
            // Allow `pub` either before or after `repr(C)`.
            is_pub |= self.eat(&TokenKind::KwPub).is_some();
            let mut ty = self.parse_type_decl(docs, is_pub, start)?;
            ty.repr_c = true;
            return Some(Item::Type(ty));
        }
        match self.kind() {
            TokenKind::KwInterface => {
                self.bump();
                let name = self.expect_pascal_ident()?;
                let type_params = self.parse_type_params()?;
                let supers = self.parse_bounds()?;
                self.expect(&TokenKind::LBrace)?;
                let mut associated = vec![];
                let mut methods = vec![];
                loop {
                    let docs = self.member_docs();
                    if self.at_eof() || matches!(self.kind(), TokenKind::RBrace) {
                        break;
                    }
                    if self.eat(&TokenKind::KwType).is_some() {
                        associated.push((self.expect_pascal_ident()?, self.parse_bounds()?));
                    } else {
                        methods.push(self.parse_fn(docs, false, self.span(), true)?);
                    }
                }
                let span = start.merge(self.expect(&TokenKind::RBrace)?.span);
                Some(Item::Interface(InterfaceDecl {
                    docs,
                    is_pub,
                    name,
                    type_params,
                    supers,
                    associated,
                    methods,
                    span,
                }))
            }
            // `impl` blocks cannot carry `pub` visibility.
            TokenKind::KwImpl if !is_pub => {
                self.bump();
                let type_params = self.parse_type_params()?;
                let interface = self.parse_base_type_expr()?;
                self.expect(&TokenKind::KwFor)?;
                let target = self.parse_type_expr()?;
                self.expect(&TokenKind::LBrace)?;
                let mut associated = vec![];
                let mut methods = vec![];
                loop {
                    let docs = self.member_docs();
                    if self.at_eof() || matches!(self.kind(), TokenKind::RBrace) {
                        break;
                    }
                    if self.eat(&TokenKind::KwType).is_some() {
                        let name = self.expect_pascal_ident()?;
                        self.expect(&TokenKind::Eq)?;
                        associated.push((name, self.parse_type_expr()?));
                    } else {
                        methods.push(self.parse_fn(docs, false, self.span(), false)?);
                    }
                }
                let span = start.merge(self.expect(&TokenKind::RBrace)?.span);
                Some(Item::Impl(ImplDecl {
                    type_params,
                    interface,
                    target,
                    associated,
                    methods,
                    span,
                }))
            }
            TokenKind::KwUse => self.parse_use(is_pub, start).map(Item::Use),
            TokenKind::KwOpaque | TokenKind::KwType => {
                self.parse_type_decl(docs, is_pub, start).map(Item::Type)
            }
            TokenKind::KwAlias => self.parse_alias_decl(docs, is_pub, start).map(Item::Alias),
            TokenKind::KwConst => self.parse_const_decl(docs, is_pub, start).map(Item::Const),
            TokenKind::KwEffect | TokenKind::KwFn => {
                self.parse_fn(docs, is_pub, start, false).map(Item::Fn)
            }
            other => {
                self.diags.error(
                    "E_PARSE_ITEM",
                    format!(
                        "expected top-level item (`fn`, `effect fn`, `type`, `opaque type`, `alias`, `const`, `use`), found `{other}`"
                    ),
                    self.span(),
                );
                self.bump();
                None
            }
        }
    }

    /// Parses an optional `[...]` generic parameter list.
    ///
    /// Returns an empty `Vec` when no `[` is present. Otherwise parses any
    /// comma-separated mix of:
    /// - const parameters: `const N: Type`
    /// - type parameters (uppercase): `T` or `T: Bound1 + Bound2`
    /// - row parameters (lowercase): `r` or `r \ {label1, label2}`
    fn parse_type_params(&mut self) -> Option<Vec<TypeParam>> {
        if self.eat(&TokenKind::LBracket).is_none() {
            return Some(Vec::new());
        }
        let mut params = Vec::new();
        if !matches!(self.kind(), TokenKind::RBracket) {
            loop {
                let p_start = self.span();
                if self.eat(&TokenKind::KwConst).is_some() {
                    let name = self.expect_pascal_ident()?;
                    self.expect(&TokenKind::Colon)?;
                    let ty = self.parse_type_expr()?;
                    let span = p_start.merge(ty.span);
                    params.push(TypeParam::Const { name, ty, span });
                } else if matches!(self.kind(), TokenKind::PascalIdent(_)) {
                    let name = self.expect_pascal_ident()?;
                    let mut end = name.span;
                    let mut bounds = Vec::new();
                    if self.eat(&TokenKind::Colon).is_some() {
                        loop {
                            let b = self.parse_base_type_expr()?;
                            end = b.span;
                            bounds.push(b);
                            if self.eat(&TokenKind::Plus).is_none() {
                                break;
                            }
                        }
                    }
                    params.push(TypeParam::Type {
                        name,
                        bounds,
                        span: p_start.merge(end),
                    });
                } else {
                    let name = self.expect_ident()?;
                    let mut end = name.span;
                    let mut lacks = Vec::new();
                    // Optional row-exclusion constraint: `r \ {foo, bar}`.
                    if self.eat(&TokenKind::Backslash).is_some() {
                        self.expect(&TokenKind::LBrace)?;
                        self.skip_newlines();
                        if !matches!(self.kind(), TokenKind::RBrace) {
                            loop {
                                self.skip_newlines();
                                if matches!(self.kind(), TokenKind::RBrace) {
                                    break;
                                }
                                lacks.push(self.expect_ident()?);
                                self.skip_newlines();
                                if self.eat(&TokenKind::Comma).is_none() {
                                    break;
                                }
                                self.skip_newlines();
                                if matches!(self.kind(), TokenKind::RBrace) {
                                    break;
                                }
                            }
                        }
                        if let Some(rb) = self.expect(&TokenKind::RBrace) {
                            end = rb.span;
                        }
                    }
                    params.push(TypeParam::Row {
                        name,
                        lacks,
                        span: p_start.merge(end),
                    });
                }
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
                if matches!(self.kind(), TokenKind::RBracket) {
                    break;
                }
            }
        }
        self.expect(&TokenKind::RBracket)?;
        Some(params)
    }

    /// Parses a nominal or opaque type declaration (`[opaque] type Name[Params] = Body`).
    ///
    /// Leaves `repr_c` as `false`; callers parsing a `repr(C)` prefix set it
    /// after this method returns.
    fn parse_type_decl(&mut self, docs: Vec<String>, is_pub: bool, start: Span) -> Option<TypeDecl> {
        let is_opaque = self.eat(&TokenKind::KwOpaque).is_some();
        self.expect(&TokenKind::KwType)?;
        let name = self.expect_pascal_ident()?;
        let type_params = self.parse_type_params()?;
        self.expect(&TokenKind::Eq)?;
        let body = self.parse_type_expr()?;
        let span = start.merge(body.span);
        Some(TypeDecl {
            repr_c: false,
            docs,
            is_pub,
            is_opaque,
            name,
            type_params,
            body,
            span,
        })
    }

    /// Parses a transparent type alias declaration (`alias Name[Params] = Body`).
    fn parse_alias_decl(
        &mut self,
        docs: Vec<String>,
        is_pub: bool,
        start: Span,
    ) -> Option<AliasDecl> {
        self.expect(&TokenKind::KwAlias)?;
        let name = self.expect_pascal_ident()?;
        let type_params = self.parse_type_params()?;
        self.expect(&TokenKind::Eq)?;
        let body = self.parse_type_expr()?;
        let span = start.merge(body.span);
        Some(AliasDecl {
            docs,
            is_pub,
            name,
            type_params,
            body,
            span,
        })
    }

    /// Parses a module-level constant declaration (`const name: Type = expr`).
    fn parse_const_decl(
        &mut self,
        docs: Vec<String>,
        is_pub: bool,
        start: Span,
    ) -> Option<ConstDecl> {
        self.expect(&TokenKind::KwConst)?;
        let name = self.expect_any_ident()?;
        self.expect(&TokenKind::Colon)?;
        let ty = self.parse_type_expr()?;
        self.expect(&TokenKind::Eq)?;
        let value = self.parse_expr()?;
        let span = start.merge(value.span);
        Some(ConstDecl {
            docs,
            is_pub,
            name,
            ty,
            value,
            span,
        })
    }

    /// Parses a `use` import declaration (`use a::b`, `use a::b as c`, or `use a::{x, y as z}`).
    ///
    /// Rejects empty import groups (`use a::{}`) with `E_PARSE_EXPECTED` and
    /// ignores any trailing `as` alias when a braced group is present.
    fn parse_use(&mut self, is_pub: bool, start: Span) -> Option<UseDecl> {
        self.expect(&TokenKind::KwUse)?;
        let mut path = Vec::new();
        let mut group = Vec::new();
        let mut alias = None;

        path.push(self.expect_any_ident()?);
        let mut end = path.last().unwrap().span;

        while self.eat(&TokenKind::ColonColon).is_some() {
            if self.eat(&TokenKind::LBrace).is_some() {
                self.skip_newlines();
                if matches!(self.kind(), TokenKind::RBrace) {
                    self.diags.error(
                        "E_PARSE_EXPECTED",
                        "empty import group `{}` is not allowed",
                        self.span(),
                    );
                } else {
                    loop {
                        self.skip_newlines();
                        if matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                            break;
                        }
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
                        self.skip_newlines();
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                        self.skip_newlines();
                        if matches!(self.kind(), TokenKind::RBrace) {
                            break;
                        }
                    }
                }
                self.skip_newlines();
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

    /// Parses an `effect` annotation with an optional `<tag1, tag2>` row list.
    ///
    /// When no `<...>` clause is present, `explicit_tags` is `None`.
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

    /// Skips leading separators and collects contiguous `///` doc comments for a member item.
    fn member_docs(&mut self) -> Vec<String> {
        self.skip_seps();
        let mut docs = vec![];
        while let TokenKind::DocComment(s) = self.kind().clone() {
            docs.push(s);
            self.bump();
            self.skip_newlines();
        }
        docs
    }

    /// Parses an optional `+`-separated interface bound list introduced by `:`.
    fn parse_bounds(&mut self) -> Option<Vec<TypeExpr>> {
        let mut bs = vec![];
        if self.eat(&TokenKind::Colon).is_some() {
            loop {
                bs.push(self.parse_base_type_expr()?);
                if self.eat(&TokenKind::Plus).is_none() {
                    break;
                }
            }
        }
        Some(bs)
    }

    /// Parses a function or method declaration, including optional associated-type receiver path.
    ///
    /// Supports leading `effect[<...>]`, associated-function syntax
    /// (`fn Type.func` or `fn mod::Type.func`), generic parameters, `ref`/`mut`
    /// parameter modifiers (recording `ref` parameter indices in `FnDecl::refs`),
    /// optional return type, and signature-only declarations when `allow_sig`
    /// is `true` and no `{` body follows (used in interfaces and `extern` blocks).
    fn parse_fn(
        &mut self,
        docs: Vec<String>,
        is_pub: bool,
        start: Span,
        allow_sig: bool,
    ) -> Option<FnDecl> {
        let effect = if matches!(self.kind(), TokenKind::KwEffect) {
            Some(self.parse_effect_spec()?)
        } else {
            None
        };
        self.expect(&TokenKind::KwFn)?;
        // Parse optional associated type path (`fn Type.func` or `fn mod::Type.func`).
        let mut assoc_type = None;
        let name = if matches!(self.kind(), TokenKind::PascalIdent(_))
            || self.looks_like_assoc_fn_path()
        {
            let mut tpath = vec![self.expect_any_ident()?];
            while self.eat(&TokenKind::ColonColon).is_some() {
                tpath.push(self.expect_any_ident()?);
            }
            self.expect(&TokenKind::Dot)?;
            assoc_type = Some(tpath);
            self.expect_ident()?
        } else {
            self.expect_ident()?
        };
        let type_params = self.parse_type_params()?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        let mut refs = Vec::new();
        if !matches!(self.kind(), TokenKind::RParen) {
            loop {
                let p_start = self.span();
                // Track `ref` parameter positions out-of-band on `FnDecl::refs`.
                if self.eat(&TokenKind::KwRef).is_some() {
                    refs.push(params.len());
                }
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

        let signature_only = allow_sig && !matches!(self.kind(), TokenKind::LBrace);
        let body = if signature_only {
            Block {
                stmts: vec![],
                tail_expr: None,
                span: name.span,
            }
        } else {
            self.parse_block()?
        };
        let span = start.merge(body.span);
        Some(FnDecl {
            refs,
            foreign: None,
            signature_only,
            docs,
            is_pub,
            effect,
            assoc_type,
            name,
            type_params,
            params,
            ret_type,
            body,
            span,
        })
    }

    /// Lookahead for `fn mod::Type.func`: `Ident (:: (Ident|PascalIdent))* .`.
    fn looks_like_assoc_fn_path(&self) -> bool {
        let mut idx = self.pos;
        if !matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Ident(_) | TokenKind::PascalIdent(_))
        ) {
            return false;
        }
        idx += 1;
        while matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::ColonColon)
        ) {
            idx += 1;
            if !matches!(
                self.tokens.get(idx).map(|t| &t.kind),
                Some(TokenKind::Ident(_) | TokenKind::PascalIdent(_))
            ) {
                return false;
            }
            idx += 1;
        }
        matches!(self.tokens.get(idx).map(|t| &t.kind), Some(TokenKind::Dot))
    }

    // --- Type expressions ---

    /// Parses a type expression with zero or more postfix `?` / `??` nullable wrappers.
    fn parse_type_expr(&mut self) -> Option<TypeExpr> {
        let mut ty = self.parse_base_type_expr()?;
        loop {
            if let Some(q) = self.eat(&TokenKind::Question) {
                let span = ty.span.merge(q.span);
                ty = TypeExpr {
                    kind: TypeExprKind::Nullable(Box::new(ty)),
                    span,
                };
            } else if let Some(qq) = self.eat(&TokenKind::QQ) {
                // `T??` lexes `??` as one token; wrap twice (idempotently flattened by Stage 2).
                let span = ty.span.merge(qq.span);
                let inner = TypeExpr {
                    kind: TypeExprKind::Nullable(Box::new(ty)),
                    span,
                };
                ty = TypeExpr {
                    kind: TypeExprKind::Nullable(Box::new(inner)),
                    span,
                };
            } else {
                break;
            }
        }
        Some(ty)
    }

    /// Parses a non-nullable base type expression.
    ///
    /// Handles:
    /// - trait objects: `dyn I` and grouped `dyn (I + J)` (non-named bounds emit `E_DYN_INTERFACE`)
    /// - function types: `[effect[<...>] ] fn([mut] T, ...) [-> R]`
    /// - unit `()`, grouped `(T)`, and tuples `(T, U, ...)`
    /// - structural records: `{ doc? field?: T, ..., ..row }`
    /// - polymorphic variants: `[#Tag(T) | ... | ..row]`
    /// - fixed-size arrays: `[T; ConstExpr]`
    /// - named/path types with optional generic arguments: `mod::Type[Arg, ...]`
    ///
    /// Emits `E_PARSE_TYPE` if the current token cannot start a type expression.
    fn parse_base_type_expr(&mut self) -> Option<TypeExpr> {
        let start = self.span();
        match self.kind().clone() {
            TokenKind::KwDyn => {
                self.bump();
                // Multiple bounds require parentheses: `dyn (A + B)` vs. bare `dyn A`.
                let grouped = self.eat(&TokenKind::LParen).is_some();
                let mut bounds = vec![];
                loop {
                    let t = self.parse_base_type_expr()?;
                    if !matches!(t.kind, TypeExprKind::Named { .. }) {
                        self.diags
                            .error("E_DYN_INTERFACE", "expected interface after dyn", start);
                    }
                    bounds.push(t);
                    if !grouped || self.eat(&TokenKind::Plus).is_none() {
                        break;
                    }
                }
                let end = if grouped {
                    self.expect(&TokenKind::RParen)?.span
                } else {
                    bounds[0].span
                };
                Some(TypeExpr {
                    kind: TypeExprKind::Dyn(bounds),
                    span: start.merge(end),
                })
            }
            TokenKind::KwEffect | TokenKind::KwFn => {
                let effect = if matches!(self.kind(), TokenKind::KwEffect) {
                    Some(self.parse_effect_spec()?)
                } else {
                    None
                };
                self.expect(&TokenKind::KwFn)?;
                self.expect(&TokenKind::LParen)?;
                let mut params = Vec::new();
                // A leading `mut` inside `fn(mut T, ...)` marks an inout function type.
                let inout = self.eat(&TokenKind::KwMut).is_some();
                if inout && matches!(self.kind(), TokenKind::RParen) {
                    self.diags
                        .error("E_PARSE_EXPECTED", "expected type after mut", start);
                }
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
                        inout,
                        effect,
                        params,
                        ret,
                    },
                    span: start.merge(end),
                })
            }
            TokenKind::LParen => {
                self.bump();
                if let Some(rp) = self.eat(&TokenKind::RParen) {
                    return Some(TypeExpr {
                        kind: TypeExprKind::Unit,
                        span: start.merge(rp.span),
                    });
                }
                let first = self.parse_type_expr()?;
                // A trailing comma promotes `(T,)` to a 1-tuple; `(T)` simply groups `T`.
                if self.eat(&TokenKind::Comma).is_some() {
                    let mut elems = vec![first];
                    if !matches!(self.kind(), TokenKind::RParen) {
                        loop {
                            elems.push(self.parse_type_expr()?);
                            if self.eat(&TokenKind::Comma).is_none() {
                                break;
                            }
                            if matches!(self.kind(), TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Some(TypeExpr {
                        kind: TypeExprKind::Tuple(elems),
                        span: start.merge(end),
                    })
                } else {
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Some(TypeExpr {
                        kind: first.kind,
                        span: start.merge(end),
                    })
                }
            }
            TokenKind::LBrace => {
                self.bump();
                self.skip_newlines();
                let mut fields = Vec::new();
                let mut tail = None;
                while !matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                    let mut f_docs = Vec::new();
                    while let TokenKind::DocComment(text) = self.kind().clone() {
                        self.bump();
                        f_docs.push(text);
                        self.skip_newlines();
                    }
                    if matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                        break;
                    }
                    if self.eat(&TokenKind::DotDot).is_some() {
                        let row_name = self.expect_ident()?;
                        tail = Some(row_name);
                        self.skip_newlines();
                        let _ = self.eat(&TokenKind::Comma);
                        self.skip_newlines();
                        break;
                    }
                    let f_start = self.span();
                    let name = self.expect_ident()?;
                    let optional = self.eat(&TokenKind::Question).is_some();
                    self.expect(&TokenKind::Colon)?;
                    let ty = self.parse_type_expr()?;
                    let f_span = f_start.merge(ty.span);
                    fields.push(RecordTypeField {
                        docs: f_docs,
                        name,
                        optional,
                        ty,
                        span: f_span,
                    });
                    self.skip_newlines();
                    if self.eat(&TokenKind::Comma).is_none() {
                        break;
                    }
                    self.skip_newlines();
                }
                let end = self.expect(&TokenKind::RBrace)?.span;
                Some(TypeExpr {
                    kind: TypeExprKind::Record { fields, tail },
                    span: start.merge(end),
                })
            }
            TokenKind::LBracket => {
                self.bump();
                // Distinguish variant types (`[#Tag | ..r]`) from fixed-size arrays (`[T; N]`).
                if matches!(self.kind(), TokenKind::Tag(_) | TokenKind::DotDot) {
                    let mut arms = Vec::new();
                    let mut tail = None;
                    loop {
                        if self.eat(&TokenKind::DotDot).is_some() {
                            tail = Some(self.expect_ident()?);
                            break;
                        }
                        let TokenKind::Tag(tag) = self.kind().clone() else {
                            break;
                        };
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
                        kind: TypeExprKind::Variant { arms, tail },
                        span: start.merge(end),
                    })
                } else {
                    let elem = self.parse_type_expr()?;
                    self.expect(&TokenKind::Semi)?;
                    let len = self.parse_const_expr()?;
                    let end = self.expect(&TokenKind::RBracket)?.span;
                    Some(TypeExpr {
                        kind: TypeExprKind::Array {
                            elem: Box::new(elem),
                            len,
                        },
                        span: start.merge(end),
                    })
                }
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
                            args.push(self.parse_type_arg()?);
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

    // --- Blocks & statements ---

    /// Parses a brace-delimited [`Block`] of statements and an optional tail expression.
    ///
    /// Saves and restores `in_header_expr` so expressions inside the block are
    /// parsed with full `{ ... }` record-literal and range freedom. A final
    /// expression not followed by `;` becomes `tail_expr` (even across a
    /// newline before `}`). Consecutive statements require a newline or `;`
    /// unless the preceding statement is block-terminated (`E_PARSE_STMT_SEP`).
    /// Failed statements synchronize via [`Self::recover_stmt`].
    fn parse_block(&mut self) -> Option<Block> {
        let start = self.expect(&TokenKind::LBrace)?.span;
        let prev_header = self.in_header_expr;
        self.in_header_expr = false;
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

        self.in_header_expr = prev_header;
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

    /// Skips tokens until the next newline, semicolon, closing brace, or EOF.
    fn recover_stmt(&mut self) {
        while !matches!(
            self.kind(),
            TokenKind::Newline | TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
        ) {
            self.bump();
        }
    }

    /// Parses a single statement inside a [`Block`].
    ///
    /// Handles `let [mut] pat[: T] = expr`, `while [let pat =] expr { ... }`,
    /// `for pat in expr { ... }`, statement-level assignments (`place = expr`,
    /// rejecting invalid targets with `E_ASSIGN_TARGET`), and expression
    /// statements.
    fn parse_stmt(&mut self) -> Option<Stmt> {
        let start = self.span();
        match self.kind() {
            TokenKind::KwLet => {
                self.bump();
                let is_mut = self.eat(&TokenKind::KwMut).is_some();
                let mut pattern = self.parse_pattern()?;
                // Mirror leading `let mut` into a bare binding pattern so downstream passes see mutability on the node too.
                if is_mut {
                    if let PatternKind::Binding { is_mut: b_mut, .. } = &mut pattern.kind {
                        *b_mut = true;
                    }
                }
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
                        pattern,
                        ty,
                        value,
                    },
                    span,
                })
            }
            TokenKind::KwWhile => {
                self.bump();
                if self.eat(&TokenKind::KwLet).is_some() {
                    let pattern = self.parse_pattern()?;
                    self.expect(&TokenKind::Eq)?;
                    let scrutinee = self.parse_header_expr()?;
                    let body = self.parse_block()?;
                    let span = start.merge(body.span);
                    return Some(Stmt {
                        kind: StmtKind::WhileLet {
                            pattern,
                            scrutinee,
                            body,
                        },
                        span,
                    });
                }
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
                // Assignment is statement-only (§2.4); validate the LHS as a writable place.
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

    /// Parses an expression with `in_header_expr` set so a bare `{` starts the following body block.
    fn parse_header_expr(&mut self) -> Option<Expr> {
        let prev = self.in_header_expr;
        self.in_header_expr = true;
        let res = self.parse_expr();
        self.in_header_expr = prev;
        res
    }

    // --- Expression hierarchy (flat 7-level precedence) ---

    /// Entry point for expression parsing (flat 7-level hierarchy, `LANGUAGE.md §2.3`).
    fn parse_expr(&mut self) -> Option<Expr> {
        self.parse_range()
    }

    /// Level 7: First-class ranges (`a..b`, `a..=b`, `a..`, `..b`, `..=b`, `..`), non-associative.
    ///
    /// Rejects inclusive ranges (`..=`) without an upper bound with
    /// `E_PARSE_RANGE`, and delegates chained range detection to
    /// [`Self::reject_chained_range`].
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

    /// Returns `true` if the current token can begin the upper bound of a range.
    ///
    /// Suppresses `{` when `in_header_expr` is set so `for x in a.. { ... }`
    /// treats `{` as the loop body, and rejects range operators to catch
    /// adjacent forms like `a.. ..b`.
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

    /// Emits `E_NON_ASSOC_RANGE` and consumes a trailing chained range operator and operand.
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
    /// is a compile-time error (`E_MIXED_LOGIC_OP`) per `LANGUAGE.md §2.3`.
    fn parse_logic(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_cmp()?;
        // Records the first logical operator in the chain to catch unparenthesized mixing.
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
    ///
    /// Additional chained comparisons are still parsed into the AST after
    /// emitting the diagnostic so downstream recovery has a complete tree.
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

    /// Maps the current token to its comparison [`BinaryOp`], if any.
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

    /// Level 1b: Postfix `.0`, `.field`, `.method[T](args)`, `?.` optional chaining variants,
    /// `[T](args)`, `(args)`, `[idx]`, and `?`.
    ///
    /// Newlines before `(` or `[` are intentionally NOT skipped here so
    /// `LANGUAGE.md §2.2` statement termination holds.
    fn parse_postfix(&mut self) -> Option<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.kind() {
                TokenKind::Dot => {
                    self.bump();
                    if let TokenKind::IntLit(v) = self.kind().clone() {
                        let idx_span = self.bump().span;
                        let idx = v as usize;
                        let span = expr.span.merge(idx_span);
                        expr = Expr {
                            kind: ExprKind::TupleIndex {
                                receiver: Box::new(expr),
                                index: Spanned::new(idx, idx_span),
                            },
                            span,
                        };
                        continue;
                    }
                    let member = self.expect_any_ident()?;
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
                TokenKind::QDot => {
                    self.bump();
                    if let TokenKind::IntLit(v) = self.kind().clone() {
                        let idx_span = self.bump().span;
                        let idx = v as usize;
                        let span = expr.span.merge(idx_span);
                        expr = Expr {
                            kind: ExprKind::OptTupleIndex {
                                receiver: Box::new(expr),
                                index: Spanned::new(idx, idx_span),
                            },
                            span,
                        };
                        continue;
                    }
                    let member = self.expect_any_ident()?;
                    if matches!(self.kind(), TokenKind::LBracket) && self.looks_like_type_args_call()
                    {
                        let type_args = self.parse_type_arg_list()?;
                        self.expect(&TokenKind::LParen)?;
                        let (args, rp_span) = self.parse_call_arg_list()?;
                        let span = expr.span.merge(rp_span);
                        expr = Expr {
                            kind: ExprKind::OptMethodCall {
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
                            kind: ExprKind::OptMethodCall {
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
                            kind: ExprKind::OptFieldAccess {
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

    // --- Lookahead disambiguators ---

    /// Disambiguates generic call `foo[T](args)` from indexing `arr[i]` per `LANGUAGE.md §9`:
    /// scans forward from `[` across balanced `[...]` and checks whether `(` immediately follows `]`.
    ///
    /// Does not validate the tokens inside `[...]`; malformed type arguments are
    /// diagnosed once [`Self::parse_type_arg_list`] consumes the list.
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

    /// Checks if `[` starts a balanced `[...]` type-arg list immediately followed by `.`.
    ///
    /// Used to recognize generic associated-function paths like `Matrix[Int, 2, 3].zeros()`.
    fn looks_like_type_args_dot(&self) -> bool {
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
                            Some(TokenKind::Dot)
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

    /// Checks if `[` starts a balanced `[...]` type-arg list immediately followed by `{`.
    ///
    /// Used to recognize generic nominal record literals like `Box[Int] { val: 1 }`.
    fn looks_like_type_args_brace(&self) -> bool {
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
                            Some(TokenKind::LBrace)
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

    /// LL(2) / lookahead disambiguation for `{ ... }` as anonymous record literal vs block.
    ///
    /// Empty `{}` is ALWAYS a block returning `Unit` (`LANGUAGE.md §2.2`).
    /// `{ ident: expr, ... }` and `{ ..base, ident: expr, ... }` are record literals.
    fn looks_like_record_lit(&self) -> bool {
        if !matches!(self.kind(), TokenKind::LBrace) {
            return false;
        }
        let mut idx = self.pos + 1;
        while matches!(self.tokens.get(idx).map(|t| &t.kind), Some(TokenKind::Newline)) {
            idx += 1;
        }
        match self.tokens.get(idx).map(|t| &t.kind) {
            Some(TokenKind::Ident(_)) => {
                matches!(self.tokens.get(idx + 1).map(|t| &t.kind), Some(TokenKind::Colon))
            }
            Some(TokenKind::DotDot) => {
                // `{ ..base, field: val }` has a top-level `,` before `}`, whereas `{ ..10 }` is a block.
                let mut depth = 0usize;
                idx += 1;
                while idx < self.tokens.len() {
                    match self.tokens[idx].kind {
                        TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                        TokenKind::RParen | TokenKind::RBracket => {
                            if depth == 0 {
                                return false;
                            }
                            depth -= 1;
                        }
                        TokenKind::RBrace => {
                            if depth == 0 {
                                return false;
                            }
                            depth -= 1;
                        }
                        TokenKind::Comma if depth == 0 => return true,
                        TokenKind::Eof => return false,
                        _ => {}
                    }
                    idx += 1;
                }
                false
            }
            _ => false,
        }
    }

    // --- Literals, const expressions, generic & call arguments ---

    /// Parses `{ (..base,)? (ident: expr,)* }` (allowing empty `{}` for nominal records with all optional fields).
    ///
    /// Returns `(optional_base_expr, fields, closing_brace_span)`.
    fn parse_record_lit_body(&mut self) -> Option<(Option<Box<Expr>>, Vec<RecordLitField>, Span)> {
        self.expect(&TokenKind::LBrace)?;
        self.skip_newlines();
        let mut base = None;
        let mut fields = Vec::new();
        if self.eat(&TokenKind::DotDot).is_some() {
            let b = self.parse_expr()?;
            base = Some(Box::new(b));
            self.skip_newlines();
            let _ = self.eat(&TokenKind::Comma);
            self.skip_newlines();
        }
        while !matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
            let f_start = self.span();
            let name = self.expect_ident()?;
            self.expect(&TokenKind::Colon)?;
            let value = self.parse_expr()?;
            let f_span = f_start.merge(value.span);
            fields.push(RecordLitField {
                name,
                value,
                span: f_span,
            });
            self.skip_newlines();
            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
            self.skip_newlines();
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Some((base, fields, end))
    }

    /// Parses a compile-time [`ConstExpr`] used in `[T; N + 1]`, `[val; N]`, and generic `TypeArg`s.
    fn parse_const_expr(&mut self) -> Option<ConstExpr> {
        self.parse_const_add()
    }

    /// Parses left-associative additive const arithmetic (`+`, `-`).
    fn parse_const_add(&mut self) -> Option<ConstExpr> {
        let mut lhs = self.parse_const_mul()?;
        loop {
            let op = match self.kind() {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_const_mul()?;
            let span = lhs.span.merge(rhs.span);
            lhs = ConstExpr {
                kind: ConstExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Some(lhs)
    }

    /// Parses left-associative multiplicative const arithmetic (`*`, `/`, `%`).
    fn parse_const_mul(&mut self) -> Option<ConstExpr> {
        let mut lhs = self.parse_const_unary()?;
        loop {
            let op = match self.kind() {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_const_unary()?;
            let span = lhs.span.merge(rhs.span);
            lhs = ConstExpr {
                kind: ConstExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Some(lhs)
    }

    /// Parses prefix unary negation (`-`) in a const expression.
    fn parse_const_unary(&mut self) -> Option<ConstExpr> {
        let start = self.span();
        if self.eat(&TokenKind::Minus).is_some() {
            let inner = self.parse_const_unary()?;
            let span = start.merge(inner.span);
            return Some(ConstExpr {
                kind: ConstExprKind::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(inner),
                },
                span,
            });
        }
        self.parse_const_primary()
    }

    /// Parses an atomic const expression: integer literal, path, or parenthesized const expression.
    ///
    /// Emits `E_PARSE_TYPE` on any other token.
    fn parse_const_primary(&mut self) -> Option<ConstExpr> {
        let tok = self.cur().clone();
        match tok.kind {
            TokenKind::IntLit(v) => {
                self.bump();
                Some(ConstExpr {
                    kind: ConstExprKind::IntLit(v),
                    span: tok.span,
                })
            }
            TokenKind::Ident(first) | TokenKind::PascalIdent(first) => {
                self.bump();
                let mut path = vec![first];
                let mut end = tok.span;
                while self.eat(&TokenKind::ColonColon).is_some() {
                    let seg = self.expect_any_ident()?;
                    end = seg.span;
                    path.push(seg.node);
                }
                Some(ConstExpr {
                    kind: ConstExprKind::Path(path),
                    span: tok.span.merge(end),
                })
            }
            TokenKind::LParen => {
                self.bump();
                let inner = self.parse_const_expr()?;
                let rp = self.expect(&TokenKind::RParen)?;
                Some(ConstExpr {
                    kind: inner.kind,
                    span: tok.span.merge(rp.span),
                })
            }
            other => {
                self.diags.error(
                    "E_PARSE_TYPE",
                    format!("expected const expression, found `{other}`"),
                    tok.span,
                );
                None
            }
        }
    }

    /// Lookahead deciding whether a generic argument in `[...]` is a [`ConstExpr`] rather than a [`TypeExpr`].
    ///
    /// Classifies integer literals, leading `-`, parenthesized arithmetic
    /// expressions (distinguished from tuple/unit types via comma vs. operator
    /// lookahead), and paths immediately followed by an arithmetic operator as
    /// const arguments.
    fn looks_like_const_type_arg(&self) -> bool {
        match self.kind() {
            TokenKind::IntLit(_) | TokenKind::Minus => true,
            TokenKind::LParen => {
                // Distinguish `(N + 1)` / `(4)` from tuple/unit type `(Int, Str)` / `()`.
                let mut idx = self.pos + 1;
                let mut depth = 1usize;
                if matches!(
                    self.tokens.get(idx).map(|t| &t.kind),
                    Some(TokenKind::IntLit(_) | TokenKind::Minus)
                ) {
                    return true;
                }
                while idx < self.tokens.len() && depth > 0 {
                    match self.tokens[idx].kind {
                        TokenKind::LParen => depth += 1,
                        TokenKind::RParen => depth -= 1,
                        TokenKind::Plus
                        | TokenKind::Minus
                        | TokenKind::Star
                        | TokenKind::Slash
                        | TokenKind::Percent => return true,
                        TokenKind::Comma if depth == 1 => return false,
                        TokenKind::Eof => return false,
                        _ => {}
                    }
                    idx += 1;
                }
                // Check if followed by a const binary op after closing `)`
                matches!(
                    self.tokens.get(idx).map(|t| &t.kind),
                    Some(
                        TokenKind::Plus
                            | TokenKind::Minus
                            | TokenKind::Star
                            | TokenKind::Slash
                            | TokenKind::Percent
                    )
                )
            }
            TokenKind::Ident(_) | TokenKind::PascalIdent(_) => {
                // Path followed by arithmetic op (`N + 1`, `mod::LEN * 2`) is a `ConstExpr`.
                let mut idx = self.pos + 1;
                while matches!(
                    self.tokens.get(idx).map(|t| &t.kind),
                    Some(TokenKind::ColonColon)
                ) {
                    idx += 2;
                }
                matches!(
                    self.tokens.get(idx).map(|t| &t.kind),
                    Some(
                        TokenKind::Plus
                            | TokenKind::Minus
                            | TokenKind::Star
                            | TokenKind::Slash
                            | TokenKind::Percent
                    )
                )
            }
            _ => false,
        }
    }

    /// Parses a single generic argument: an effect row `<e1, e2>`, a [`ConstExpr`], or a [`TypeExpr`].
    fn parse_type_arg(&mut self) -> Option<TypeArg> {
        if matches!(self.kind(), TokenKind::Lt) {
            let start = self.bump().span;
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
            let end = self.expect(&TokenKind::Gt)?.span;
            return Some(TypeArg::EffectRow {
                tags,
                span: start.merge(end),
            });
        }
        if self.looks_like_const_type_arg() {
            return Some(TypeArg::Const(self.parse_const_expr()?));
        }
        Some(TypeArg::Type(self.parse_type_expr()?))
    }

    /// Parses a bracketed, comma-separated list of generic [`TypeArg`]s (`[arg1, arg2]`).
    fn parse_type_arg_list(&mut self) -> Option<Vec<TypeArg>> {
        self.expect(&TokenKind::LBracket)?;
        let mut args = Vec::new();
        if !matches!(self.kind(), TokenKind::RBracket) {
            loop {
                args.push(self.parse_type_arg()?);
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

    /// Parses the remainder of a call argument list after `(`, allowing optional `mut` per argument.
    ///
    /// Temporarily clears `in_header_expr` so record literals and ranges inside
    /// call arguments are unconstrained. Returns `(args, closing_paren_span)`.
    fn parse_call_arg_list(&mut self) -> Option<(Vec<CallArg>, Span)> {
        let prev_header = self.in_header_expr;
        self.in_header_expr = false;
        let mut args = Vec::new();
        if !matches!(self.kind(), TokenKind::RParen) {
            loop {
                let arg_start = self.span();
                let is_mut = self.eat(&TokenKind::KwMut).is_some();
                let Some(expr) = self.parse_expr() else {
                    self.in_header_expr = prev_header;
                    return None;
                };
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
        self.in_header_expr = prev_header;
        let rp = self.expect(&TokenKind::RParen)?;
        Some((args, rp.span))
    }

    /// Parses the remainder of a plain expression argument list after `(` (e.g., `#Tag(a, b)`).
    ///
    /// Temporarily clears `in_header_expr` and returns `(args, closing_paren_span)`.
    fn parse_expr_arg_list(&mut self) -> Option<(Vec<Expr>, Span)> {
        let prev_header = self.in_header_expr;
        self.in_header_expr = false;
        let mut args = Vec::new();
        if !matches!(self.kind(), TokenKind::RParen) {
            loop {
                let Some(e) = self.parse_expr() else {
                    self.in_header_expr = prev_header;
                    return None;
                };
                args.push(e);
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
                if matches!(self.kind(), TokenKind::RParen) {
                    break;
                }
            }
        }
        self.in_header_expr = prev_header;
        let rp = self.expect(&TokenKind::RParen)?;
        Some((args, rp.span))
    }

    /// Parses a primary expression at the bottom of the precedence hierarchy.
    ///
    /// Covers scalar/string/bytes/null literals, interpolated strings (rejecting
    /// empty `{}` or unclosed splices with `E_PARSE_INTERP`), `spawn`/`try_spawn`,
    /// closures, qualified/unqualified paths, type references, nominal and
    /// anonymous record literals (respecting `in_header_expr`), `#Tag` variants,
    /// unit/parenthesized/tuple expressions, array list/repeat literals, blocks,
    /// `if`/`if let`, `match`, `loop`, `break`, `continue`, and `return`.
    ///
    /// Emits `E_PARSE_EXPR` and advances one token on an unexpected starter.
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
            TokenKind::KwSpawn | TokenKind::KwTrySpawn => self.parse_spawn(),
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
                // Suppress nominal record literals inside control-flow headers so `{` opens the body.
                if !self.in_header_expr {
                    if matches!(self.kind(), TokenKind::LBrace) {
                        let (base, fields, rb_span) = self.parse_record_lit_body()?;
                        return Some(Expr {
                            kind: ExprKind::NominalRecordLit {
                                path: parts,
                                type_args: Vec::new(),
                                base,
                                fields,
                            },
                            span: tok.span.merge(rb_span),
                        });
                    }
                    if matches!(self.kind(), TokenKind::LBracket)
                        && self.looks_like_type_args_brace()
                    {
                        let type_args = self.parse_type_arg_list()?;
                        let (base, fields, rb_span) = self.parse_record_lit_body()?;
                        return Some(Expr {
                            kind: ExprKind::NominalRecordLit {
                                path: parts,
                                type_args,
                                base,
                                fields,
                            },
                            span: tok.span.merge(rb_span),
                        });
                    }
                }
                if matches!(self.kind(), TokenKind::LBracket)
                    && self.looks_like_type_args_dot()
                {
                    let type_args = self.parse_type_arg_list()?;
                    let end_span = self.tokens[self.pos.saturating_sub(1)].span;
                    return Some(Expr {
                        kind: ExprKind::TypeRef {
                            path: parts,
                            type_args,
                        },
                        span: tok.span.merge(end_span),
                    });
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
                    // Classify `mod::Type` as a type path when the final segment begins uppercase.
                    let is_type_path = parts
                        .last()
                        .and_then(|s| s.chars().next())
                        .is_some_and(|c| c.is_uppercase());
                    if is_type_path {
                        if !self.in_header_expr {
                            if matches!(self.kind(), TokenKind::LBrace) {
                                let (base, fields, rb_span) = self.parse_record_lit_body()?;
                                return Some(Expr {
                                    kind: ExprKind::NominalRecordLit {
                                        path: parts,
                                        type_args: Vec::new(),
                                        base,
                                        fields,
                                    },
                                    span: tok.span.merge(rb_span),
                                });
                            }
                            if matches!(self.kind(), TokenKind::LBracket)
                                && self.looks_like_type_args_brace()
                            {
                                let type_args = self.parse_type_arg_list()?;
                                let (base, fields, rb_span) = self.parse_record_lit_body()?;
                                return Some(Expr {
                                    kind: ExprKind::NominalRecordLit {
                                        path: parts,
                                        type_args,
                                        base,
                                        fields,
                                    },
                                    span: tok.span.merge(rb_span),
                                });
                            }
                        }
                        if matches!(self.kind(), TokenKind::LBracket)
                            && self.looks_like_type_args_dot()
                        {
                            let type_args = self.parse_type_arg_list()?;
                            let end_span = self.tokens[self.pos.saturating_sub(1)].span;
                            return Some(Expr {
                                kind: ExprKind::TypeRef {
                                    path: parts,
                                    type_args,
                                },
                                span: tok.span.merge(end_span),
                            });
                        }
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
                let prev_header = self.in_header_expr;
                self.in_header_expr = false;
                let inner = self.parse_expr()?;
                // A comma distinguishes tuple literals (including 1-tuples `(x,)`) from grouping `(x)`.
                if self.eat(&TokenKind::Comma).is_some() {
                    let mut elems = vec![inner];
                    if !matches!(self.kind(), TokenKind::RParen) {
                        loop {
                            elems.push(self.parse_expr()?);
                            if self.eat(&TokenKind::Comma).is_none() {
                                break;
                            }
                            if matches!(self.kind(), TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    self.in_header_expr = prev_header;
                    let rp = self.expect(&TokenKind::RParen)?;
                    Some(Expr {
                        kind: ExprKind::TupleLit(elems),
                        span: tok.span.merge(rp.span),
                    })
                } else {
                    self.in_header_expr = prev_header;
                    let rp = self.expect(&TokenKind::RParen)?;
                    Some(Expr {
                        kind: inner.kind,
                        span: tok.span.merge(rp.span),
                    })
                }
            }
            TokenKind::LBracket => {
                self.bump();
                let prev_header = self.in_header_expr;
                self.in_header_expr = false;
                if let Some(rb) = self.eat(&TokenKind::RBracket) {
                    self.in_header_expr = prev_header;
                    return Some(Expr {
                        kind: ExprKind::ArrayLit(Vec::new()),
                        span: tok.span.merge(rb.span),
                    });
                }
                let first = self.parse_expr()?;
                if self.eat(&TokenKind::Semi).is_some() {
                    let Some(count) = self.parse_const_expr() else {
                        self.in_header_expr = prev_header;
                        return None;
                    };
                    self.in_header_expr = prev_header;
                    let rb = self.expect(&TokenKind::RBracket)?;
                    Some(Expr {
                        kind: ExprKind::ArrayRepeat {
                            elem: Box::new(first),
                            count,
                        },
                        span: tok.span.merge(rb.span),
                    })
                } else {
                    let mut elems = vec![first];
                    while self.eat(&TokenKind::Comma).is_some() {
                        if matches!(self.kind(), TokenKind::RBracket) {
                            break;
                        }
                        elems.push(self.parse_expr()?);
                    }
                    self.in_header_expr = prev_header;
                    let rb = self.expect(&TokenKind::RBracket)?;
                    Some(Expr {
                        kind: ExprKind::ArrayLit(elems),
                        span: tok.span.merge(rb.span),
                    })
                }
            }
            TokenKind::LBrace => {
                if self.looks_like_record_lit() {
                    let prev_header = self.in_header_expr;
                    self.in_header_expr = false;
                    let res = self.parse_record_lit_body();
                    self.in_header_expr = prev_header;
                    let (base, fields, end) = res?;
                    Some(Expr {
                        kind: ExprKind::RecordLit { base, fields },
                        span: tok.span.merge(end),
                    })
                } else {
                    let block = self.parse_block()?;
                    let span = block.span;
                    Some(Expr {
                        kind: ExprKind::Block(block),
                        span,
                    })
                }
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

    /// Parses a `spawn` or `try_spawn` expression with optional `(inbox[, cap: expr])` clause.
    ///
    /// Emits `E_SPAWN_CAP` if a second argument key other than the contextual
    /// `cap` label is supplied.
    fn parse_spawn(&mut self) -> Option<Expr> {
        let start = self.span();
        let fallible = matches!(self.bump().kind, TokenKind::KwTrySpawn);
        let mut inbox = None;
        let mut capacity = None;
        if self.eat(&TokenKind::LParen).is_some() {
            inbox = Some(self.expect_ident()?);
            if self.eat(&TokenKind::Comma).is_some() {
                let key = self.expect_ident()?;
                if key.node != "cap" {
                    self.diags
                        .error("E_SPAWN_CAP", "expected cap after the inbox name", key.span);
                }
                self.expect(&TokenKind::Colon)?;
                capacity = Some(Box::new(self.parse_expr()?));
            }
            self.expect(&TokenKind::RParen)?;
        }
        let body = self.parse_block()?;
        Some(Expr {
            span: start.merge(body.span),
            kind: ExprKind::Spawn {
                fallible,
                inbox,
                capacity,
                body,
            },
        })
    }

    /// Parses an anonymous closure expression (`[effect[<...>] ] fn([mut] param[: T], ...) [-> R] { ... }`).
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

    /// Returns `true` if the current token is in the FIRST set of expressions.
    ///
    /// Used for optional operands such as bare `return`, bare `break`, and
    /// range upper bounds.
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
                | TokenKind::LBracket
                | TokenKind::LBrace
                | TokenKind::Minus
                | TokenKind::KwNot
                | TokenKind::DotDot
                | TokenKind::DotDotEq
                | TokenKind::KwSpawn
                | TokenKind::KwTrySpawn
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

    // --- Control flow & patterns ---

    /// Parses an `if` or `if let` expression with an optional `else` / `else if` branch.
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

    /// Parses an optional `else { ... }` or `else if ...` clause across newlines.
    ///
    /// Restores the cursor position when no `else` follows so a newline after
    /// `}` remains available as a statement separator in the enclosing block.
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

    /// Parses a `match scrutinee { pattern [if guard] => body, ... }` expression.
    fn parse_match(&mut self) -> Option<Expr> {
        let start = self.expect(&TokenKind::KwMatch)?.span;
        let scrutinee = self.parse_header_expr()?;
        self.expect(&TokenKind::LBrace)?;
        let mut arms = Vec::new();
        self.skip_seps();
        while !matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
            let pattern = self.parse_pattern()?;
            let guard = if self.eat(&TokenKind::KwIf).is_some() {
                Some(self.parse_expr()?)
            } else {
                None
            };
            self.expect(&TokenKind::FatArrow)?;
            let body = self.parse_expr()?;
            let arm_span = pattern.span.merge(body.span);
            arms.push(MatchArm {
                pattern,
                guard,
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

    /// Parses an atomic pattern or a `|`-separated or-pattern (`p1 | p2 | ...`).
    fn parse_pattern(&mut self) -> Option<Pattern> {
        let first = self.parse_atom_pattern()?;
        if !matches!(self.kind(), TokenKind::Pipe) {
            return Some(first);
        }
        let start = first.span;
        let mut pats = vec![first];
        while self.eat(&TokenKind::Pipe).is_some() {
            pats.push(self.parse_atom_pattern()?);
        }
        let end = pats.last().unwrap().span;
        Some(Pattern {
            kind: PatternKind::Or(pats),
            span: start.merge(end),
        })
    }

    /// Parses `{ ([mut] field[: pat],)* (..,)? }` for structural and nominal record patterns.
    ///
    /// Returns `(fields, has_rest, closing_brace_span)`.
    fn parse_record_pat_body(&mut self) -> Option<(Vec<RecordPatField>, bool, Span)> {
        self.expect(&TokenKind::LBrace)?;
        self.skip_newlines();
        let mut fields = Vec::new();
        let mut has_rest = false;
        while !matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
            if self.eat(&TokenKind::DotDot).is_some() {
                has_rest = true;
                self.skip_newlines();
                let _ = self.eat(&TokenKind::Comma);
                self.skip_newlines();
                break;
            }
            let f_start = self.span();
            let is_mut = self.eat(&TokenKind::KwMut).is_some();
            let name = self.expect_ident()?;
            let (pattern, f_end) = if self.eat(&TokenKind::Colon).is_some() {
                let p = self.parse_pattern()?;
                let pe = p.span;
                (Some(p), pe)
            } else {
                (None, name.span)
            };
            fields.push(RecordPatField {
                is_mut,
                name,
                pattern,
                span: f_start.merge(f_end),
            });
            self.skip_newlines();
            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
            self.skip_newlines();
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Some((fields, has_rest, end))
    }

    /// Parses a single non-alternation pattern.
    ///
    /// Recognizes wildcards (`_`), mutable/immutable bindings, qualified and
    /// uppercase path patterns (via [`Self::finish_path_pattern`]), numeric
    /// (including negated `-int`/`-float`), boolean, char, string, and null
    /// literals, unit/grouped/tuple patterns, record patterns, array patterns
    /// (with optional `..` / `..rest`), and `#Tag` variant patterns. Emits
    /// `E_PARSE_PATTERN` on invalid pattern tokens.
    fn parse_atom_pattern(&mut self) -> Option<Pattern> {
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
            TokenKind::Ident(first) => {
                self.bump();
                if matches!(self.kind(), TokenKind::ColonColon) {
                    let mut path = vec![first];
                    let mut end = tok.span;
                    while self.eat(&TokenKind::ColonColon).is_some() {
                        let seg = self.expect_any_ident()?;
                        end = seg.span;
                        path.push(seg.node);
                    }
                    self.finish_path_pattern(tok.span, end, path)
                } else {
                    Some(Pattern {
                        kind: PatternKind::Binding {
                            is_mut: false,
                            name: first,
                        },
                        span: tok.span,
                    })
                }
            }
            TokenKind::PascalIdent(first) => {
                self.bump();
                let mut path = vec![first];
                let mut end = tok.span;
                while self.eat(&TokenKind::ColonColon).is_some() {
                    let seg = self.expect_any_ident()?;
                    end = seg.span;
                    path.push(seg.node);
                }
                self.finish_path_pattern(tok.span, end, path)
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
                    TokenKind::FloatLit(val) => {
                        let end = self.bump().span;
                        Some(Pattern {
                            kind: PatternKind::FloatLit { neg: true, val },
                            span: tok.span.merge(end),
                        })
                    }
                    other => {
                        self.diags.error(
                            "E_PARSE_PATTERN",
                            format!("expected numeric literal after `-` in pattern, found `{other}`"),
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
            TokenKind::FloatLit(val) => {
                self.bump();
                Some(Pattern {
                    kind: PatternKind::FloatLit { neg: false, val },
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
                if let Some(rp) = self.eat(&TokenKind::RParen) {
                    return Some(Pattern {
                        kind: PatternKind::UnitLit,
                        span: tok.span.merge(rp.span),
                    });
                }
                let first = self.parse_pattern()?;
                if self.eat(&TokenKind::Comma).is_some() {
                    let mut elems = vec![first];
                    if !matches!(self.kind(), TokenKind::RParen) {
                        loop {
                            elems.push(self.parse_pattern()?);
                            if self.eat(&TokenKind::Comma).is_none() {
                                break;
                            }
                            if matches!(self.kind(), TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    let rp = self.expect(&TokenKind::RParen)?;
                    Some(Pattern {
                        kind: PatternKind::Tuple(elems),
                        span: tok.span.merge(rp.span),
                    })
                } else {
                    let rp = self.expect(&TokenKind::RParen)?;
                    Some(Pattern {
                        kind: first.kind,
                        span: tok.span.merge(rp.span),
                    })
                }
            }
            TokenKind::LBrace => {
                let (fields, has_rest, end) = self.parse_record_pat_body()?;
                Some(Pattern {
                    kind: PatternKind::Record { fields, has_rest },
                    span: tok.span.merge(end),
                })
            }
            TokenKind::LBracket => {
                self.bump();
                let mut elems = Vec::new();
                let mut rest = None;
                if !matches!(self.kind(), TokenKind::RBracket) {
                    loop {
                        if self.eat(&TokenKind::DotDot).is_some() {
                            let rest_name = if matches!(self.kind(), TokenKind::Ident(_)) {
                                Some(self.expect_ident()?)
                            } else {
                                None
                            };
                            rest = Some(rest_name);
                            let _ = self.eat(&TokenKind::Comma);
                            break;
                        }
                        elems.push(self.parse_pattern()?);
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                        if matches!(self.kind(), TokenKind::RBracket) {
                            break;
                        }
                    }
                }
                let rb = self.expect(&TokenKind::RBracket)?;
                Some(Pattern {
                    kind: PatternKind::Array { elems, rest },
                    span: tok.span.merge(rb.span),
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

    /// Completes a path-headed pattern as a nominal tuple (`P(...)`), nominal record (`P { ... }`), or constant path (`P`).
    fn finish_path_pattern(&mut self, start: Span, end: Span, path: Vec<String>) -> Option<Pattern> {
        if self.eat(&TokenKind::LParen).is_some() {
            let mut args = Vec::new();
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
            let rp = self.expect(&TokenKind::RParen)?;
            Some(Pattern {
                kind: PatternKind::NominalTuple { path, args },
                span: start.merge(rp.span),
            })
        } else if matches!(self.kind(), TokenKind::LBrace) {
            let (fields, has_rest, rb_span) = self.parse_record_pat_body()?;
            Some(Pattern {
                kind: PatternKind::NominalRecord {
                    path,
                    fields,
                    has_rest,
                },
                span: start.merge(rb_span),
            })
        } else {
            Some(Pattern {
                kind: PatternKind::ConstPath(path),
                span: start.merge(end),
            })
        }
    }
}

// --- Place lowering & statement-termination helpers ---

/// Converts a parsed LHS expression into an assignable [`Place`], or returns `None` if invalid.
///
/// Accepts a base identifier followed by any chain of field accesses (`.f`),
/// tuple indices (`.0`), and index operations (`[i]`). Projections are
/// gathered while walking outer-to-inner and reversed to match evaluation order.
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
            ExprKind::TupleIndex { receiver, index } => {
                projs.push(PlaceProj::TupleIndex(index.clone()));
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

/// Returns `true` if `stmt` ends with a closing `}` block and therefore needs no trailing separator.
fn stmt_ends_with_block(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::While { .. } | StmtKind::WhileLet { .. } | StmtKind::For { .. } => true,
        StmtKind::Expr(e) => expr_ends_with_block(e),
        _ => false,
    }
}

/// Returns `true` if `expr` is syntactically terminated by a closing `}` block.
///
/// For `if` / `if let` expressions with an `else` branch, recurses into the
/// trailing branch so `else if ...` chains are handled accurately.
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
