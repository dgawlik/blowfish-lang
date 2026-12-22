//! Source file database, byte-offset spans, and structured compiler diagnostics.
//!
//! This crate forms the foundational reporting layer shared across the compiler
//! pipeline (`bf-syntax`, `bf-hir`, `bf-types`, `bf-stdlib`, `bf-bundle`,
//! `bf-analyzer`, and `bf-cli`). It groups three core abstractions:
//!
//! - **Source storage & coordinates**: [`SourceId`], [`SourceFile`], [`SourceDb`],
//!   and [`LineCol`] manage UTF-8 validated source text and map byte offsets to
//!   1-based line/column positions.
//! - **Location tracking**: [`Span`] and [`Spanned`] attach half-open byte ranges
//!   to tokens, AST nodes, and IR elements.
//! - **Diagnostics**: [`Severity`], [`Diagnostic`], and [`DiagnosticBag`] collect
//!   and render structured compiler errors and warnings with stable codes.
//!
//! All core data types derive `serde::Serialize` so spans and diagnostics can be
//! emitted directly in machine-readable output formats.

use serde::Serialize;
use std::fmt;

/// Compact, dense identifier for a source file stored in a [`SourceDb`].
///
/// Values are assigned sequentially starting from `0` in insertion order, so
/// [`Ord`] reflects registration order. A `SourceId` is only meaningful when
/// used with the [`SourceDb`] instance that issued it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct SourceId(pub u32);

/// Half-open UTF-8 byte span `[start, end)` within a single source file.
///
/// Offsets are measured in bytes from the beginning of the normalized source
/// text stored in [`SourceDb`] (after stripping any leading UTF-8 BOM).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct Span {
    /// Identifier of the source file containing this range.
    pub file: SourceId,
    /// Inclusive starting byte offset.
    pub start: usize,
    /// Exclusive ending byte offset.
    pub end: usize,
}

impl Span {
    /// Creates a new half-open byte span `[start, end)` within `file`.
    ///
    /// This constructor does not check `start <= end` or validate offsets against
    /// the file's length.
    pub const fn new(file: SourceId, start: usize, end: usize) -> Self {
        Self { file, start, end }
    }

    /// Creates a zero-length placeholder span at byte offset `0` in `file`.
    ///
    /// Used when no exact source location applies, such as file-level encoding
    /// errors or synthesized compiler constructs.
    pub const fn dummy(file: SourceId) -> Self {
        Self {
            file,
            start: 0,
            end: 0,
        }
    }

    /// Merges two spans from the same source file into their covering range.
    ///
    /// If the two spans are disjoint, the returned span also covers the gap
    /// between them.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if `self.file != other.file`.
    pub fn merge(self, other: Span) -> Span {
        debug_assert_eq!(self.file, other.file);
        Span {
            file: self.file,
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

/// Associates a value (such as a token, AST node, or type) with its source [`Span`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Spanned<T> {
    /// The wrapped syntax or IR value.
    pub node: T,
    /// The source location from which `node` originated.
    pub span: Span,
}

impl<T> Spanned<T> {
    /// Wraps `node` together with its originating source `span`.
    pub fn new(node: T, span: Span) -> Self {
        Self { node, span }
    }
}

/// Human-facing 1-based line and column coordinate within a source file.
///
/// Produced by [`SourceFile::line_col`] for diagnostic formatting and editor
/// integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineCol {
    /// 1-based line number (delimited by `\n`).
    pub line: usize,
    /// 1-based column measured in Unicode scalar values (`char`s) from the line start.
    pub col: usize,
}

/// A single UTF-8 validated source file with precomputed line-start byte offsets.
///
/// Storing precomputed newline positions allows byte offsets to be converted to
/// [`LineCol`] coordinates in `O(log n)` time without rescanning the file.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Identifier assigned by the owning [`SourceDb`].
    pub id: SourceId,
    /// Display name or file path shown in rendered diagnostics.
    pub name: String,
    /// Normalized UTF-8 source text (leading BOM stripped if present).
    pub content: String,
    // Invariant: always contains at least `0`; each subsequent entry is the byte
    // offset immediately following a `'\n'` byte in `content`.
    line_starts: Vec<usize>,
}

impl SourceFile {
    /// Constructs a `SourceFile` and indexes the starting byte offset of every line.
    fn new(id: SourceId, name: String, content: String) -> Self {
        let mut line_starts = vec![0];
        for (idx, b) in content.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self {
            id,
            name,
            content,
            line_starts,
        }
    }

