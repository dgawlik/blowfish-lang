//! UTF-8 lexer and `LANGUAGE.md §2.2` line-continuation token filter.
//!
//! This module implements the lexical stage of `bf-syntax`, transforming
//! UTF-8 source text stored in [`SourceDb`] into a parser-ready stream of
//! [`Token`]s. The pipeline runs in three phases:
//!
//! 1. [`lex_raw`] performs a single-pass scan over the source text, emitting
//!    every lexical token including raw [`TokenKind::Newline`] tokens and
//!    reporting errors into [`DiagnosticBag`] without aborting.
//! 2. [`filter_newlines`] applies the `LANGUAGE.md §2.2` line-continuation
//!    rules to suppress non-terminating newlines and collapse consecutive line
//!    breaks.
//! 3. [`lex`] orchestrates both passes and rewrites contextual `spawn`
//!    keywords immediately following `.` or `::` into identifiers.
//!
//! Notable lexical features include Unicode XID identifiers (`UAX #31`) split
//! by initial case into [`TokenKind::Ident`] and [`TokenKind::PascalIdent`],
//! `#Tag` variant sigils, nested `/* ... */` block comments, `//!` and `///`
//! doc comments, radix and floating-point numeric literals with `_` separators,
//! raw `b"..."` bytes literals, character literals, mode-stack interpolated
//! strings (`LANGUAGE.md §2.1`), and trailing-backslash line continuations.

use crate::token::{Token, TokenKind};
use bf_diagnostics::{DiagnosticBag, SourceDb, SourceId, Span};
use unicode_ident::{is_xid_continue, is_xid_start};

/// Lexes a UTF-8 source file into a parser-ready token stream.
///
/// Runs [`lex_raw`], applies the `LANGUAGE.md §2.2` line-continuation filter
/// via [`filter_newlines`], and performs contextual rewriting so member paths
/// such as `proc.spawn` and `std::proc::spawn` expose `spawn` as a normal
/// [`TokenKind::Ident`] instead of [`TokenKind::KwSpawn`].
///
/// # Arguments
///
/// * `db` - Source database containing the file to lex.
/// * `file` - Identifier of the target source file within `db`.
/// * `diags` - Diagnostic accumulator receiving any lexical errors.
///
/// # Returns
///
/// The filtered token stream, always terminated by [`TokenKind::Eof`]. Lexical
/// errors are recorded in `diags` and recovered with placeholder tokens so
/// scanning proceeds to EOF.
pub fn lex(db: &SourceDb, file: SourceId, diags: &mut DiagnosticBag) -> Vec<Token> {
    let raw = lex_raw(db, file, diags);
    let mut tokens = filter_newlines(raw);
    // `proc.spawn` and `std::proc::spawn` use the keyword as a member name.
    for i in 1..tokens.len() {
        if matches!(tokens[i - 1].kind, TokenKind::Dot | TokenKind::ColonColon)
            && tokens[i].kind == TokenKind::KwSpawn
        {
            tokens[i].kind = TokenKind::Ident("spawn".into());
        }
    }
    tokens
}

/// Lexes a UTF-8 source file into raw tokens prior to `§2.2` newline filtering.
///
/// Unlike [`lex`], the returned stream retains all [`TokenKind::Newline`]
/// tokens (including synthetic newlines emitted for multi-line block comments)
/// and leaves `spawn` as [`TokenKind::KwSpawn`] regardless of context.
///
/// # Arguments
///
/// * `db` - Source database containing the file to lex.
/// * `file` - Identifier of the target source file within `db`.
/// * `diags` - Diagnostic accumulator receiving any lexical errors.
///
/// # Returns
///
/// The unfiltered token stream, always terminated by [`TokenKind::Eof`].
pub fn lex_raw(db: &SourceDb, file: SourceId, diags: &mut DiagnosticBag) -> Vec<Token> {
    let src = &db.get(file).content;
    let mut lexer = Lexer {
        file,
        src,
        pos: 0,
        diags,
        interp_brace_stack: Vec::new(),
    };
    lexer.lex_all()
}

/// Single-pass cursor-based lexer over a borrowed UTF-8 source slice.
///
/// # Invariants
///
/// * `pos` always lies on a valid UTF-8 character boundary in `0..=src.len()`.
/// * Every entry pushed onto `interp_brace_stack` corresponds to an unclosed
///   `{` interpolation inside a string literal and must be popped when the
///   matching `}` resumes the literal (or drained as an error at EOF).
struct Lexer<'a> {
    /// Identifier of the source file being scanned, attached to every [`Span`].
    file: SourceId,
    /// Borrowed UTF-8 source text of `file`.
    src: &'a str,
    /// Current byte offset within `src` (always on a UTF-8 scalar boundary).
    pos: usize,
    /// Diagnostic bag where lexical errors are emitted during recovery.
    diags: &'a mut DiagnosticBag,
    /// Explicit mode stack for nested string interpolation (`LANGUAGE.md §2.1`).
    /// Each entry tracks the current brace depth inside an active `{expr}` interpolation
    /// along with the byte offset where the enclosing string literal began.
    interp_brace_stack: Vec<(usize, usize)>,
}

