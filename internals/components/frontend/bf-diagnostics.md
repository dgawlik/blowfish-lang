# `bf-diagnostics` — Source Database, Spans & Diagnostic Rendering

## Executive Brief

`bf-diagnostics` ([lib.rs](../../../crates/bf-diagnostics/src/lib.rs)) is the leaf foundation crate shared across every stage of the Blowfish compiler (`bf-syntax`, `bf-types`, `bf-ir`, `bf-codegen`, `bf-stdlib`, `bf-bundle`, `bf-cli`, `bf-analyzer`). It owns:

- **Source storage (`SourceDb`, `SourceFile`, `SourceId`):** UTF-8 validation, optional leading BOM stripping (`U+FEFF`), and precomputed line-start byte-offset tables for $O(\log L)$ offset-to-`(line, col)` resolution.
- **Location tagging (`Span`, `Spanned<T>`, `LineCol`):** Half-open UTF-8 byte ranges `[start, end)` scoped to a `SourceId`.
- **Structured diagnostics (`Diagnostic`, `Severity`, `DiagnosticBag`):** Stable string error/warning codes (e.g., `E_INVALID_UTF8`, `E_NON_ASSOC_CMP`), multi-note attachment, and single-line caret-underlined human-readable rendering.

**Upstream / Downstream Boundaries:**
- **Upstream:** None (depends only on `serde` and `std`).
- **Downstream:** Every compiler and tooling crate passes `&SourceDb` (or `&mut SourceDb`) and `&mut DiagnosticBag` through the pipeline.

### Critical Invariants & Non-Obvious Edge Cases

> [!IMPORTANT]
> **Same-file span merging:** `Span::merge` ([lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L31-L38)) enforces `debug_assert_eq!(self.file, other.file)`. Spans from different `SourceId`s must never be merged; cross-file references must be attached as separate notes or diagnostics.

> [!IMPORTANT]
> **Placeholder file on UTF-8 failure:** When `SourceDb::add_bytes` ([lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L130-L153)) encounters invalid UTF-8, it still inserts an empty `SourceFile` into `SourceDb.files` and attaches that valid `SourceId` to `Span::dummy(id)` in the returned `E_INVALID_UTF8` diagnostic. This guarantees `Diagnostic::render(&db)` never panics on out-of-bounds indexing into `SourceDb.files`.

> [!WARNING]
> **Line indexing vs. lexer `\r` handling & caret byte/char mismatch:**
> 1. `SourceFile::new` ([lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L69-L83)) records line starts exclusively on `b'\n'`. Bare `\r` (CR-only files) will emit `TokenKind::Newline` in `bf-syntax`, but `SourceFile::line_col` treats them as a single line.
> 2. `SourceFile::line_col` ([lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L86-L98)) computes `col` in **Unicode scalar values** (`chars().count() + 1`), whereas `Diagnostic::render` ([lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L230-L243)) computes `span_len` from the raw UTF-8 **byte** length `span.end - span.start` clamped to `line_text.len()`. Multi-byte UTF-8 spans therefore draw slightly wider caret underlines than their visual character count, and multi-line spans are clamped to the remainder of the starting line.

---

## Core Data Structures

`SourceId`, `Span`, `Spanned`, `LineCol`, `SourceFile`, `SourceDb`, `Severity`, `Diagnostic`, `DiagnosticBag` — [lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L7-L299):

```python
from dataclasses import dataclass, field
from enum import Enum
from typing import Generic, TypeVar

T = TypeVar("T")

@dataclass(frozen=True)
class SourceId:
    index: int  # u32 index into SourceDb.files

@dataclass(frozen=True)
class Span:
    file: SourceId
    start: int  # inclusive UTF-8 byte offset
    end: int    # exclusive UTF-8 byte offset

@dataclass
class Spanned(Generic[T]):
    node: T
    span: Span

@dataclass(frozen=True)
class LineCol:
    line: int   # 1-based line number
    col: int    # 1-based Unicode scalar (char) column

@dataclass
class SourceFile:
    id: SourceId
    name: str
    content: str
    line_starts: list[int]  # invariant: line_starts[0] == 0; strictly increasing

@dataclass
class SourceDb:
    files: list[SourceFile] = field(default_factory=list)

class Severity(Enum):
    ERROR = "error"
    WARNING = "warning"

@dataclass
class Diagnostic:
    code: str               # stable diagnostic code, e.g. "E_INVALID_UTF8"
    severity: Severity
    message: str
    span: Span
    notes: list[str] = field(default_factory=list)

@dataclass
class DiagnosticBag:
    items: list[Diagnostic] = field(default_factory=list)
```