    /// Maps a UTF-8 byte offset to a 1-based `(line, col)` coordinate.
    ///
    /// Offsets past the end of the file are clamped to `self.content.len()`.
    /// Column numbers count Unicode scalar values (`char`s), not raw bytes.
    ///
    /// # Panics
    ///
    /// Panics if the clamped offset does not fall on a UTF-8 character boundary.
    pub fn line_col(&self, offset: usize) -> LineCol {
        let clamped = offset.min(self.content.len());
        // Exact match means `clamped` is the first byte of a new line; otherwise
        // `i - 1` is the index of the preceding line start.
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx];
        let col = self.content[line_start..clamped].chars().count() + 1;
        LineCol {
            line: line_idx + 1,
            col,
        }
    }

    /// Returns the source line text without trailing `\r` or `\n` for a 1-based line number.
    ///
    /// Handles both LF (`\n`) and CRLF (`\r\n`) line endings. Returns `""` when
    /// `line_1based` is `0` or exceeds the number of lines in the file.
    pub fn line_text(&self, line_1based: usize) -> &str {
        if line_1based == 0 || line_1based > self.line_starts.len() {
            return "";
        }
        let start = self.line_starts[line_1based - 1];
        let end = if line_1based < self.line_starts.len() {
            self.line_starts[line_1based]
        } else {
            self.content.len()
        };
        self.content[start..end].trim_end_matches(&['\r', '\n'][..])
    }
}

/// Central append-only store of all source files loaded during compilation.
///
/// Files are stored in a dense `Vec` indexed directly by [`SourceId`], giving
/// `O(1)` lookup and ensuring previously issued identifiers remain valid for
/// the lifetime of the database.
#[derive(Debug, Default, Clone)]
pub struct SourceDb {
    files: Vec<SourceFile>,
}

impl SourceDb {
    /// Creates an empty source database.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates raw bytes as UTF-8, strips an optional leading UTF-8 BOM (`U+FEFF`)
    /// per `LANGUAGE.md §2.1`, and registers the file.
    ///
    /// # Errors
    ///
    /// Returns an `E_INVALID_UTF8` [`Diagnostic`] if `bytes` is not valid UTF-8,
    /// reporting the byte offset of the first invalid sequence. An empty
    /// placeholder entry is still inserted into the database so the diagnostic's
    /// [`Span::dummy`] resolves to the original file name when rendered.
    pub fn add_bytes(
        &mut self,
        name: impl Into<String>,
        bytes: &[u8],
    ) -> Result<SourceId, Diagnostic> {
        let name = name.into();
        match std::str::from_utf8(bytes) {
            Ok(s) => {
                let stripped = s.strip_prefix('\u{FEFF}').unwrap_or(s);
                Ok(self.add_str(name, stripped))
            }
            Err(err) => {
                // Store an empty placeholder file so spans still reference a valid SourceId.
                let id = self.add_str(name, "");
                Err(Diagnostic::error(
                    "E_INVALID_UTF8",
                    format!(
                        "source file is not valid UTF-8 (invalid sequence at byte offset {})",
                        err.valid_up_to()
                    ),
                    Span::dummy(id),
                ))
            }
        }
    }

    /// Adds an already-validated UTF-8 string to the database, stripping any
    /// leading UTF-8 BOM (`U+FEFF`).
    ///
    /// Returns the newly assigned [`SourceId`].
    pub fn add_str(&mut self, name: impl Into<String>, content: &str) -> SourceId {
        let stripped = content.strip_prefix('\u{FEFF}').unwrap_or(content);
        let id = SourceId(self.files.len() as u32);
        self.files
            .push(SourceFile::new(id, name.into(), stripped.to_string()));
        id
    }

    /// Iterates over the normalized source text of every registered file in insertion order.
    pub fn sources(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|f| f.content.as_str())
    }

    /// Returns a reference to the [`SourceFile`] associated with `id`.
    ///
    /// # Panics
    ///
    /// Panics if `id` is out of bounds (e.g., originated from a different [`SourceDb`]).
    pub fn get(&self, id: SourceId) -> &SourceFile {
        &self.files[id.0 as usize]
    }
}

/// Classification of a [`Diagnostic`]'s impact on compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Severity {
    /// Fatal diagnostic that prevents successful compilation.
    Error,
    /// Non-fatal diagnostic indicating a potential issue or lint finding.
    Warning,
}

