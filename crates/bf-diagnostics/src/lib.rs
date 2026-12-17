//! Source file database, byte-offset spans, and structured compiler diagnostics.

use serde::Serialize;
use std::fmt;

/// Unique identifier for a source file stored in [`SourceDb`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct SourceId(pub u32);

/// Half-open UTF-8 byte span `[start, end)` within a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct Span {
    pub file: SourceId,
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub const fn new(file: SourceId, start: usize, end: usize) -> Self {
        Self { file, start, end }
    }

    pub const fn dummy(file: SourceId) -> Self {
        Self {
            file,
            start: 0,
            end: 0,
        }
    }

    /// Merges two spans from the same source file into their covering range.
    pub fn merge(self, other: Span) -> Span {
        debug_assert_eq!(self.file, other.file);
        Span {
            file: self.file,
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

/// A value tagged with its source [`Span`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Spanned<T> {
    pub node: T,
    pub span: Span,
}

impl<T> Spanned<T> {
    pub fn new(node: T, span: Span) -> Self {
        Self { node, span }
    }
}

/// 1-based line and column coordinate within a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineCol {
    pub line: usize,
    pub col: usize,
}

/// A single UTF-8 validated source file with precomputed line-start byte offsets.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub id: SourceId,
    pub name: String,
    pub content: String,
    line_starts: Vec<usize>,
}

impl SourceFile {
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
    pub fn line_col(&self, offset: usize) -> LineCol {
        let clamped = offset.min(self.content.len());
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

    /// Returns the source line text (without trailing `\r`/`\n`) for a 1-based line number.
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

/// Central store of all source files loaded during compilation.
#[derive(Debug, Default, Clone)]
pub struct SourceDb {
    files: Vec<SourceFile>,
}

impl SourceDb {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates raw bytes as UTF-8 and strips an optional leading UTF-8 BOM (`U+FEFF`)
    /// per LANGUAGE.md §2.1.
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

    /// Adds an already-validated UTF-8 string (stripping any leading UTF-8 BOM).
    pub fn add_str(&mut self, name: impl Into<String>, content: &str) -> SourceId {
        let stripped = content.strip_prefix('\u{FEFF}').unwrap_or(content);
        let id = SourceId(self.files.len() as u32);
        self.files
            .push(SourceFile::new(id, name.into(), stripped.to_string()));
        id
    }

    pub fn sources(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|f| f.content.as_str())
    }

    pub fn get(&self, id: SourceId) -> &SourceFile {
        &self.files[id.0 as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Severity {
    Error,
    Warning,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Severity::Error => write!(f, "error"),
            Severity::Warning => write!(f, "warning"),
        }
    }
}

/// Structured compiler diagnostic with stable error/warning code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub code: String,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn error(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Error,
            message: message.into(),
            span,
            notes: Vec::new(),
        }
    }

    pub fn warning(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Warning,
            message: message.into(),
            span,
            notes: Vec::new(),
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Renders a human-readable diagnostic with source location and caret underline.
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

/// Accumulator for compiler errors and warnings across pipeline stages.
#[derive(Debug, Default, Clone)]
pub struct DiagnosticBag {
    items: Vec<Diagnostic>,
}

impl DiagnosticBag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, diag: Diagnostic) {
        self.items.push(diag);
    }

    pub fn error(&mut self, code: impl Into<String>, message: impl Into<String>, span: Span) {
        self.items.push(Diagnostic::error(code, message, span));
    }

    pub fn warning(&mut self, code: impl Into<String>, message: impl Into<String>, span: Span) {
        self.items.push(Diagnostic::warning(code, message, span));
    }

    pub fn extend(&mut self, other: DiagnosticBag) {
        self.items.extend(other.items);
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    pub fn items(&self) -> &[Diagnostic] {
        &self.items
    }

    pub fn render_all(&self, db: &SourceDb) -> String {
        let mut out = String::new();
        for d in &self.items {
            out.push_str(&d.render(db));
        }
        out
    }
}
