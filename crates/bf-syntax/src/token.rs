//! Lexical token definitions for the Blowfish front-end.
//!
//! This module defines the vocabulary shared between [`crate::lexer`] and
//! [`crate::parser`] in Stage 1 of the compiler pipeline:
//!
//! - [`TokenKind`]: Classifies every identifier, tag, literal (including
//!   segmented interpolated strings), doc comment, keyword, operator, delimiter,
//!   and stream sentinel recognized by the Blowfish grammar.
//! - [`Token`]: Pairs a [`TokenKind`] with its half-open UTF-8 byte
//!   [`bf_diagnostics::Span`] for diagnostics, formatting, and AST construction.
//!
//! Beyond passive data types, [`TokenKind`] also encodes the token-local
//! predicates consumed by [`crate::lexer::filter_newlines`] when applying
//! `LANGUAGE.md §2.2` line-continuation rules
//! ([`TokenKind::continues_line_after`] and
//! [`TokenKind::continues_line_before`]), and implements [`fmt::Display`] for
//! human-readable diagnostic rendering. Both core types derive
//! [`serde::Serialize`] so token streams can be inspected in machine-readable
//! formats by downstream tooling (such as `bf-bundle` and `bf-cli`).

use bf_diagnostics::Span;
use serde::Serialize;
use std::fmt;