impl fmt::Display for Severity {
    /// Formats the severity as lowercase `"error"` or `"warning"` for diagnostic headers.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Severity::Error => write!(f, "error"),
            Severity::Warning => write!(f, "warning"),
        }
    }
}

/// Structured compiler diagnostic with a stable error or warning code.
///
/// Diagnostics store raw source [`Span`]s rather than pre-formatted locations so
/// they remain lightweight during analysis and can be rendered later against
/// the owning [`SourceDb`] or serialized directly to JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// Stable diagnostic identifier (e.g., `"E_INVALID_UTF8"`).
    pub code: String,
    /// Whether this diagnostic represents an error or a warning.
    pub severity: Severity,
    /// Primary human-readable explanation of the issue.
    pub message: String,
    /// Primary source location associated with the diagnostic.
    pub span: Span,
    /// Additional context or hint lines appended after the main snippet.
    pub notes: Vec<String>,
}

impl Diagnostic {
    /// Constructs a [`Severity::Error`] diagnostic with no notes.
    pub fn error(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Error,
            message: message.into(),
            span,
            notes: Vec::new(),
        }
    }

    /// Constructs a [`Severity::Warning`] diagnostic with no notes.
    pub fn warning(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Warning,
            message: message.into(),
            span,
            notes: Vec::new(),
        }
    }

    /// Appends a supplementary note line to this diagnostic and returns `self`.
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Renders a human-readable diagnostic with source location, single-line caret
    /// underline, and any attached notes.
    ///
    /// Omits the source snippet block when the target line is empty (for example,
    /// blank lines or placeholder entries created for invalid UTF-8 files).
    ///
    /// # Panics
    ///
    /// Panics if `self.span.file` is not present in `db` or if `self.span.start`
    /// is not on a UTF-8 character boundary.
    pub fn render(&self, db: &SourceDb) -> String {
        let file = db.get(self.span.file);
        let lc = file.line_col(self.span.start);
        let mut out = format!(
            "{}[{}]: {}\n  --> {}:{}:{}\n",
            self.severity, self.code, self.message, file.name, lc.line, lc.col
        );
        let line_text = file.line_text(lc.line);
        if !line_text.is_empty() {
            let line_num = lc.line.to_string();
            let pad = " ".repeat(line_num.len());
            let caret_offset = lc.col.saturating_sub(1);
            // Always draw at least one caret (for zero-width/EOF spans) and cap
            // the underline to the starting line for multi-line spans.
            let span_len = self
                .span
                .end
                .saturating_sub(self.span.start)
                .max(1)
                .min(line_text.len().saturating_sub(caret_offset).max(1));
            out.push_str(&format!(
                "{pad} |\n{line_num} | {line_text}\n{pad} | {}{}\n",
                " ".repeat(caret_offset),
                "^".repeat(span_len)
            ));
        }
        for note in &self.notes {
            out.push_str(&format!("  = note: {note}\n"));
        }
        out
    }
}

/// Ordered accumulator for compiler errors and warnings emitted across pipeline stages.
#[derive(Debug, Default, Clone)]
pub struct DiagnosticBag {
    items: Vec<Diagnostic>,
}

impl DiagnosticBag {
    /// Creates an empty diagnostic accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a pre-constructed [`Diagnostic`] to the bag.
    pub fn push(&mut self, diag: Diagnostic) {
        self.items.push(diag);
    }

    /// Records a new [`Severity::Error`] diagnostic with the given code, message, and span.
    pub fn error(&mut self, code: impl Into<String>, message: impl Into<String>, span: Span) {
        self.items.push(Diagnostic::error(code, message, span));
    }

    /// Records a new [`Severity::Warning`] diagnostic with the given code, message, and span.
    pub fn warning(&mut self, code: impl Into<String>, message: impl Into<String>, span: Span) {
        self.items.push(Diagnostic::warning(code, message, span));
    }

    /// Appends all diagnostics from `other` into `self`, preserving order.
    pub fn extend(&mut self, other: DiagnosticBag) {
        self.items.extend(other.items);
    }

    /// Returns `true` if any recorded diagnostic has [`Severity::Error`].
    ///
    /// Warnings alone do not cause this method to return `true`.
    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    /// Returns a slice of all recorded diagnostics in insertion order.
    pub fn items(&self) -> &[Diagnostic] {
        &self.items
    }

    /// Renders all diagnostics sequentially against `db` into a single string.
    pub fn render_all(&self, db: &SourceDb) -> String {
        let mut out = String::new();
        for d in &self.items {
            out.push_str(&d.render(db));
        }
        out
    }
}
