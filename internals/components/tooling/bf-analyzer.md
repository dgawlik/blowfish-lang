# `bf-analyzer` — Persistent Source-Only IDE Analysis Worker

## Executive Brief

`bf-analyzer` ([crates/bf-analyzer/src/main.rs](../../../crates/bf-analyzer/src/main.rs)) is a lightweight, persistent JSON-lines worker process spawned by the VS Code / Antigravity extension (`vscode/src/analyzer.ts`) to provide real-time diagnostics, hover types, and member/field completion data directly from the real Blowfish compiler frontend (`bf-syntax`, `bf-stdlib`, `bf-types`).

- **Inputs:** Newline-delimited JSON arrays of in-memory `Module` snapshots on `stdin` (representing unsaved editor overlays + transitive workspace dependencies in topological order).
- **Outputs:** Newline-delimited JSON response objects on `stdout` containing UTF-16-indexed `diagnostics` (for all snapshot files) and `types` (expression/symbol spans + record fields for the root file).
- **Upstream / Downstream Boundaries:** Driven by the TypeScript LSP server (`vscode/src/server.ts` / `analyzer.ts`), which owns workspace discovery, symbol indexing, and go-to-definition. Calls `bf-diagnostics`, `bf-syntax` (lexer + parser), `bf-stdlib::load_std_modules`, and `bf-types::analyze_modules`.