impl<'a> Lexer<'a> {
    /// Returns the unread suffix of the source slice starting at `self.pos`.
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    /// Returns the next Unicode scalar value without advancing the cursor.
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// Returns the second Unicode scalar value ahead without advancing the cursor.
    ///
    /// Used for two-character disambiguation such as `b"`, radix prefixes
    /// (`0x`/`0b`/`0o`), and distinguishing floats from range/method dots.
    fn peek_second(&self) -> Option<char> {
        let mut chars = self.rest().chars();
        chars.next()?;
        chars.next()
    }

    /// Consumes and returns the next Unicode scalar value, advancing `self.pos`
    /// by its UTF-8 byte length.
    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    /// Constructs a half-open [`Span`] covering `[start, self.pos)` in `self.file`.
    fn span(&self, start: usize) -> Span {
        Span::new(self.file, start, self.pos)
    }

    /// Drives the main tokenization loop until EOF, emitting diagnostics for
    /// invalid characters and unclosed interpolated strings, and appending a
    /// final [`TokenKind::Eof`] token.
    fn lex_all(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        while let Some(ch) = self.peek() {
            let start = self.pos;
            match ch {
                // Horizontal whitespace
                ' ' | '\t' => {
                    self.bump();
                }
                // Either trailing-backslash line continuation (`\` + optional spaces + newline)
                // or a `Backslash` token for row-lacks constraints (`r \ {f}`).
                '\\' => {
                    self.bump();
                    let after_bs = self.pos;
                    while matches!(self.peek(), Some(' ' | '\t')) {
                        self.bump();
                    }
                    if self.peek() == Some('\r') {
                        self.bump();
                        if self.peek() == Some('\n') {
                            self.bump();
                        }
                    } else if self.peek() == Some('\n') {
                        self.bump();
                    } else {
                        // Not followed by a newline: rewind so trailing spaces are lexed normally.
                        self.pos = after_bs;
                        tokens.push(Token::new(TokenKind::Backslash, self.span(start)));
                    }
                }
                // Line endings (`\r\n` or `\n`)
                '\r' => {
                    self.bump();
                    if self.peek() == Some('\n') {
                        self.bump();
                    }
                    tokens.push(Token::new(TokenKind::Newline, self.span(start)));
                }
                '\n' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::Newline, self.span(start)));
                }
                // Comments or `/`
                '/' => {
                    if self.rest().starts_with("//!") {
                        self.pos += 3;
                        let text = self.consume_line_rest();
                        tokens.push(Token::new(
                            TokenKind::ModuleDoc(strip_doc_space(text)),
                            self.span(start),
                        ));
                    } else if self.rest().starts_with("///") && !self.rest().starts_with("////") {
                        // Four or more slashes are ordinary comments, not doc comments.
                        self.pos += 3;
                        let text = self.consume_line_rest();
                        tokens.push(Token::new(
                            TokenKind::DocComment(strip_doc_space(text)),
                            self.span(start),
                        ));
                    } else if self.rest().starts_with("//") {
                        self.pos += 2;
                        self.consume_line_rest();
                    } else if self.rest().starts_with("/*") {
                        // Preserve statement boundaries when a block comment spans lines.
                        if self.lex_nested_block_comment(start) {
                            tokens.push(Token::new(TokenKind::Newline, self.span(start)));
                        }
                    } else {
                        self.bump();
                        tokens.push(Token::new(TokenKind::Slash, self.span(start)));
                    }
                }
                // Sigil variant tags: `#PascalIdent`
                '#' => {
                    self.bump();
                    let tag_start = self.pos;
                    match self.peek() {
                        Some(c) if is_xid_start(c) && c.is_uppercase() => {
                            self.bump();
                            while let Some(c) = self.peek() {
                                if is_xid_continue(c) {
                                    self.bump();
                                } else {
                                    break;
                                }
                            }
                            let name = self.src[tag_start..self.pos].to_string();
                            tokens.push(Token::new(TokenKind::Tag(name), self.span(start)));
                        }
                        _ => {
                            self.diags.error(
                                "E_INVALID_TAG",
                                "variant tag '#' must be immediately followed by an uppercase identifier (e.g. `#Ok`)",
                                self.span(start),
                            );
                        }
                    }
                }
                // Literals
                '"' => {
                    self.lex_string_start(start, &mut tokens);
                }
                // Checked before identifier lexing so `b"..."` is not split into `Ident("b")` + string.
                'b' if self.peek_second() == Some('"') => {
                    let bytes = self.lex_bytes(start);
                    tokens.push(Token::new(TokenKind::BytesLit(bytes), self.span(start)));
                }
                '\'' => {
                    let c = self.lex_char(start);
                    tokens.push(Token::new(TokenKind::CharLit(c), self.span(start)));
                }
                '0'..='9' => {
                    // Inspect the prior token so `t.0.1` and `t?.0.1` lex indices separately.
                    let after_dot = matches!(
                        tokens.last().map(|t| &t.kind),
                        Some(TokenKind::Dot | TokenKind::QDot)
                    );
                    let tok = self.lex_number(start, after_dot);
                    tokens.push(tok);
                }
                // Operators & Punctuation
                '+' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::Plus, self.span(start)));
                }
                '-' => {
                    self.bump();
                    if self.peek() == Some('>') {
                        self.bump();
                        tokens.push(Token::new(TokenKind::Arrow, self.span(start)));
                    } else {
                        tokens.push(Token::new(TokenKind::Minus, self.span(start)));
                    }
                }
                '*' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::Star, self.span(start)));
                }
                '%' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::Percent, self.span(start)));
                }
                '=' => {
                    self.bump();
                    match self.peek() {
                        Some('=') => {
                            self.bump();
                            tokens.push(Token::new(TokenKind::EqEq, self.span(start)));
                        }
                        Some('>') => {
                            self.bump();
                            tokens.push(Token::new(TokenKind::FatArrow, self.span(start)));
                        }
                        _ => tokens.push(Token::new(TokenKind::Eq, self.span(start))),
                    }
                }
                '!' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        tokens.push(Token::new(TokenKind::BangEq, self.span(start)));
                    } else {
                        // Boolean negation uses the `not` keyword rather than unary `!`.
                        self.diags.error(
                            "E_UNEXPECTED_CHAR",
                            "unexpected '!'; use `not` for boolean negation",
                            self.span(start),
                        );
                    }
                }
                '<' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        tokens.push(Token::new(TokenKind::LtEq, self.span(start)));
                    } else {
                        tokens.push(Token::new(TokenKind::Lt, self.span(start)));
                    }
                }
                '>' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        tokens.push(Token::new(TokenKind::GtEq, self.span(start)));
                    } else {
                        tokens.push(Token::new(TokenKind::Gt, self.span(start)));
                    }
                }
                ':' => {
                    self.bump();
                    if self.peek() == Some(':') {
                        self.bump();
                        tokens.push(Token::new(TokenKind::ColonColon, self.span(start)));
                    } else {
                        tokens.push(Token::new(TokenKind::Colon, self.span(start)));
                    }
                }
                '.' => {
                    self.bump();
                    if self.peek() == Some('.') {
                        self.bump();
                        if self.peek() == Some('=') {
                            self.bump();
                            tokens.push(Token::new(TokenKind::DotDotEq, self.span(start)));
                        } else {
                            tokens.push(Token::new(TokenKind::DotDot, self.span(start)));
                        }
                    } else {
                        tokens.push(Token::new(TokenKind::Dot, self.span(start)));
                    }
                }
                '?' => {
                    self.bump();
                    match self.peek() {
                        Some('.') => {
                            self.bump();
                            tokens.push(Token::new(TokenKind::QDot, self.span(start)));
                        }
                        Some('?') => {
                            self.bump();
                            tokens.push(Token::new(TokenKind::QQ, self.span(start)));
                        }
                        _ => tokens.push(Token::new(TokenKind::Question, self.span(start))),
                    }
                }
                '|' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::Pipe, self.span(start)));
                }
                '(' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::LParen, self.span(start)));
                }
                ')' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::RParen, self.span(start)));
                }
                '[' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::LBracket, self.span(start)));
                }
                ']' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::RBracket, self.span(start)));
                }
                '{' => {
                    self.bump();
                    // Track nested braces inside an interpolation expression so their
                    // closing `}` emits `RBrace` instead of resuming the string literal.
                    if let Some((depth, _)) = self.interp_brace_stack.last_mut() {
                        *depth += 1;
                    }
                    tokens.push(Token::new(TokenKind::LBrace, self.span(start)));
                }
                '}' => {
                    self.bump();
                    if let Some((depth, _)) = self.interp_brace_stack.last_mut() {
                        if *depth > 0 {
                            *depth -= 1;
                            tokens.push(Token::new(TokenKind::RBrace, self.span(start)));
                        } else {
                            // Depth 0 closes the active interpolation and re-enters string mode.
                            let (_, lit_start) = self.interp_brace_stack.pop().unwrap();
                            self.lex_string_continuation(start, lit_start, &mut tokens);
                        }
                    } else {
                        tokens.push(Token::new(TokenKind::RBrace, self.span(start)));
                    }
                }
                ',' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::Comma, self.span(start)));
                }
                ';' => {
                    self.bump();
                    tokens.push(Token::new(TokenKind::Semi, self.span(start)));
                }
                // Identifiers & keywords (Unicode XID per UAX #31)
                c if c == '_' || is_xid_start(c) => {
                    let tok = self.lex_ident_or_keyword(start, c);
                    tokens.push(tok);
                }
                other => {
                    self.bump();
                    self.diags.error(
                        "E_UNEXPECTED_CHAR",
                        format!("unexpected character `{other}`"),
                        self.span(start),
                    );
                }
            }
        }
        // Report any unclosed interpolated strings that reached EOF, anchored at
        // each literal's opening quote offset.
        while let Some((_, lit_start)) = self.interp_brace_stack.pop() {
            self.diags.error(
                "E_UNTERMINATED_STRING",
                "unterminated interpolated string literal",
                self.span(lit_start),
            );
        }
        tokens.push(Token::new(
            TokenKind::Eof,
            Span::new(self.file, self.pos, self.pos),
        ));
        tokens
    }

    /// Consumes characters up to (but not including) the next `\n`, `\r`, or EOF
    /// and returns the consumed slice.
    fn consume_line_rest(&mut self) -> &'a str {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c == '\n' || c == '\r' {
                break;
            }
            self.bump();
        }
        &self.src[start..self.pos]
    }

    /// Parses nestable `/* ... */` block comments starting at `start`.
    ///
    /// Tracks nesting depth so inner `/* ... */` pairs do not prematurely close
    /// the outer comment. Emits `E_UNTERMINATED_COMMENT` if EOF is reached while
    /// depth is still non-zero.
    ///
    /// # Returns
    ///
    /// `true` if the comment contained at least one `\n` or `\r`, allowing the
    /// caller to emit a synthetic [`TokenKind::Newline`].
    fn lex_nested_block_comment(&mut self, start: usize) -> bool {
        self.pos += 2; // consume `/*`
        let mut depth = 1usize;
        let mut saw_newline = false;
        while depth > 0 {
            if self.rest().starts_with("/*") {
                self.pos += 2;
                depth += 1;
            } else if self.rest().starts_with("*/") {
                self.pos += 2;
                depth -= 1;
            } else if let Some(c) = self.bump() {
                if c == '\n' || c == '\r' {
                    saw_newline = true;
                }
            } else {
                self.diags.error(
                    "E_UNTERMINATED_COMMENT",
                    "unterminated block comment `/*`",
                    self.span(start),
                );
                break;
            }
        }
        saw_newline
    }

    /// Lexes a Unicode XID identifier or reserved keyword beginning at `start`.
    ///
    /// Non-keyword tokens whose `first` character is uppercase become
    /// [`TokenKind::PascalIdent`]; lowercase and `_`-prefixed names become
    /// [`TokenKind::Ident`].
    fn lex_ident_or_keyword(&mut self, start: usize, first: char) -> Token {
        self.bump();
        while let Some(c) = self.peek() {
            if is_xid_continue(c) {
                self.bump();
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        let kind = match text {
            "fn" => TokenKind::KwFn,
            "effect" => TokenKind::KwEffect,
            "let" => TokenKind::KwLet,
            "mut" => TokenKind::KwMut,
            "if" => TokenKind::KwIf,
            "else" => TokenKind::KwElse,
            "while" => TokenKind::KwWhile,
            "for" => TokenKind::KwFor,
            "in" => TokenKind::KwIn,
            "loop" => TokenKind::KwLoop,
            "break" => TokenKind::KwBreak,
            "continue" => TokenKind::KwContinue,
            "return" => TokenKind::KwReturn,
            "match" => TokenKind::KwMatch,
            "and" => TokenKind::KwAnd,
            "or" => TokenKind::KwOr,
            "not" => TokenKind::KwNot,
            "true" => TokenKind::KwTrue,
            "false" => TokenKind::KwFalse,
            "null" => TokenKind::KwNull,
            "pub" => TokenKind::KwPub,
            "use" => TokenKind::KwUse,
            "as" => TokenKind::KwAs,
            "type" => TokenKind::KwType,
            "opaque" => TokenKind::KwOpaque,
            "alias" => TokenKind::KwAlias,
            "interface" => TokenKind::KwInterface,
            "impl" => TokenKind::KwImpl,
            "const" => TokenKind::KwConst,
            "extern" => TokenKind::KwExtern,
            "ref" => TokenKind::KwRef,
            "dyn" => TokenKind::KwDyn,
            "spawn" => TokenKind::KwSpawn,
            "try_spawn" => TokenKind::KwTrySpawn,
            _ if first.is_uppercase() => TokenKind::PascalIdent(text.to_string()),
            _ => TokenKind::Ident(text.to_string()),
        };
        Token::new(kind, self.span(start))
    }

    /// Lexes a decimal integer, decimal float, or radix-prefixed integer literal.
    ///
    /// Supports `_` visual separators and optional scientific exponents on
    /// floats. When `after_dot` is `true` (immediately following `.` or `?.`),
    /// radix prefixes, decimal fractions, and exponents are suppressed so
    /// chained tuple projections such as `t.0.1` tokenize as distinct integers.
    ///
    /// On invalid exponents, non-finite floats, or `u128` overflow, emits a
    /// diagnostic (`E_INVALID_NUMBER` or `E_INT_LITERAL_OVERFLOW`) and returns
    /// a zero-valued fallback token.
    fn lex_number(&mut self, start: usize, after_dot: bool) -> Token {
        // Check radix prefixes: 0x, 0b, 0o
        if !after_dot && self.peek() == Some('0') {
            match self.peek_second() {
                Some('x' | 'X') => {
                    self.pos += 2;
                    return self.lex_radix_int(start, 16);
                }
                Some('b' | 'B') => {
                    self.pos += 2;
                    return self.lex_radix_int(start, 2);
                }
                Some('o' | 'O') => {
                    self.pos += 2;
                    return self.lex_radix_int(start, 8);
                }
                _ => {}
            }
        }

        let mut raw = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                raw.push(c);
                self.bump();
            } else if c == '_' {
                self.bump();
            } else {
                break;
            }
        }

        let mut is_float = false;
        // Consume decimal point ONLY if not immediately after `.`/`?.` (so nested tuple
        // projections like `t.0.1` lex as separate integer indices) and followed by an ASCII digit
        // (so `0..10` and `42.trunc_to_i32()` work).
        if !after_dot
            && self.peek() == Some('.')
            && self.peek_second().is_some_and(|c| c.is_ascii_digit())
        {
            is_float = true;
            raw.push('.');
            self.bump();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    raw.push(c);
                    self.bump();
                } else if c == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
        }

        if !after_dot && matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            // Normalize `E` to `e` before calling `f64::from_str`.
            raw.push('e');
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                raw.push(self.bump().unwrap());
            }
            let mut exp_digits = 0usize;
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    raw.push(c);
                    exp_digits += 1;
                    self.bump();
                } else if c == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
            if exp_digits == 0 {
                self.diags.error(
                    "E_INVALID_NUMBER",
                    "expected digits in floating-point exponent",
                    self.span(start),
                );
                return Token::new(TokenKind::FloatLit(0.0), self.span(start));
            }
        }

        if is_float {
            match raw.parse::<f64>() {
                Ok(val) if val.is_finite() => {
                    Token::new(TokenKind::FloatLit(val), self.span(start))
                }
                _ => {
                    self.diags.error(
                        "E_INVALID_NUMBER",
                        format!("invalid or overflowing float literal `{raw}`"),
                        self.span(start),
                    );
                    Token::new(TokenKind::FloatLit(0.0), self.span(start))
                }
            }
        } else {
            match raw.parse::<u128>() {
                Ok(val) => Token::new(TokenKind::IntLit(val), self.span(start)),
                Err(_) => {
                    self.diags.error(
                        "E_INT_LITERAL_OVERFLOW",
                        format!("integer literal `{raw}` exceeds 128-bit range"),
                        self.span(start),
                    );
                    Token::new(TokenKind::IntLit(0), self.span(start))
                }
            }
        }
    }

    /// Lexes the digits of a base-`radix` (`2`, `8`, or `16`) integer literal
    /// after its prefix (`0b`, `0o`, or `0x`) has already been consumed.
    ///
    /// Ignores `_` separators, emits `E_INVALID_NUMBER` if no digits follow the
    /// prefix, and emits `E_INT_LITERAL_OVERFLOW` if the value exceeds `u128`.
    /// Returns `TokenKind::IntLit(0)` on error.
    fn lex_radix_int(&mut self, start: usize, radix: u32) -> Token {
        let mut raw = String::new();
        while let Some(c) = self.peek() {
            if c == '_' {
                self.bump();
            } else if c.is_digit(radix) {
                raw.push(c);
                self.bump();
            } else {
                break;
            }
        }
        if raw.is_empty() {
            self.diags.error(
                "E_INVALID_NUMBER",
                format!("expected base-{radix} digits after prefix"),
                self.span(start),
            );
            return Token::new(TokenKind::IntLit(0), self.span(start));
        }
        match u128::from_str_radix(&raw, radix) {
            Ok(val) => Token::new(TokenKind::IntLit(val), self.span(start)),
            Err(_) => {
                self.diags.error(
                    "E_INT_LITERAL_OVERFLOW",
                    format!("integer literal `{}` exceeds 128-bit range", &self.src[start..self.pos]),
                    self.span(start),
                );
                Token::new(TokenKind::IntLit(0), self.span(start))
            }
        }
    }

    /// Starts lexing a `"..."` string literal, supporting mode-stack `{expr}` interpolation
    /// (`LANGUAGE.md §2.1`).
    ///
    /// Plain strings emit [`TokenKind::StrLit`]. An unescaped `{` pushes a new
    /// interpolation frame anchored at `start` onto `interp_brace_stack` and
    /// emits [`TokenKind::InterpStart`]. CRLF line endings inside multiline
    /// strings are normalized to LF, and EOF emits `E_UNTERMINATED_STRING`.
    fn lex_string_start(&mut self, start: usize, tokens: &mut Vec<Token>) {
        self.bump(); // opening `"`
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => {
                    tokens.push(Token::new(TokenKind::StrLit(out), self.span(start)));
                    return;
                }
                Some('{') => {
                    self.interp_brace_stack.push((0, start));
                    tokens.push(Token::new(TokenKind::InterpStart(out), self.span(start)));
                    return;
                }
                Some('\\') => {
                    if let Some(escaped) = self.lex_escape(start) {
                        out.push(escaped);
                    }
                }
                // Normalize CRLF to LF inside multiline strings per LANGUAGE.md §2.1.
                Some('\r') => {
                    if self.peek() == Some('\n') {
                        self.bump();
                    }
                    out.push('\n');
                }
                Some(c) => out.push(c),
                None => {
                    self.diags.error(
                        "E_UNTERMINATED_STRING",
                        "unterminated string literal",
                        self.span(start),
                    );
                    tokens.push(Token::new(TokenKind::StrLit(out), self.span(start)));
                    return;
                }
            }
        }
    }

    /// Resumes lexing an enclosing string literal right after closing an interpolation `}`.
    ///
    /// Emits [`TokenKind::InterpEnd`] on the closing `"` or pushes another frame
    /// onto `interp_brace_stack` and emits [`TokenKind::InterpMid`] on a
    /// subsequent unescaped `{`. `seg_start` bounds the emitted segment token,
    /// while `lit_start` anchors diagnostics at the start of the whole literal.
    fn lex_string_continuation(&mut self, seg_start: usize, lit_start: usize, tokens: &mut Vec<Token>) {
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => {
                    tokens.push(Token::new(TokenKind::InterpEnd(out), self.span(seg_start)));
                    return;
                }
                Some('{') => {
                    self.interp_brace_stack.push((0, lit_start));
                    tokens.push(Token::new(TokenKind::InterpMid(out), self.span(seg_start)));
                    return;
                }
                Some('\\') => {
                    if let Some(escaped) = self.lex_escape(lit_start) {
                        out.push(escaped);
                    }
                }
                Some('\r') => {
                    if self.peek() == Some('\n') {
                        self.bump();
                    }
                    out.push('\n');
                }
                Some(c) => out.push(c),
                None => {
                    self.diags.error(
                        "E_UNTERMINATED_STRING",
                        "unterminated string literal",
                        self.span(lit_start),
                    );
                    tokens.push(Token::new(TokenKind::InterpEnd(out), self.span(seg_start)));
                    return;
                }
            }
        }
    }

    /// Lexes a raw `b"..."` bytes literal (no interpolation, `\x00..=\xFF` allowed).
    ///
    /// Only ASCII characters are permitted verbatim (non-ASCII characters emit
    /// `E_INVALID_BYTES_CHAR` and are skipped). CRLF sequences are normalized to
    /// `b'\n'`, and EOF emits `E_UNTERMINATED_STRING`.
    fn lex_bytes(&mut self, start: usize) -> Vec<u8> {
        self.bump(); // `b`
        self.bump(); // `"`
        let mut out = Vec::new();
        loop {
            match self.bump() {
                Some('"') => break,
                Some('\\') => {
                    if let Some(b) = self.lex_bytes_escape(start) {
                        out.push(b);
                    }
                }
                Some('\r') => {
                    if self.peek() == Some('\n') {
                        self.bump();
                    }
                    out.push(b'\n');
                }
                Some(c) if c.is_ascii() => out.push(c as u8),
                Some(c) => {
                    self.diags.error(
                        "E_INVALID_BYTES_CHAR",
                        format!(
                            "non-ASCII character `{c}` in `b\"...\"` literal; use `\\xHH` or `Bytes.from(\"...\")`"
                        ),
                        self.span(start),
                    );
                }
                None => {
                    self.diags.error(
                        "E_UNTERMINATED_STRING",
                        "unterminated bytes literal",
                        self.span(start),
                    );
                    break;
                }
            }
        }
        out
    }

    /// Decodes a single escape sequence inside a `b"..."` literal after consuming `\`.
    ///
    /// Permits raw `\xHH` escapes across the full byte range `0x00..=0xFF`,
    /// rejects Unicode `\u{...}` escapes with `E_INVALID_ESCAPE`, and reports
    /// `E_UNTERMINATED_STRING` if EOF occurs immediately after `\`.
    fn lex_bytes_escape(&mut self, lit_start: usize) -> Option<u8> {
        let esc_start = self.pos.saturating_sub(1);
        match self.bump() {
            Some('n') => Some(b'\n'),
            Some('r') => Some(b'\r'),
            Some('t') => Some(b'\t'),
            Some('\\') => Some(b'\\'),
            Some('"') => Some(b'"'),
            Some('\'') => Some(b'\''),
            Some('{') => Some(b'{'),
            Some('0') => Some(0),
            Some('x') => {
                let mut hex = String::new();
                for _ in 0..2 {
                    match self.peek() {
                        Some(c) if c.is_ascii_hexdigit() => {
                            hex.push(c);
                            self.bump();
                        }
                        _ => break,
                    }
                }
                if hex.len() != 2 {
                    self.diags.error(
                        "E_INVALID_ESCAPE",
                        "hex escape `\\xHH` requires exactly 2 hex digits",
                        self.span(esc_start),
                    );
                    return None;
                }
                Some(u8::from_str_radix(&hex, 16).unwrap())
            }
            Some('u') => {
                self.diags.error(
                    "E_INVALID_ESCAPE",
                    "Unicode escape `\\u{...}` is not allowed in `b\"...\"` bytes literals",
                    self.span(esc_start),
                );
                None
            }
            Some(other) => {
                self.diags.error(
                    "E_INVALID_ESCAPE",
                    format!("unknown escape sequence `\\{other}` in bytes literal"),
                    self.span(esc_start),
                );
                None
            }
            None => {
                self.diags.error(
                    "E_UNTERMINATED_STRING",
                    "unexpected end of file in bytes escape sequence",
                    self.span(lit_start),
                );
                None
            }
        }
    }

    /// Lexes a single-quoted character literal `'...'` containing one Unicode scalar value.
    ///
    /// Emits `E_EMPTY_CHAR` for `''` and `E_UNTERMINATED_CHAR` for raw newlines,
    /// EOF, or multi-character bodies (recovering to the next `'` or `\n`),
    /// returning `'\0'` as a placeholder on failure.
    fn lex_char(&mut self, start: usize) -> char {
        self.bump(); // opening `'`
        let ch = match self.bump() {
            Some('\\') => self.lex_escape(start).unwrap_or('\0'),
            Some('\'') => {
                self.diags.error(
                    "E_EMPTY_CHAR",
                    "empty character literal",
                    self.span(start),
                );
                return '\0';
            }
            Some('\n' | '\r') | None => {
                self.diags.error(
                    "E_UNTERMINATED_CHAR",
                    "unterminated character literal",
                    self.span(start),
                );
                return '\0';
            }
            Some(c) => c,
        };
        if self.peek() == Some('\'') {
            self.bump();
        } else {
            self.diags.error(
                "E_UNTERMINATED_CHAR",
                "character literal must contain a single Unicode scalar value",
                self.span(start),
            );
            while let Some(c) = self.peek() {
                if c == '\'' || c == '\n' {
                    if c == '\'' {
                        self.bump();
                    }
                    break;
                }
                self.bump();
            }
        }
        ch
    }

    /// Decodes a single escape sequence inside a string or character literal after
    /// consuming `\`.
    ///
    /// Unlike [`Self::lex_bytes_escape`], `\xHH` escapes are restricted to ASCII
    /// (`0x00..=0x7F`) so decoded characters stay unambiguous, while `\u{...}`
    /// accepts 1 to 6 hex digits denoting a valid Unicode scalar value
    /// (rejecting surrogates and code points above `U+10FFFF` with
    /// `E_INVALID_UNICODE_SCALAR`).
    fn lex_escape(&mut self, lit_start: usize) -> Option<char> {
        let esc_start = self.pos.saturating_sub(1);
        match self.bump() {
            Some('n') => Some('\n'),
            Some('r') => Some('\r'),
            Some('t') => Some('\t'),
            Some('\\') => Some('\\'),
            Some('"') => Some('"'),
            Some('\'') => Some('\''),
            Some('{') => Some('{'),
            Some('0') => Some('\0'),
            Some('x') => {
                let mut hex = String::new();
                for _ in 0..2 {
                    match self.peek() {
                        Some(c) if c.is_ascii_hexdigit() => {
                            hex.push(c);
                            self.bump();
                        }
                        _ => break,
                    }
                }
                if hex.len() != 2 {
                    self.diags.error(
                        "E_INVALID_ESCAPE",
                        "hex escape `\\xHH` requires exactly 2 hex digits",
                        self.span(esc_start),
                    );
                    return None;
                }
                let val = u8::from_str_radix(&hex, 16).unwrap();
                if val > 0x7F {
                    self.diags.error(
                        "E_INVALID_ESCAPE",
                        "hex escape in `Str`/`Char` must be ASCII `\\x00`..=`\\x7F` (use `\\u{...}` for Unicode)",
                        self.span(esc_start),
                    );
                    return None;
                }
                Some(val as char)
            }
            Some('u') => {
                if self.bump() != Some('{') {
                    self.diags.error(
                        "E_INVALID_ESCAPE",
                        "expected `{` after `\\u`",
                        self.span(esc_start),
                    );
                    return None;
                }
                let mut hex = String::new();
                while let Some(c) = self.peek() {
                    if c == '}' {
                        self.bump();
                        break;
                    }
                    if c.is_ascii_hexdigit() {
                        hex.push(c);
                        self.bump();
                    } else {
                        self.diags.error(
                            "E_INVALID_ESCAPE",
                            format!("invalid character `{c}` in Unicode escape"),
                            self.span(esc_start),
                        );
                        return None;
                    }
                }
                if hex.is_empty() || hex.len() > 6 {
                    self.diags.error(
                        "E_INVALID_ESCAPE",
                        "Unicode escape `\\u{...}` requires 1 to 6 hex digits",
                        self.span(esc_start),
                    );
                    return None;
                }
                let code = u32::from_str_radix(&hex, 16).unwrap_or(u32::MAX);
                match char::from_u32(code) {
                    Some(c) => Some(c),
                    None => {
                        self.diags.error(
                            "E_INVALID_UNICODE_SCALAR",
                            format!("`\\u{{{hex}}}` is not a valid Unicode scalar value (surrogates and > U+10FFFF are disallowed)"),
                            self.span(esc_start),
                        );
                        None
                    }
                }
            }
            Some(other) => {
                self.diags.error(
                    "E_INVALID_ESCAPE",
                    format!("unknown escape sequence `\\{other}`"),
                    self.span(esc_start),
                );
                None
            }
            None => {
                self.diags.error(
                    "E_UNTERMINATED_STRING",
                    "unexpected end of file in escape sequence",
                    self.span(lit_start),
                );
                None
            }
        }
    }
}