/// Syntactic category and decoded payload of a single Blowfish lexical token.
///
/// Variants are grouped into identifiers and structural tags, literals
/// (including multi-part interpolated strings), documentation comments,
/// reserved keywords, operators, and delimiters/stream sentinels.
///
/// # Traits & Invariants
///
/// * Derives [`PartialEq`] rather than `Eq` because [`TokenKind::FloatLit`]
///   stores an `f64` payload.
/// * String-interpolation tokens follow the bracketed stream shape
///   `InterpStart, <expr>, (InterpMid, <expr>)*, InterpEnd`, where nested
///   interpolations may appear inside any `<expr>` segment.
/// * [`TokenKind::ModuleDoc`] and [`TokenKind::DocComment`] carry line text
///   with at most one leading ASCII space stripped by the lexer.
/// * [`crate::lexer::lex`] rewrites [`TokenKind::KwSpawn`] to
///   [`TokenKind::Ident`]`("spawn")` when immediately preceded by `.` or `::`
///   so member paths like `proc.spawn` and `std::proc::spawn` remain valid.
/// * Every token stream produced by the lexer ends with a single
///   [`TokenKind::Eof`] sentinel.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TokenKind {
    // Identifiers & Tags
    /// Lowercase or `_`-prefixed identifier (`foo`, `_x`, `i64`).
    Ident(String),
    /// Uppercase-prefixed identifier (`Int`, `Float`, `MAX_LEN`, `ServerConfig`).
    PascalIdent(String),
    /// Sigil-prefixed structural variant tag (`#Ok`, `#Overflow`).
    ///
    /// The stored `String` omits the leading `#` sigil, which [`fmt::Display`]
    /// re-attaches when rendering diagnostics.
    Tag(String),

    // Literals
    /// Unsigned integer literal value (decimal, hex, binary, or octal).
    IntLit(u128),
    /// Floating-point literal value.
    FloatLit(f64),
    /// Decoded Unicode scalar value from a character literal (`'a'`, `'\n'`).
    CharLit(char),
    /// Decoded text payload of a non-interpolated string literal (`"..."`).
    StrLit(String),
    /// Raw byte sequence from a bytes literal (`b"..."`).
    BytesLit(Vec<u8>),
    /// First literal segment of an interpolated string, ending at an unescaped `{`.
    InterpStart(String),
    /// Middle literal segment between `}` and the next unescaped `{`.
    InterpMid(String),
    /// Final literal segment between the last `}` and closing `"`.
    InterpEnd(String),

    // Doc comments
    /// Inner module documentation comment line (`//! ...`).
    ModuleDoc(String),
    /// Outer item documentation comment line (`/// ...`).
    DocComment(String),

    // Keywords
    /// `fn` — function declaration or function type/expression keyword.
    KwFn,
    /// `effect` — effect declaration keyword.
    KwEffect,
    /// `let` — immutable (or `mut`-qualified) binding keyword.
    KwLet,
    /// `mut` — mutability modifier keyword.
    KwMut,
    /// `if` — conditional branch keyword.
    KwIf,
    /// `else` — alternative branch keyword.
    KwElse,
    /// `while` — condition-controlled loop keyword.
    KwWhile,
    /// `for` — iterator loop keyword.
    KwFor,
    /// `in` — membership / `for`-loop binding separator keyword.
    KwIn,
    /// `loop` — unconditional loop keyword.
    KwLoop,
    /// `break` — loop exit keyword.
    KwBreak,
    /// `continue` — loop next-iteration keyword.
    KwContinue,
    /// `return` — function return keyword.
    KwReturn,
    /// `match` — pattern-matching expression keyword.
    KwMatch,
    /// `and` — short-circuit logical conjunction operator.
    KwAnd,
    /// `or` — short-circuit logical disjunction operator.
    KwOr,
    /// `not` — logical negation operator.
    KwNot,
    /// `true` — boolean true literal.
    KwTrue,
    /// `false` — boolean false literal.
    KwFalse,
    /// `null` — null literal.
    KwNull,
    /// `pub` — public visibility modifier.
    KwPub,
    /// `use` — module import declaration keyword.
    KwUse,
    /// `as` — import alias or type-cast keyword.
    KwAs,
    /// `type` — nominal type declaration keyword.
    KwType,
    /// `opaque` — opaque type modifier keyword.
    KwOpaque,
    /// `alias` — type alias declaration keyword.
    KwAlias,
    /// `interface` — interface declaration keyword.
    KwInterface,
    /// `impl` — interface implementation block keyword.
    KwImpl,
    /// `const` — compile-time constant declaration keyword.
    KwConst,
    /// `extern` — external linkage declaration keyword.
    KwExtern,
    /// `ref` — reference modifier keyword.
    KwRef,
    /// `dyn` — dynamic dispatch modifier keyword.
    KwDyn,
    /// `spawn` — task-spawning keyword (rewritten to `Ident("spawn")` after `.` or `::`).
    KwSpawn,
    /// `try_spawn` — fallible task-spawning keyword.
    KwTrySpawn,

    // Operators
    /// `+` — addition or unary plus.
    Plus,     // +
    /// `-` — subtraction or unary negation.
    Minus,    // -
    /// `*` — multiplication.
    Star,     // *
    /// `/` — division.
    Slash,    // /
    /// `%` — remainder.
    Percent,  // %
    /// `==` — equality comparison.
    EqEq,     // ==
    /// `!=` — inequality comparison.
    BangEq,   // !=
    /// `<` — less-than comparison or opening generic delimiter.
    Lt,       // <
    /// `<=` — less-than-or-equal comparison.
    LtEq,     // <=
    /// `>` — greater-than comparison or closing generic delimiter.
    Gt,       // >
    /// `>=` — greater-than-or-equal comparison.
    GtEq,     // >=
    /// `=` — binding or assignment operator.
    Eq,       // =
    /// `->` — return-type arrow.
    Arrow,    // ->
    /// `=>` — match-arm or closure fat arrow.
    FatArrow, // =>
    /// `::` — module/type path separator.
    ColonColon, // ::
    /// `..` — exclusive range or struct-update/rest operator.
    DotDot,   // ..
    /// `..=` — inclusive range operator.
    DotDotEq, // ..=
    /// `.` — field access or method-call dot.
    Dot,      // .
    /// `?.` — optional-chaining member access.
    QDot,     // ?.
    /// `??` — null-coalescing operator.
    QQ,       // ??
    /// `?` — error-propagation or optional type suffix.
    Question,  // ?
    /// `|` — union/pattern alternative or pipe separator.
    Pipe,      // |
    /// `\` — row-lacks constraint operator (`r \ {f}`).
    Backslash, // \ (row lacks constraint `r \ {f}`)

    // Delimiters & Separators
    /// `(` — opening parenthesis.
    LParen,
    /// `)` — closing parenthesis.
    RParen,
    /// `[` — opening square bracket.
    LBracket,
    /// `]` — closing square bracket.
    RBracket,
    /// `{` — opening brace.
    LBrace,
    /// `}` — closing brace.
    RBrace,
    /// `,` — item/argument separator.
    Comma,
    /// `:` — type annotation or key-value separator.
    Colon,
    /// `;` — explicit statement terminator.
    Semi,
    /// Logical line break emitted by [`crate::lexer::lex_raw`]; non-terminating
    /// occurrences are stripped by [`crate::lexer::filter_newlines`].
    Newline,
    /// End-of-file sentinel appended with a zero-length span at the end of input.
    Eof,
}

