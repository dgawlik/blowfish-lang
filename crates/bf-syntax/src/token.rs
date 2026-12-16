//! Token definitions produced by the Blowfish lexer and consumed by the parser.

use bf_diagnostics::Span;
use serde::Serialize;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TokenKind {
    // Identifiers & Tags
    /// Lowercase or `_`-prefixed identifier (`foo`, `_x`, `i64`).
    Ident(String),
    /// Uppercase-prefixed identifier (`Int`, `Float`, `MAX_LEN`, `ServerConfig`).
    PascalIdent(String),
    /// Sigil-prefixed structural variant tag (`#Ok`, `#Overflow`).
    Tag(String),

    // Literals
    IntLit(u128),
    FloatLit(f64),
    CharLit(char),
    StrLit(String),
    BytesLit(Vec<u8>),
    /// First literal segment of an interpolated string, ending at an unescaped `{`.
    InterpStart(String),
    /// Middle literal segment between `}` and the next unescaped `{`.
    InterpMid(String),
    /// Final literal segment between the last `}` and closing `"`.
    InterpEnd(String),

    // Doc comments
    ModuleDoc(String),
    DocComment(String),

    // Keywords
    KwFn,
    KwEffect,
    KwLet,
    KwMut,
    KwIf,
    KwElse,
    KwWhile,
    KwFor,
    KwIn,
    KwLoop,
    KwBreak,
    KwContinue,
    KwReturn,
    KwMatch,
    KwAnd,
    KwOr,
    KwNot,
    KwTrue,
    KwFalse,
    KwNull,
    KwPub,
    KwUse,
    KwAs,
    KwType,
    KwOpaque,
    KwAlias,
    KwInterface,
    KwImpl,
    KwConst,
    KwExtern,
    KwRef,
    KwDyn,
    KwSpawn,
    KwTrySpawn,

    // Operators
    Plus,     // +
    Minus,    // -
    Star,     // *
    Slash,    // /
    Percent,  // %
    EqEq,     // ==
    BangEq,   // !=
    Lt,       // <
    LtEq,     // <=
    Gt,       // >
    GtEq,     // >=
    Eq,       // =
    Arrow,    // ->
    FatArrow, // =>
    ColonColon, // ::
    DotDot,   // ..
    DotDotEq, // ..=
    Dot,      // .
    QDot,     // ?.
    QQ,       // ??
    Question,  // ?
    Pipe,      // |
    Backslash, // \ (row lacks constraint `r \ {f}`)

    // Delimiters & Separators
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Semi,
    Newline,
    Eof,
}

impl TokenKind {
    /// Returns true if a newline immediately following this token is suppressed
    /// by LANGUAGE.md §2.2 line-continuation rule 2.
    pub fn continues_line_after(&self) -> bool {
        matches!(
            self,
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
                | TokenKind::Comma
                | TokenKind::Eq
                | TokenKind::Arrow
                | TokenKind::FatArrow
                | TokenKind::Colon
                | TokenKind::Pipe
                | TokenKind::Backslash
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
        )
    }

    /// Returns true if a newline immediately preceding this token is suppressed
    /// by LANGUAGE.md §2.2 line-continuation rule 3 (fluent method chains).
    pub fn continues_line_before(&self) -> bool {
        matches!(self, TokenKind::Dot | TokenKind::QDot)
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenKind::Ident(s) | TokenKind::PascalIdent(s) => write!(f, "{s}"),
            TokenKind::Tag(s) => write!(f, "#{s}"),
            TokenKind::IntLit(n) => write!(f, "{n}"),
            TokenKind::FloatLit(x) => write!(f, "{x}"),
            TokenKind::CharLit(c) => write!(f, "{c:?}"),
            TokenKind::StrLit(s) => write!(f, "{s:?}"),
            TokenKind::BytesLit(b) => write!(f, "b\"({} bytes)\"", b.len()),
            TokenKind::InterpStart(s) => write!(f, "interp_start({s:?})"),
            TokenKind::InterpMid(s) => write!(f, "interp_mid({s:?})"),
            TokenKind::InterpEnd(s) => write!(f, "interp_end({s:?})"),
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}