/// Strips at most one leading ASCII space from a doc comment payload so
/// `/// foo` and `///foo` normalize identically while preserving further indentation.
fn strip_doc_space(s: &str) -> String {
    s.strip_prefix(' ').unwrap_or(s).to_string()
}

/// Applies `LANGUAGE.md §2.2` line-continuation rules to a raw token stream:
///
/// 1. Suppresses newlines inside `(...)`, `[...]`, and direct string
///    interpolation expressions (`InterpStart`..`InterpEnd`), while keeping
///    statement newlines inside nested `{ ... }` blocks.
/// 2. Suppresses newlines immediately after continuation tokens (binary ops,
///    `,`, `=`, `->`, `{`, etc., per [`TokenKind::continues_line_after`]).
/// 3. Suppresses newlines immediately before `.` or `?.` (fluent method chains,
///    per [`TokenKind::continues_line_before`]).
/// 4. Drops leading newlines, collapses consecutive newlines, and preserves
///    newlines before `(` and `[` outside grouping so `foo()\n(a + b)`
///    terminates the first statement.
///
/// Unmatched closing delimiters are ignored cleanly without panicking.
///
/// # Arguments
///
/// * `raw` - Unfiltered token stream produced by [`lex_raw`].
///
/// # Returns
///
/// A new token vector with non-terminating [`TokenKind::Newline`] tokens removed.
pub fn filter_newlines(raw: Vec<Token>) -> Vec<Token> {
    /// Enclosing delimiter context tracked during newline filtering.
    ///
    /// Distinguishes `Interp` (direct `{expr}` interpolation, where newlines
    /// are suppressed) from `Brace` (block bodies, including blocks nested
    /// inside an interpolation, where statement newlines are preserved).
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Delim {
        /// Inside `(...)`.
        Paren,
        /// Inside `[...]`.
        Bracket,
        /// Inside `{...}`.
        Brace,
        /// Directly inside a string interpolation expression (`InterpStart`..`InterpEnd`).
        Interp,
    }

    let mut out: Vec<Token> = Vec::with_capacity(raw.len());
    let mut stack: Vec<Delim> = Vec::new();
    let len = raw.len();

    for i in 0..len {
        let tok = &raw[i];
        match tok.kind {
            TokenKind::LParen => {
                stack.push(Delim::Paren);
                out.push(tok.clone());
            }
            TokenKind::RParen => {
                if stack.last() == Some(&Delim::Paren) {
                    stack.pop();
                }
                out.push(tok.clone());
            }
            TokenKind::LBracket => {
                stack.push(Delim::Bracket);
                out.push(tok.clone());
            }
            TokenKind::RBracket => {
                if stack.last() == Some(&Delim::Bracket) {
                    stack.pop();
                }
                out.push(tok.clone());
            }
            TokenKind::LBrace => {
                stack.push(Delim::Brace);
                out.push(tok.clone());
            }
            TokenKind::RBrace => {
                if stack.last() == Some(&Delim::Brace) {
                    stack.pop();
                }
                out.push(tok.clone());
            }
            TokenKind::InterpStart(_) => {
                stack.push(Delim::Interp);
                out.push(tok.clone());
            }
            TokenKind::InterpMid(_) => {
                // Transitions from the previous `{expr}` into the next within the same
                // string literal, so the top-of-stack `Delim::Interp` stays active.
                out.push(tok.clone());
            }
            TokenKind::InterpEnd(_) => {
                if stack.last() == Some(&Delim::Interp) {
                    stack.pop();
                }
                out.push(tok.clone());
            }
            TokenKind::Newline => {
                // Rule 1: Inside `(...)`, `[...]`, or direct `{expr}` interpolation, newlines
                // never terminate statements. (A `{ ... }` block nested inside interpolation
                // pushes `Delim::Brace`, preserving statement newlines inside the block.)
                if matches!(
                    stack.last(),
                    Some(Delim::Paren | Delim::Bracket | Delim::Interp)
                ) {
                    continue;
                }
                // Collapse consecutive newlines and skip leading newlines at start of file.
                let prev = match out.last() {
                    Some(t) if t.kind == TokenKind::Newline => continue,
                    Some(t) => t,
                    None => continue,
                };
                // Rule 2: Suppress newline after trailing binary operator, `,`, `=`, `->`, `{`, etc.
                if prev.kind.continues_line_after() {
                    continue;
                }
                // Rule 3: Suppress newline before leading `.` or `?.` (skip any extra blank
                // lines so multi-line fluent chains remain joined).
                let next_non_nl = raw[i + 1..]
                    .iter()
                    .find(|t| t.kind != TokenKind::Newline);
                if let Some(next) = next_non_nl
                    && next.kind.continues_line_before()
                {
                    continue;
                }
                out.push(tok.clone());
            }
            _ => out.push(tok.clone()),
        }
    }
    out
}