impl TokenKind {
    /// Returns `true` if a newline immediately following this token is
    /// suppressed by `LANGUAGE.md §2.2` line-continuation rule 2.
    ///
    /// Covers infix binary/comparison/logical operators, `??`, `..=`,
    /// assignment/arrow/separator punctuation (`,`, `=`, `->`, `=>`, `:`,
    /// `|`, `\`), and opening delimiters (`(`, `[`, `{`). Tokens such as
    /// `Dot`, `QDot`, `ColonColon`, `DotDot`, `Question`, and `KwNot` are
    /// intentionally excluded so postfix or standalone forms still terminate
    /// statements at end of line.
    ///
    /// # Returns
    ///
    /// `true` when [`crate::lexer::filter_newlines`] must discard a newline
    /// immediately after this token; `false` otherwise.
    pub fn continues_line_after(&self) -> bool {
        matches!(
            self,
            // Arithmetic, comparison, logical, and null-coalescing/inclusive-range infix ops
            TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::KwAnd
                | TokenKind::KwOr
                | TokenKind::QQ
                | TokenKind::DotDotEq
                // Assignment, arrow, annotation, alternation, and row-lacks separators
                | TokenKind::Comma
                | TokenKind::Eq
                | TokenKind::Arrow
                | TokenKind::FatArrow
                | TokenKind::Colon
                | TokenKind::Pipe
                | TokenKind::Backslash
                // Opening delimiters that defer statement termination
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
        )
    }

    /// Returns `true` if a newline immediately preceding this token is
    /// suppressed by `LANGUAGE.md §2.2` line-continuation rule 3 (fluent
    /// method chains).
    ///
    /// Only `.` and `?.` qualify; opening `(` and `[` are intentionally
    /// excluded so expressions like `foo()\n(a + b)` remain separate
    /// statements outside explicit grouping delimiters.
    ///
    /// # Returns
    ///
    /// `true` when [`crate::lexer::filter_newlines`] must discard a newline
    /// immediately before this token; `false` otherwise.
    pub fn continues_line_before(&self) -> bool {
        matches!(self, TokenKind::Dot | TokenKind::QDot)
    }
}