---

## Core Algorithms

### Source Ingestion & BOM Stripping

`SourceDb::add_bytes` & `SourceDb::add_str` — [lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L130-L162):

```python
def add_bytes(db: SourceDb, name: str, raw_bytes: bytes) -> SourceId | Diagnostic:
    try:
        text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as err:
        # Insert empty placeholder so Span.dummy(id) remains renderable via db.get(id).
        placeholder_id = add_str(db, name, "")
        return Diagnostic(
            code="E_INVALID_UTF8",
            severity=Severity.ERROR,
            message=f"source file is not valid UTF-8 (invalid sequence at byte offset {err.start})",
            span=Span(file=placeholder_id, start=0, end=0),
        )
    return add_str(db, name, text)

def add_str(db: SourceDb, name: str, content: str) -> SourceId:
    # Strip optional leading UTF-8 BOM (U+FEFF) per LANGUAGE.md §2.1.
    stripped = content[1:] if content.startswith("\ufeff") else content
    file_id = SourceId(len(db.files))
    line_starts = [0]
    for idx, byte in enumerate(stripped.encode("utf-8")):
        if byte == ord("\n"):
            line_starts.append(idx + 1)
    db.files.append(SourceFile(id=file_id, name=name, content=stripped, line_starts=line_starts))
    return file_id
```

### Byte-Offset to Line/Column Resolution & Diagnostic Rendering

`SourceFile::line_col`, `SourceFile::line_text`, `Diagnostic::render` — [lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L86-L114), [lib.rs](../../../crates/bf-diagnostics/src/lib.rs#L222-L249):

```python
def line_col(file: SourceFile, offset: int) -> LineCol:
    clamped = min(offset, len(file.content.encode("utf-8")))
    # Binary search line_starts for the largest start <= clamped.
    match binary_search(file.line_starts, clamped):
        case ("Ok", idx):
            line_idx = idx
        case ("Err", insertion_idx):
            line_idx = max(0, insertion_idx - 1)
    line_start = file.line_starts[line_idx]
    # Precondition: clamped sits on a UTF-8 character boundary.
    prefix_str = slice_utf8_bytes(file.content, line_start, clamped)
    return LineCol(line=line_idx + 1, col=len(prefix_str) + 1)

def render_diagnostic(diag: Diagnostic, db: SourceDb) -> str:
    file = db.files[diag.span.file.index]
    lc = line_col(file, diag.span.start)
    out = f"{diag.severity.value}[{diag.code}]: {diag.message}\n  --> {file.name}:{lc.line}:{lc.col}\n"

    line_text = line_text_1based(file, lc.line)  # stripped of trailing \r and \n
    if line_text:
        line_num = str(lc.line)
        pad = " " * len(line_num)
        caret_offset = max(0, lc.col - 1)
        # Clamps multi-line spans to the end of the starting line; minimum 1 caret.
        raw_len = max(1, diag.span.end - diag.span.start)
        max_len = max(1, len(line_text.encode("utf-8")) - caret_offset)
        span_len = min(raw_len, max_len)
        out += f"{pad} |\n{line_num} | {line_text}\n{pad} | {' ' * caret_offset}{'^' * span_len}\n"

    for note in diag.notes:
        out += f"  = note: {note}\n"
    return out
```

---

## Diagnostic Flow & Call Stack

```mermaid
flowchart LR
    RAW["Raw Bytes or str"] -->|"add_bytes / add_str"| DB["SourceDb (UTF-8 + BOM strip + line_starts)"]
    DB -->|"SourceId"| STAGES["Compiler Stages (bf-syntax / bf-types / bf-ir / bf-codegen)"]
    STAGES -->|"error() / warning()"| BAG["DiagnosticBag (list of Diagnostic)"]
    DB -->|"get(span.file) + line_col()"| RENDER["DiagnosticBag::render_all"]
    BAG --> RENDER
    RENDER --> OUT["Formatted stderr / CLI output"]
```

```text
bf_diagnostics::DiagnosticBag::render_all(&self, db)                 [lib.rs#L292-L298]
  └─ for d in self.items:
       bf_diagnostics::Diagnostic::render(d, db)                     [lib.rs#L222-L249]
         ├─ SourceDb::get(span.file) -> &SourceFile                  [lib.rs#L168-L170]
         ├─ SourceFile::line_col(span.start) -> LineCol              [lib.rs#L86-L98]
         │    └─ line_starts.binary_search(&clamped)                 # O(log L)
         └─ SourceFile::line_text(lc.line) -> &str                   [lib.rs#L101-L114]
```