> [!IMPORTANT]
> **Stateless, Source-Only Security & Reliability Invariants:**
> 1. **Zero side effects:** `bf-analyzer` performs **no filesystem reads**, **no package builds**, **no JIT**, and **no user code execution**. Every request is a complete, self-contained snapshot.
> 2. **16 MiB stack thread:** `main()` ([main.rs](../../../crates/bf-analyzer/src/main.rs#L168-L176)) spawns `serve()` on a 16 MiB stack thread to match `bf-cli` and prevent stack overflows on Windows' 1 MiB default main stack.
> 3. **Panic isolation:** Every line is handled inside `std::panic::catch_unwind` ([main.rs](../../../crates/bf-analyzer/src/main.rs#L156-L161)), ensuring malformed JSON or an ICE inside the typechecker returns `{"error": ...}` without killing the long-lived worker or poisoning subsequent snapshots.

---

## Architecture & Wire Protocol

```mermaid
sequenceDiagram
    participant LSP as "VS Code LSP Server (vscode/src/analyzer.ts)"
    participant Worker as "bf-analyzer (16 MiB thread, serve())"
    participant Compiler as "bf-syntax + bf-stdlib + bf-types"

    LSP->>Worker: "JSON-line: [{name, text, imports}, ..., root_module]\n"
    Worker->>Worker: "catch_unwind(serde_json::from_str -> analyze)"
    Worker->>Compiler: "lex + parse + qualify(imports) each module"
    alt No syntax errors
        Worker->>Compiler: "bf_stdlib::load_std_modules (deduped against snapshot)"
        Worker->>Compiler: "bf_types::analyze_modules(&inputs, &mut diags)"
    end
    Worker->>Worker: "Convert UTF-8 byte spans -> UTF-16 offsets"
    Worker-->>LSP: "JSON-line: {diagnostics: [...], types: [[start, end, name, fields], ...]}\n"
```

### Request & Response Schemas

`Module` and JSON wire format — [main.rs](../../../crates/bf-analyzer/src/main.rs#L11-L17), [L80-L150](../../../crates/bf-analyzer/src/main.rs#L80-L150):

```python
@dataclass
class Module:
    name: str                        # canonical module name (e.g. "main", "pkg_a::model", or "std::fs")
    text: str                        # full buffer text (including unsaved editor overlays)
    imports: dict[str, str]          # package-local import prefix -> canonical target module name

# Request (one JSON line):
Request = list[Module]               # dependency-ordered; modules[-1] is the focused root file

# Success Response (one JSON line):
@dataclass
class DiagnosticOut:
    file: int                        # index into request `modules` array (0 ..= root)
    start: int                       # UTF-16 code-unit offset (inclusive)
    end: int                         # UTF-16 code-unit offset (exclusive)
    severity: Literal[1, 2]          # 1 = Error, 2 = Warning
    code: str                        # e.g. "E_TYPE_MISMATCH"
    message: str
    notes: list[str]

# Compact 4-tuple per analyzed span in the root module ONLY:
TypeSpanOut = tuple[int, int, str, list[tuple[str, str]]]  # [start_utf16, end_utf16, type_name, fields]

@dataclass
class AnalysisResponse:
    diagnostics: list[DiagnosticOut]
    types: list[TypeSpanOut]

# Error Response (empty request, invalid JSON, or caught compiler panic):
@dataclass
class ErrorResponse:
    error: str
```

---

## Core Algorithms

### 1. Package-Isolated Import Qualification (`qualify`)

In multi-package workspaces, two packages may both define a local module named `model` referring to completely different files. Rather than mutating source text (which would shift editor byte spans!), `bf-analyzer` rewrites `Item::Use` AST nodes in place after parsing using each module's `imports` map.

`qualify` — [main.rs](../../../crates/bf-analyzer/src/main.rs#L19-L59):

```python
def qualify(program: Program, imports: dict[str, str]) -> None:
    if not imports:
        return
    rewritten: list[Item] = []
    for item in take(program.items):
        if not isinstance(item, Item.Use) or item.path[0].node == "std":
            rewritten.append(item)
            continue

        def rewrite_one(u: UseDecl) -> None:
            segs = [p.node for p in u.path]
            # Longest-prefix match against this module's import namespace
            for n in range(len(segs), 0, -1):
                key = "::".join(segs[:n])
                if key in imports:
                    # Preserve implicit module alias when replacing the whole path:
                    # e.g. `use a` with {"a": "left"} -> `use left as a`
                    if n == len(segs) and u.alias is None:
                        u.alias = u.path[-1].clone()
                    del u.path[:n - 1]
                    u.path[0].node = imports[key]
                    break
            rewritten.append(Item.Use(u))

        group = take(item.group)
        if not group:
            rewrite_one(item)
        else:
            # Flatten `use model::{get as read}` into individual qualified UseDecls
            for member in group:
                u = item.clone()
                u.path.append(member.name)
                u.alias = member.alias
                rewrite_one(u)

    program.items = rewritten
```

> [!NOTE]
> Because `qualify` mutates only the parsed `UseDecl` path strings and leaves every token's `Span` untouched, diagnostic and hover ranges remain 100% aligned with the user's unsaved editor buffer.

### 2. UTF-8 Byte → UTF-16 Code Unit Translation (`offsets`)

Compiler spans in `bf-diagnostics` and `bf-types` are UTF-8 byte offsets, whereas LSP / VS Code counts UTF-16 code units (for example, `🐟` occupies 4 UTF-8 bytes but 2 UTF-16 surrogate code units). `offsets` builds a zero-cost closure for ASCII files and an O(1)-lookup byte table for non-ASCII files:

`offsets` — [main.rs](../../../crates/bf-analyzer/src/main.rs#L61-L78):

```python
def offsets(text: str) -> Callable[[int], int]:
    byte_len = len(text.encode("utf-8"))
    table: list[int] = []
    if not text.isascii():
        utf16_pos = 0
        for ch in text:
            # Map every UTF-8 byte of `ch` to its starting UTF-16 code-unit offset
            table.extend([utf16_pos] * len(ch.encode("utf-8")))
            utf16_pos += len(ch.encode("utf-16-le")) // 2
        table.append(utf16_pos)  # include EOF position at index `byte_len`

    def convert(byte_offset: int) -> int:
        clamped = min(byte_offset, byte_len)
        return table[clamped] if clamped < len(table) else clamped

    return convert
```

### 3. Snapshot Analysis & `std::*` Self-Editing Deduplication (`analyze`)

```mermaid
flowchart TD
    REQ["modules: list[Module]"] --> EMPTY{"modules.is_empty()?"}
    EMPTY -->|"Yes"| ERR["Return {error: missing root module}"]
    EMPTY -->|"No"| LOOP["For each module: SourceDb.add_str -> offsets -> lex -> parse -> qualify"]
    LOOP --> SYNERR{"diags.has_errors()?"}
    SYNERR -->|"Yes"| OUT["Skip typecheck; emit syntax diagnostics + types: []"]
    SYNERR -->|"No"| STD["bf_stdlib::load_std_modules(&programs)"]
    STD --> DEDUP["Filter std modules whose name is already in snapshot"]
    DEDUP --> TC["bf_types::analyze_modules([std..., user...])"]
    TC --> FILTER["Keep types where span.file == root; diagnostics where span.file <= root"]
    FILTER --> UTF16["Map all byte spans via positions[file] -> JSON"]
```

Key behaviors in `analyze` ([main.rs](../../../crates/bf-analyzer/src/main.rs#L80-L150)):
- **Syntax-error short-circuit ([main.rs](../../../crates/bf-analyzer/src/main.rs#L97)):** If any file in the snapshot has a lex or parse error, stdlib loading and typechecking are skipped (`types` is returned as `[]`), preventing noisy cascading type errors while typing incomplete code.
- **Editing `stdlib/*.bf` directly ([main.rs](../../../crates/bf-analyzer/src/main.rs#L101-L108)):** Embedded stdlib modules returned by `bf_stdlib::load_std_modules` are filtered with `!modules.iter().any(|m| &m.name == name)` before being prepended to `inputs`. This lets developers edit `stdlib/fs.bf` or `stdlib/json.bf` in the IDE as an unsaved buffer named `"std::fs"` / `"std::json"` without duplicate-module collisions against the compiler's embedded copy.
- **Diagnostic filtering ([main.rs](../../../crates/bf-analyzer/src/main.rs#L131-L147)):** Diagnostics with `file > root` (which belong to auto-loaded `std::*` files appended to `SourceDb` after the snapshot modules) are excluded; all snapshot diagnostics (`0..=root`) are returned with their `file` index so the extension can surface transitive errors.
- **Root-only type extraction ([main.rs](../../../crates/bf-analyzer/src/main.rs#L118-L129)):** `bf_types::analyze_modules` returns typed AST/expression spans across the whole graph, but `bf-analyzer` emits `types` entries strictly for `t.span.file.0 == root` to keep per-keystroke JSON payloads small. Each entry carries `[start, end, type_name, fields]`, where `fields` powers dot-completion on records/interfaces in the VS Code extension (while workspace-wide symbol lookup and go-to-definition are handled in `vscode/src/indexer.ts` and `vscode/src/features.ts`).

---

## Call-Stack: Editor Keystroke → Diagnostics & Hover Types

```text
bf_analyzer::main -> 16 MiB thread -> serve()                  [crates/bf-analyzer/src/main.rs#L152-L176]
  └─ std::panic::catch_unwind                                  [crates/bf-analyzer/src/main.rs#L156-L161]
       ├─ serde_json::from_str::<Vec<Module>>(&line)
       └─ analyze(modules)                                     [crates/bf-analyzer/src/main.rs#L80-L150]
            ├─ (for each m) SourceDb::add_str + offsets(&m.text) [crates/bf-analyzer/src/main.rs#L61-L94]
            ├─ (for each m) bf_syntax::lexer::lex + parser::parse
            ├─ (for each m) qualify(&mut ast, &m.imports)      [crates/bf-analyzer/src/main.rs#L19-L59]
            ├─ (if !diags.has_errors())
            │    ├─ bf_stdlib::load_std_modules(&user_refs, &mut db, &mut diags)
            │    └─ bf_types::analyze_modules(&inputs, &mut diags) [crates/bf-analyzer/src/main.rs#L118]
            └─ map spans via positions[file] -> json!({"diagnostics", "types"})
  └─ serde_json::to_writer(&mut stdout, &reply) + "\n" + flush [crates/bf-analyzer/src/main.rs#L162-L164]
```