/// Formats a [`TokenKind`] for human-readable diagnostics and debugging output.
///
/// Identifiers, keywords, operators, and delimiters render as their source
/// lexemes, while special tokens use compact representations:
/// - [`TokenKind::Tag`] re-attaches the leading `#`.
/// - [`TokenKind::CharLit`], [`TokenKind::StrLit`], and interpolation segments
///   use Rust `Debug` quoting so escapes remain visible.
/// - [`TokenKind::BytesLit`] emits a byte-length summary rather than raw bytes.
/// - [`TokenKind::ModuleDoc`] and [`TokenKind::DocComment`] emit only their
///   `//!` / `///` prefixes.
/// - [`TokenKind::Newline`] and [`TokenKind::Eof`] render as `<newline>` and
///   `<eof>`.
impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenKind::Ident(s) | TokenKind::PascalIdent(s) => write!(f, "{s}"),
            // Re-attach the sigil stripped during lexing.
            TokenKind::Tag(s) => write!(f, "#{s}"),
            TokenKind::IntLit(n) => write!(f, "{n}"),
            TokenKind::FloatLit(x) => write!(f, "{x}"),
            TokenKind::CharLit(c) => write!(f, "{c:?}"),
            TokenKind::StrLit(s) => write!(f, "{s:?}"),
            // Summarize byte payloads to keep diagnostic messages concise.
            TokenKind::BytesLit(b) => write!(f, "b\"({} bytes)\"", b.len()),
            TokenKind::InterpStart(s) => write!(f, "interp_start({s:?})"),
            TokenKind::InterpMid(s) => write!(f, "interp_mid({s:?})"),
            TokenKind::InterpEnd(s) => write!(f, "interp_end({s:?})"),
            // Omit comment text so token expectation errors stay single-line.
            TokenKind::ModuleDoc(_) => write!(f, "//!"),
            TokenKind::DocComment(_) => write!(f, "///"),
            TokenKind::KwFn => write!(f, "fn"),
            TokenKind::KwEffect => write!(f, "effect"),
            TokenKind::KwLet => write!(f, "let"),
            TokenKind::KwMut => write!(f, "mut"),
            TokenKind::KwIf => write!(f, "if"),
            TokenKind::KwElse => write!(f, "else"),
            TokenKind::KwWhile => write!(f, "while"),
            TokenKind::KwFor => write!(f, "for"),
            TokenKind::KwIn => write!(f, "in"),
            TokenKind::KwLoop => write!(f, "loop"),
            TokenKind::KwBreak => write!(f, "break"),
            TokenKind::KwContinue => write!(f, "continue"),
            TokenKind::KwReturn => write!(f, "return"),
            TokenKind::KwMatch => write!(f, "match"),
            TokenKind::KwAnd => write!(f, "and"),
            TokenKind::KwOr => write!(f, "or"),
            TokenKind::KwNot => write!(f, "not"),
            TokenKind::KwTrue => write!(f, "true"),
            TokenKind::KwFalse => write!(f, "false"),
            TokenKind::KwNull => write!(f, "null"),
            TokenKind::KwPub => write!(f, "pub"),
            TokenKind::KwUse => write!(f, "use"),
            TokenKind::KwAs => write!(f, "as"),
            TokenKind::KwType => write!(f, "type"),
            TokenKind::KwOpaque => write!(f, "opaque"),
            TokenKind::KwAlias => write!(f, "alias"),
            TokenKind::KwInterface => write!(f, "interface"),
            TokenKind::KwImpl => write!(f, "impl"),
            TokenKind::KwConst => write!(f, "const"),
            TokenKind::KwExtern => write!(f, "extern"),
            TokenKind::KwRef => write!(f, "ref"),
            TokenKind::KwDyn => write!(f, "dyn"),
            TokenKind::KwSpawn => write!(f, "spawn"),
            TokenKind::KwTrySpawn => write!(f, "try_spawn"),
            TokenKind::Plus => write!(f, "+"),
            TokenKind::Minus => write!(f, "-"),
            TokenKind::Star => write!(f, "*"),
            TokenKind::Slash => write!(f, "/"),
            TokenKind::Percent => write!(f, "%"),
            TokenKind::EqEq => write!(f, "=="),
            TokenKind::BangEq => write!(f, "!="),
            TokenKind::Lt => write!(f, "<"),
            TokenKind::LtEq => write!(f, "<="),
            TokenKind::Gt => write!(f, ">"),
            TokenKind::GtEq => write!(f, ">="),
            TokenKind::Eq => write!(f, "="),
            TokenKind::Arrow => write!(f, "->"),
            TokenKind::FatArrow => write!(f, "=>"),
            TokenKind::ColonColon => write!(f, "::"),
            TokenKind::DotDot => write!(f, ".."),
            TokenKind::DotDotEq => write!(f, "..="),
            TokenKind::Dot => write!(f, "."),
            TokenKind::QDot => write!(f, "?."),
            TokenKind::QQ => write!(f, "??"),
            TokenKind::Question => write!(f, "?"),
            TokenKind::Pipe => write!(f, "|"),
            TokenKind::Backslash => write!(f, "\\"),
            TokenKind::LParen => write!(f, "("),
            TokenKind::RParen => write!(f, ")"),
            TokenKind::LBracket => write!(f, "["),
            TokenKind::RBracket => write!(f, "]"),
            TokenKind::LBrace => write!(f, "{{"),
            TokenKind::RBrace => write!(f, "}}"),
            TokenKind::Comma => write!(f, ","),
            TokenKind::Colon => write!(f, ":"),
            TokenKind::Semi => write!(f, ";"),
            TokenKind::Newline => write!(f, "<newline>"),
            TokenKind::Eof => write!(f, "<eof>"),
        }
    }
}

/// A single lexical token paired with its half-open UTF-8 source [`Span`].
///
/// Produced by [`crate::lexer::lex`] / [`crate::lexer::lex_raw`] and consumed
/// by [`crate::parser::parse`] as well as downstream token-scanning passes
/// (such as `bf-bundle` auditing).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Token {
    /// Lexical category and any decoded literal or identifier payload.
    pub kind: TokenKind,
    /// Half-open UTF-8 byte range `[start, end)` covered by this token in its source file.
    pub span: Span,
}

impl Token {
    /// Constructs a new [`Token`] from its lexical `kind` and source `span`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Classification and optional payload of the token.
    /// * `span` - Half-open UTF-8 byte range where the token appeared.
    ///
    /// # Returns
    ///
    /// A [`Token`] pairing `kind` with `span`.
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}
