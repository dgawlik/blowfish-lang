# Blowfish VS Code / Antigravity Extension & Language Server

> **Scope:** [extension.ts](../../../vscode/src/extension.ts) (55 lines), [server.ts](../../../vscode/src/server.ts) (91 lines), [analyzer.ts](../../../vscode/src/analyzer.ts) (347 lines), [indexer.ts](../../../vscode/src/indexer.ts) (466 lines), [features.ts](../../../vscode/src/features.ts) (511 lines), [workspace.ts](../../../vscode/src/workspace.ts) (401 lines)

---

## Executive Brief

The Blowfish editor extension (`vscode/src/`) implements a **dual-engine Language Server Protocol (LSP) architecture** designed to balance instant responsiveness and untrusted-workspace safety with full Hindley-Milner type accuracy:

1. **Fast Lexical / Structural Engine (Node.js LSP Server):** `indexer.ts`, `workspace.ts`, and `features.ts` run entirely in-process inside `dist/server.js`. They provide zero-latency go-to-definition, doc-comment hover, module/bundle/archive resolution, UFCS/interface method completion, and a backwards expression type evaluator — functioning even when the workspace is **untrusted** or the compiler worker is slow/unavailable.
2. **Compiler-Backed Semantic Engine (`analyzer.ts` ↔ `bf-analyzer`):** A persistent native Rust worker process (`bf-analyzer`) receives JSON-lines module snapshots over `stdin` and replies with exact compiler diagnostics and Hindley-Milner inferred expression types (`Site[]`) indexed by **UTF-16 offsets**.

**Critical Architectural Invariants:**
- **Workspace Trust Sandbox:** In untrusted workspaces (`trusted === false`), the server spawns no `bf-analyzer` process, performs zero disk reads outside bundled `stdlib/`, ignores `bundle.json` / `bundle.lock` / `.bfz` archives, and restricts navigation to open editor buffers + `std::*`.
- **Read-Only In-Memory `.bfz` Archives:** Dependency `.bfz` zip archives are verified by SHA-256 and unzipped strictly in memory (≤ 128 MiB compressed and ≤ 128 MiB decompressed, path-traversal filtered) under virtual `blowfish:/<sha256>/...` URIs served back to VS Code via a custom `TextDocumentContentProvider`. Nothing is ever extracted to disk or executed.
- **Non-Blocking Autocomplete:** Interactive `bf-analyzer` queries jump to the front of the worker queue, apply dangling-dot recovery on a private non-publishing snapshot, and time out after **80 ms** so a slow compiler never freezes typing.

```mermaid
flowchart LR
    VSCode["VS Code / Antigravity Client (extension.ts)"]
    Server["LSP Server (server.ts)"]
    Workspace["Workspace & .bfz Virtual FS (workspace.ts)"]
    Indexer["Fault-Tolerant Lexer/Indexer (indexer.ts)"]
    Features["Hover / Def / Completion (features.ts)"]
    Analyzer["Queue, Snapshot & Recovery (analyzer.ts)"]
    Worker["bf-analyzer Native Worker (JSON-lines stdio)"]

    VSCode <-->|"LSP over IPC + blowfish/source"| Server
    Server --> Workspace
    Workspace --> Indexer
    Server --> Features
    Features --> Workspace
    Server --> Analyzer
    Analyzer -->|"Snapshot(modules[])"| Worker
    Worker -->|"Reply(types: Site[], diagnostics[])"| Analyzer
    Analyzer -->|"publishDiagnostics"| VSCode
    Analyzer -->|"Site[] (80ms cap)"| Features
```

---

## 1. Client Activation & LSP Wiring (`extension.ts`, `server.ts`)

### 1.1 Extension Host Client ([extension.ts](../../../vscode/src/extension.ts#L1-L55))

`activate(context)` performs four setup steps before starting `LanguageClient`:
1. **File System Watcher:** Watches `**/{*.bf,*.bfz,bundle.json,bundle.lock}` and forwards events via LSP `synchronize.fileEvents`.
2. **IPC Server Transport:** Spawns `dist/server.js` via `TransportKind.ipc`, passing `initializationOptions` (`trusted`, `diagnostics`, `diagnosticDelay` default `160`, `packages`).
3. **Dynamic Trust & Config Propagation:** Subscribes to `vscode.workspace.onDidGrantWorkspaceTrust` and `vscode.workspace.onDidChangeConfiguration` (filtered to `"blowfish"`), pushing updated settings via `workspace/didChangeConfiguration`.
4. **Virtual Archive Document Provider:** Registers a `TextDocumentContentProvider` for URI scheme `"blowfish"` that fetches read-only `.bfz` source text from the server via custom request `blowfish/source`.

### 1.2 LSP Server Lifecycle & Cancellation Guards ([server.ts](../../../vscode/src/server.ts#L1-L91))

The server advertises `TextDocumentSyncKind.Incremental`, `completionProvider` (`triggerCharacters: [".", ":"]`), `definitionProvider`, and `hoverProvider`.

- **Trusted-default safety:** `new Workspace(false)` starts **untrusted** until `onInitialize` explicitly receives `initializationOptions?.trusted === true` ([server.ts](../../../vscode/src/server.ts#L13), [server.ts](../../../vscode/src/server.ts#L22-L23)).
- **Stale-await protection (`onCompletion` & `onHover`, [server.ts](../../../vscode/src/server.ts#L61-L86)):** Both handlers snapshot `const file = workspace.begin(doc)`, `await analyzer.sites(file, ...)`, and then verify `!token.isCancellationRequested && documents.get(doc.uri) && workspace.begin(doc) === file`. If the user edited or closed the document while waiting on `bf-analyzer`, the stale result is discarded.
- **Zero-latency Definition (`onDefinition`, [server.ts](../../../vscode/src/server.ts#L87-L89)):** Runs synchronously on `Features` without awaiting `bf-analyzer`.

---

## 2. Persistent `bf-analyzer` Worker & Snapshot Pipeline (`analyzer.ts`)

### 2.1 Wire Protocol & Module Graph Snapshot

```python
# Wire types exchanged with bf-analyzer — vscode/src/analyzer.ts#L8-L20
@dataclass
class Module:
    name: str                    # "std::<stem>" for stdlib, "editor_<N>" for user/dep files
    text: str                    # UTF-8 text (may be private dot-recovered snapshot for root)
    imports: dict[str, str]      # Module prefix (e.g. "foo::bar") -> synthetic module name

@dataclass
class Issue:
    file: int                    # Index into Snapshot.files (root is always last)
    start: int                   # UTF-16 code unit offset in Snapshot.files[file]
    end: int                     # UTF-16 code unit offset in Snapshot.files[file]
    code: str
    severity: Literal[1, 2]
    message: str
    notes: list[str]

# Compact tuple: [start_utf16, end_utf16, inferred_type, [(field_name, field_type), ...]]
Site = tuple[int, int, str, list[tuple[str, str]]]
```

**Snapshot Construction (`snapshot`, [analyzer.ts](../../../vscode/src/analyzer.ts#L24-L64)):**
- Performs a post-order DFS over `file.imports`, skipping `std::*` (which `bf-analyzer` loads internally).
- **Module-prefix-only invariant:** Resolves only the module prefix up to the `.bf` file boundary (`binding.module.endsWith(".bf")`), deliberately **not** resolving leaf exported symbols. Resolving leaf symbols in TypeScript would silently drop misspelled or private imports before the Rust compiler could report diagnostics on them.
- Post-order insertion guarantees `s.files.at(-1)` is always `root`. `via[i]` records the token index of the `use` import in `root` through which dependency `i` was reached.

**Diagnostic Remapping (`diagnostics`, [analyzer.ts](../../../vscode/src/analyzer.ts#L66-L105)):**
1. Converts UTF-16 `d.start`/`d.end` via `file.doc.positionAt(...)`.
2. Joins `d.message` and `d.notes` with `\n` and rewrites synthetic module names (`/\beditor_\d+\b/g`) back to clean file basenames.
3. **Cross-file error anchoring:** When `file !== root` (an error inside an imported dependency), the primary diagnostic squiggle is placed on the root file's `use` statement (`root.tokens[s.via[d.file]]`), the message is prefixed with `<basename> (<line>): `, and the actual error location in the dependency is attached via LSP `relatedInformation`.

### 2.2 Single-In-Flight Worker Process (`Worker`, [analyzer.ts](../../../vscode/src/analyzer.ts#L109-L161))

`Worker` spawns `bf-analyzer` (or `bf-analyzer.exe` on Windows) from `__dirname` with `windowsHide: true`.

> [!IMPORTANT]
> **Single-Request Concurrency Invariant:** Only one JSON-line request is ever in flight (`this.pending`), guarded by a **10,000 ms** timeout. All event listeners (`stdout` line, `error`, `exit`) check `if (this.child !== child) return;`. On crash, JSON parse error, or timeout, `stop()` kills the child and clears `this.child` — ensuring a dying process can never fulfill a request issued to its replacement.

### 2.3 Epoch Debouncing, Selective Dirtying & Dangling-Dot Recovery (`Analyzer`, [analyzer.ts](../../../vscode/src/analyzer.ts#L169-L347))

- **Activation gate (`active`, [analyzer.ts](../../../vscode/src/analyzer.ts#L192-L199)):** Analysis runs only when `enabled && ws.trusted && !file.path.startsWith(stdlib + sep) && !file.doc.uri.startsWith("blowfish:")`. Inactive open files receive an empty diagnostic clear (`[]`).
- **Epoch invalidation & selective dependency dirtying (`changed`, [analyzer.ts](../../../vscode/src/analyzer.ts#L216-L256)):**
  - Increments `this.epoch`, clears pending debounce timer, aborts queued jobs, and clears `lastQuery`.
  - Tracks `dependencies: Map<Source, Set<string>>` (URIs of imported files from the last published snapshot). When `uri` changes, only open files matching `file.doc.uri === uri`, `deps.has(uri)`, missing a dep entry, or holding unresolved non-`std` imports (`!deps.size`) are evicted from `cache` and added to `dirty`.
  - Schedules `pump()` after `diagnosticDelay` (clamped to `[0, 2000]` ms).

```python
# Analyzer::sites — Dangling-dot recovery & 80ms interactive cap (vscode/src/analyzer.ts#L297-L346)
async def sites(self, file: Source, pos: Position | None = None) -> list[Site]:
    if not self.active(file):
        return []
    text = file.text

    if pos is not None:
        off = file.doc.offsetAt(pos)
        i = file.before(off)
        word = file.tokens[i] if i >= 0 else None
        if word and starts_with_id_start(word.text) and off <= word.end:
            i -= 1
        dot = file.tokens[i] if i >= 0 else None
        if not dot or dot.text not in (".", "?."):
            return self.cache.get(file, [])
        end = dot.end if word is dot else word.end

        if file.word(i + 2) == "(":
            # Already a complete call expression like `x.foo(`; reuse cache if present.
            if file in self.cache:
                return self.cache[file]
        else:
            # Blank out dangling `.ident` with equal-length spaces to preserve ALL prior UTF-16 offsets!
            text = text[:dot.start] + (" " * (end - dot.start)) + text[end:]

        # If editing at EOF, synthetically close any unclosed `{`, `(`, `[` so parser recovers body.
        if not text[end:].strip():
            for j in range(i, -1, -1):
                tok = file.tokens[j]
                if tok.pair is None and tok.text in ("{", "(", "["):
                    text += {"{": "}", "(": ")", "[": "]"}[tok.text]
    elif file in self.cache:
        return self.cache[file]

    if self.lastQuery and self.lastQuery.file is file and self.lastQuery.text == text:
        return self.lastQuery.sites

    # Preempt background publishes (queue.unshift), never publish errors from speculative text,
    # and cap latency at 80 ms before falling back to cached sites.
    return await self.run_priority_query(file, text, publish=False, timeout_ms=80)
```

---

## 3. Fault-Tolerant Lexical Indexer (`indexer.ts`)

[indexer.ts](../../../vscode/src/indexer.ts#L1-L466) parses any Blowfish document — including incomplete, syntactically broken files mid-edit — into UTF-16-indexed tokens, paired delimiters, comments, and structured `Binding` tables.

```python
# Core lexical & symbol data structures — vscode/src/indexer.ts#L5-L39
@dataclass
class Token:
    text: str
    start: int            # UTF-16 code unit offset
    end: int              # UTF-16 code unit offset
    line: int             # 0-based line number
    docs: str             # Attached preceding comment block
    scope: int            # Token index of enclosing '{', or -1 at module top-level
    pair: int | None = None  # Matching opener/closer token index (None if unclosed at EOF)

@dataclass
class Binding:
    name: str
    at: int               # Declaration token index (-1 for synthetic/module bindings)
    kind: CompletionItemKind
    signature: str
    docs: str
    file: Source
    pub: bool = False
    opaque: bool = False
    owner: str | None = None     # Nominal type or interface owning this method
    iface: str | None = None     # Interface name for `impl Iface for Type` methods
    static: bool = False         # True if method has no `self` / `mut self` parameter
    type: str | None = None      # Explicit annotation or alias RHS
    params: list[str] | None = None  # Generic type parameter names
    expr: int | None = None      # Last token index of initializer / return expr / iterable
    from_tok: int | None = None  # Local visibility start token index
    until_tok: int | None = None # Local visibility end token index
    module: str | None = None    # Target path or directory for module bindings
    fields: list[Binding] | None = None  # Record fields
    element: bool = False        # True for `for x in iter` loop bindings (unwraps element type)
    receiver: str | None = None  # First parameter type of top-level fn (enables UFCS completion)
```

### Key Scanning & Indexing Algorithms

1. **Nested Block Comments, Doc Comments & String Interpolation (`scan`, [indexer.ts](../../../vscode/src/indexer.ts#L96-L202)):**
   - Block comments `/* ... */` track nesting depth (`depth++`/`depth--`).
   - `//!` lines accumulate into `this.moduleDocs`. Standalone preceding comments (`//` or `///` or `/* */`) accumulate into `docs` and attach to the next token only when `line <= last + 1` (blank lines break doc attachment).
   - **String interpolation state machine:** Maintains `strings: number[]` storing the token index of each active `{` inside an interpolated string `"..."` (excluding raw/byte `b"..."` and char `'...'`). When `w === "}"` matches `strings.at(-1) === scope`, `scan` pops `strings` and resumes scanning the remainder of the string literal!
   - **Resilient bracket pairing:** On a closing delimiter `)`, `]`, `}`, searches backward on `stack` for the nearest matching opener, unwinding any unclosed inner brackets. Unclosed delimiters at EOF keep `pair === undefined`, so `end(i)` returns `tokens.length` — preventing an unfinished function body from erasing local variable scopes.
2. **ASI-Aware Statement Boundary (`lineEnd`, [indexer.ts](../../../vscode/src/indexer.ts#L219-L237)):** Stops at `;`, `}`, `,`, `stop`, or a newline **unless** the new line begins with `.`, `?.`, `::` or the previous line ended with `=`, `->`, `::`, `.`, `?.`, skipping over matched balanced delimiters in $O(1)$ via `this.next(j)`.
3. **Single-Pass Structural Extraction (`index`, [indexer.ts](../../../vscode/src/indexer.ts#L275-L465)):**
   - Recognizes `effect<...>` generic effect annotations preceding `fn` when computing `start` for signatures and attached docs.
   - Tracks `owners: Map<braceToken, { name, iface?, pub }>` for `interface { ... }` and `impl [T] Iface for Type { ... }` blocks, classifying contained `fn` declarations as `Kind.Method` (with `static = !hasSelfParam`).
   - Recognizes associated methods (`fn Type.method(...)`), UFCS receivers (first parameter type of top-level functions), `let [mut] x [: T] = expr`, `for x in iter { ... }` (`element = true`), and `#Tag(a, b) =>` match-arm bindings.

---

## 4. Workspace, Bundle, `.bfz` Archives & Trust Sandbox (`workspace.ts`)

[workspace.ts](../../../vscode/src/workspace.ts#L1-L401) manages open documents, bounded disk caching, `bundle.json` / `bundle.lock` / local registry resolution, in-memory `.bfz` archive inspection, and module export graphs.

### 4.1 Trust & Cache Invariants

- **Restricted (Untrusted) Mode:** When `this.trusted === false`:
  - `read(p)` and `file(p)` reject every disk path outside `stdlib + path.sep` ([workspace.ts](../../../vscode/src/workspace.ts#L84-L105)).
  - `project(file)` skips walking up directories for `bundle.json` ([workspace.ts](../../../vscode/src/workspace.ts#L132-L152)).
  - `roots(file)` exposes **only** `std` ([workspace.ts](../../../vscode/src/workspace.ts#L306-L315)).
- **Bounded File Cache & Out-of-Workspace Invalidation:** `cache` holds at most **256** `Source` objects keyed by case-normalized path (lowercase on `win32`) and validated via `mtimeMs:size` (or virtual URI). `begin(doc)` ([workspace.ts](../../../vscode/src/workspace.ts#L79-L83)) calls `invalidate()` before every interactive request because dependencies outside the VS Code workspace folder do not emit file-watcher events.
- **Builtins & Prelude:** `builtins` ([workspace.ts](../../../vscode/src/workspace.ts#L393-L397)) aggregates globals from bundled `stdlib/{prelude,collections,mem,ffi}.bf`; `members()` hides `std::prelude` from `std::` autocomplete ([workspace.ts](../../../vscode/src/workspace.ts#L355-L360)).

### 4.2 Safe In-Memory `.bfz` Extraction & Dependency Resolution

```python
# Workspace::archive — Safe in-memory .bfz loader (vscode/src/workspace.ts#L167-L194)
MAX_BUNDLE_BYTES = 128 * 1024 * 1024  # 128 MiB compressed AND 128 MiB total decompressed

def load_archive(self, archive_path: str, expected_sha256: str | None) -> str | None:
    stat = os.stat(archive_path)
    if not stat.is_file() or stat.size > MAX_BUNDLE_BYTES:
        return None
    cache_id = f"{archive_path}:{stat.mtime_ms}:{stat.size}:{expected_sha256}"
    if cache_id in self.archives:
        return self.archives[cache_id]

    data = read_bytes(archive_path)
    digest = sha256_hex(data)
    if expected_sha256 and expected_sha256.lower() != digest:
        return None  # Reject digest mismatch

    root_uri = f"blowfish:/{digest}"
    remaining = MAX_BUNDLE_BYTES

    def filter_entry(entry) -> bool:
        if entry.name != "bundle.json" and not entry.name.endswith(".bf"):
            return False
        # Block zip-slip / absolute / Windows drive traversal segments.
        if any((not seg or seg in (".", "..") or "\\" in seg or ":" in seg)
               for seg in entry.name.split("/")):
            return False
        nonlocal remaining
        remaining -= entry.original_size
        if remaining < 0:
            raise ValueError("Oversized bundle")  # Zip-bomb guard
        return True

    for name, raw_bytes in unzip_sync(data, filter=filter_entry).items():
        self.virtual[f"{root_uri}/{name}"] = raw_bytes.decode("utf-8")
    self.archives[cache_id] = root_uri
    return root_uri
```

**Dependency Resolution Precedence (`dependency`, [workspace.ts](../../../vscode/src/workspace.ts#L195-L264)):**
1. **`blowfish.packages` VS Code setting override** (`this.packages[name]`, skips SHA-256 check).
2. **`source.path`** or **`source.zip`** in `bundle.json`.
3. **`source.registry` + `bundle.lock` pin:** Looks up `lock.root.dependencies[alias]` or `lock.dev_imports[alias]` in `lock.bundles` / `lock.dev_bundles` for pinned `url` and `sha256`.
4. **Unlocked local registry fallback:** Resolves registry path from `manifest.registries` or `~/.blowfish/config.json` (ignoring `http://` / `https://` — the extension never makes network calls). Reads `<registry>/<scope>/<pkg>.json`, filters out `yanked` versions, converts bare semver requirements to Cargo-style caret ranges (`1.2.3` -> `^1.2.3`, commas -> spaces), and selects `semver.maxSatisfying`.
5. **Confinement & Manifest Integrity:** Dependencies inside a `blowfish:/` archive cannot escape via relative paths (only absolute `blowfish.packages` overrides allowed). Loaded directory/archive manifests must match `m.name === name` if `m.name` is present. Unavailable dependencies still register a placeholder module binding with an explanatory hover hint pointing users to `blowfish.packages` ([workspace.ts](../../../vscode/src/workspace.ts#L341-L348)).

**Re-export Cycle Guard (`members`, [workspace.ts](../../../vscode/src/workspace.ts#L355-L379)):** Resolves `pub use` re-exports transitively while guarding against cycles or deep chains via `this.resolving.has(file) || this.resolving.size > 48`.

---

## 5. Hover, Definition & Completion Engine (`features.ts`)

[features.ts](../../../vscode/src/features.ts#L1-L511) merges `bf-analyzer` type sites with backwards lexical expression evaluation to serve `hover`, `definition`, and `complete`.

### 5.1 Compiler Site Merging & Backwards Type Evaluation

- **Innermost-site preference (`constructor`, [features.ts](../../../vscode/src/features.ts#L72-L82)):** Indexes `Site[]` by end UTF-16 offset (`site[1]`). When multiple expressions share an ending token (e.g., `foo(bar)` and `bar`), keeps the site with the **largest** start offset (`site[0] >= previous[0]`) — i.e., the innermost receiver expression.
- **Backwards evaluator (`expression` & `evaluate`, [features.ts](../../../vscode/src/features.ts#L139-L236)):**
  - Memoized per `(file, tokenIndex)` with a `depth > 32` recursion cap; inserts `undefined` into `cache` before recursing to break self-referential cycles.
  - Handles `?` (extracts `T` from `#Ok(T) | ...` or strips trailing `?`), calls `f[Args](...)` (specializes generic `params` via regex token substitution), indexing `x[i]` (`Str` -> `Char`, `Bytes` -> `u8`, else last type arg), struct/record literals (`Upper { ... }`, `= { ... }`), literals, member chains (`.`, `?.`, `::`), and local/global scope lookups.
  - Overlays `this.inferred(item, i)` from `bf-analyzer` sites when available, synthesizing `Kind.Field` bindings from inferred structural record fields.

### 5.2 Member Resolution Order (`members`, [features.ts](../../../vscode/src/features.ts#L237-L353))

For a receiver binding `b` in `context`, `members()` collects and deduplicates (`unique`) candidates across six layers:

1. **Module namespaces:** Delegates directly to `ws.members(b)`.
2. **Direct/structural record fields:** `b.fields` (from literal, parameter annotation, or compiler-inferred `Site`).
3. **Nominal type fields & `alias` unwrapping:** Includes `decl.fields` unless `decl.opaque && decl.file !== context`; follows `alias` targets transitively with specialized generic arguments.
4. **Inherent & Trait Methods:** Scans `decl.file`, `context`, and files of in-scope interfaces (`Kind.Interface`) for methods matching `owner` and static/instance mode, enforcing `pub` visibility and in-scope interface visibility. Inherits doc comments from the interface declaration when the `impl` method has no docs.
5. **Default Interface Methods:** Checks `source.implementations` (`impl Iface for Type`) and includes methods declared on the interface itself so default-implemented methods appear in autocomplete even when not overridden in the `impl` block.
6. **UFCS Functions & Universal `Any::to_str`:** For instance access (`!staticAccess`), promotes any in-scope top-level function whose first parameter (`fn.receiver`) matches the receiver type to `Kind.Method`, plus `Any::to_str` from `std::prelude`.

### 5.3 Completion Modes & Opaque Privacy (`complete`, `docs`, [features.ts](../../../vscode/src/features.ts#L415-L510))

- **Suppression:** Returns `[]` immediately when the cursor lies inside a comment or string/char literal.
- **Three dispatch modes:**
  1. **Import path (`inImport(i)`):** Walks backwards to `use` (aborting on statement keywords or non-continuation newlines) and completes root modules or nested submodules/exports via `ws.resolve` / `ws.members`.
  2. **Member / Namespace access (`.`, `?.`, `::`):** Evaluates receiver backwards (`expression(f, i - 1, 0)`) and returns `members(receiver, f)`.
  3. **General scope:** Visible locals (sorted first with `sortText: "0" + name`), globals/imports/builtins, and Blowfish keywords (`sortText: "1" + name`).
- **Opaque type hiding (`docs`, `complete`):** When displaying an `opaque type` from another file (`b.opaque && b.file !== this.file`), strips everything from `=` onward (`b.signature.split("=")[0].trim()`) so its internal representation stays encapsulated.

---

## 6. Representative Call-Stack: Dot-Completion with Speculative `bf-analyzer` Recovery

```text
VS Code Editor: user types `req.` at EOF
  └─ LanguageClient (IPC) -> server.ts: connection.onCompletion      [server.ts#L61-L73]
       ├─ workspace.begin(doc) -> invalidate() + open.get(key)       [workspace.ts#L79-L83]
       ├─ analyzer.sites(file, pos)                                  [analyzer.ts#L297-L346]
       │    ├─ Detect dangling `.` -> blank with spaces + close EOF braces
       │    ├─ queue.unshift({ file, text, publish: false }) [80ms cap]
       │    └─ Analyzer::pump()                                      [analyzer.ts#L257-L294]
       │         ├─ snapshot(ws, file, text) [module-prefix DFS]     [analyzer.ts#L24-L64]
       │         └─ Worker::run(modules) -> stdin JSON-line          [analyzer.ts#L145-L160]
       │              └─ bf-analyzer (Rust) -> stdout Reply{types}
       ├─ Verify !cancelled && workspace.begin(doc) === file         [server.ts#L66-L71]
       └─ new Features(workspace, file, sites).complete(pos)         [features.ts#L459-L510]
            ├─ expression(file, dotIndex - 1, 0)                     [features.ts#L139-L168]
            │    ├─ evaluate() -> lookup("req")
            │    └─ inferred() -> overlay bf-analyzer Site
            └─ members(receiver, file)                               [features.ts#L237-L353]
                 └─ fields + inherent/trait methods + UFCS + Any::to_str
```
