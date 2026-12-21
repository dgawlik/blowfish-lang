# Flow 08: IDE & Language Server Analysis Flow (Keystroke → Squiggles, Hover, Definition & Completions)

## Executive Brief

Blowfish's editor integration (`vscode/src/` + `crates/bf-analyzer/`) combines a **zero-latency in-process lexical/structural engine** (TypeScript LSP server) with a **persistent, source-only native compiler worker** (`bf-analyzer`) speaking newline-delimited JSON over `stdin`/`stdout`.

- **Dual-Engine Design:** Every keystroke updates an in-memory fault-tolerant lexical index (`indexer.ts`) immediately — powering synchronous Go-to-Definition, comment/doc hover, and untrusted-workspace navigation — while a debounced background queue (`analyzer.ts`) feeds full dependency-ordered snapshots to `bf-analyzer`, which runs the real `bf-syntax`, `bf-stdlib`, and `bf-types::analyze_modules` passes to produce exact diagnostics and Hindley-Milner inferred expression types (`Site[]`).
- **Interactive Responsiveness & Speculative Recovery:** Dot-completions (`req.`) jump to the front of the worker queue, blank out the dangling `.ident` with equal-length spaces (preserving every prior UTF-16 offset!), close unclosed EOF delimiters on a private non-publishing snapshot, and cap wait time at **80 ms** before falling back seamlessly to cached sites + the lexical backwards evaluator.
- **Security Sandbox:** Untrusted workspaces spawn no `bf-analyzer` process, perform zero disk reads outside bundled `stdlib/`, and ignore `bundle.json`/`bundle.lock`/`.bfz`. Trusted workspaces inspect `.bfz` archives strictly in memory under read-only `blowfish:/<sha256>/...` virtual URIs served back to VS Code via custom request `blowfish/source`.
- **Component Deep Dives:** [extension-and-lsp.md](../components/vscode/extension-and-lsp.md), [bf-analyzer.md](../components/tooling/bf-analyzer.md), [bf-stdlib.md](../components/frontend/bf-stdlib.md), [typechecker-core.md](../components/types/typechecker-core.md).

---

## Cross-Process Architecture

```mermaid
flowchart LR
    subgraph EXT["VS Code / Antigravity Extension Host"]
        Client["extension.ts: LanguageClient + blowfish:// Provider"]
        Watcher["FileSystemWatcher (**/{*.bf,*.bfz,bundle.json,bundle.lock})"]
    end

    subgraph LSP["Node.js LSP Server (dist/server.js)"]
        Srv["server.ts: LSP Handlers & Cancellation Guards"]
        WS["workspace.ts: Bundles, .bfz Virtual FS, Trust Sandbox"]
        Idx["indexer.ts: Fault-Tolerant Scanner & Binding Table"]
        Feat["features.ts: Backwards Evaluator & 6-Layer Members"]
        Ana["analyzer.ts: Epoch Debounce, Snapshot DFS & Worker Queue"]
    end

    subgraph RUST["Persistent Native Worker (bf-analyzer, 16 MiB stack)"]
        Serve["main.rs: serve() + catch_unwind"]
        Front["bf-syntax + qualify() + bf-stdlib dedup"]
        TC["bf_types::analyze_modules -> EditorType[]"]
        UTF16["offsets(): UTF-8 byte -> UTF-16 code units"]
    end

    Client <-->|"LSP over IPC + blowfish/source"| Srv
    Watcher -->|"workspace/didChangeWatchedFiles"| Srv
    Srv --> WS
    WS --> Idx
    Srv --> Feat
    Feat --> WS
    Srv --> Ana
    Ana -->|"stdin JSON-line: Module[]"| Serve
    Serve --> Front --> TC --> UTF16
    UTF16 -->|"stdout JSON-line: {diagnostics, types}"| Ana
    Ana -->|"textDocument/publishDiagnostics"| Client
    Ana -->|"Site[] (80ms cap)"| Feat
```

---

## End-to-End Sequences

### Sequence 1: Keystroke → Background Squiggles & Cached Types

```mermaid
sequenceDiagram
    participant Ed as "Editor Buffer (VS Code)"
    participant Ext as "extension.ts (LanguageClient)"
    participant Srv as "server.ts"
    participant WS as "workspace.ts + indexer.ts"
    participant Ana as "analyzer.ts (Analyzer + Worker)"
    participant Rust as "bf-analyzer (main.rs)"

    Ed->>Ext: "User edits src/main.bf (incremental change)"
    Ext->>Srv: "textDocument/didChange (IPC)"
    Srv->>WS: "workspace.change(doc) -> new Source(doc) [scan + index]"
    Srv->>Ana: "analyzer.changed(doc.uri)"
    Note over Ana: "epoch++, clear timer, abort queued jobs, selectively dirty open files depending on uri"
    Ana->>Ana: "setTimeout(diagnosticDelay=160ms) -> enqueue publish jobs -> pump()"
    Ana->>WS: "snapshot(ws, file, file.text) [module-prefix post-order DFS]"
    Ana->>Rust: "stdin JSON-line: [{name, text, imports}, ..., root]\n"
    Rust->>Rust: "catch_unwind -> lex + parse + qualify(imports) + bf-stdlib dedup + bf_types::analyze_modules"
    Rust->>Rust: "offsets(): UTF-8 bytes -> UTF-16 code units; keep types where file == root"
    Rust-->>Ana: "stdout JSON-line: {diagnostics: [...], types: [...]}\n"
    Ana->>Ana: "Verify epoch === this.epoch; update dependencies & cache[file]"
    Ana->>Srv: "diagnostics(snapshot, issues) [anchor dep errors on root `use` + relatedInformation]"
    Srv-->>Ext: "textDocument/publishDiagnostics"
    Ext-->>Ed: "Render squiggles & quick hover cache ready"
```

### Sequence 2: Dot-Completion (`req.`), Hover & Go-to-Definition (`.bfz` Virtual Doc)

```mermaid
sequenceDiagram
    participant Ed as "Editor (VS Code)"
    participant Ext as "extension.ts"
    participant Srv as "server.ts"
    participant WS as "workspace.ts"
    participant Ana as "analyzer.ts"
    participant Rust as "bf-analyzer"
    participant Feat as "features.ts"

    Note over Ed,Feat: "Case A: Interactive Dot-Completion (`req.` at EOF)"
    Ed->>Srv: "textDocument/completion (trigger '.')"
    Srv->>WS: "file = workspace.begin(doc) [invalidate + get open Source]"
    Srv->>Ana: "analyzer.sites(file, pos)"
    Ana->>Ana: "Blank `.ident` with spaces + close unclosed EOF braces -> queue.unshift (publish=false, 80ms cap)"
    Ana->>Rust: "stdin JSON-line: private recovered Module[] snapshot"
    Rust-->>Ana: "stdout JSON-line: {diagnostics: [], types: [[s, e, ty, fields], ...]}"
    Ana-->>Srv: "Site[] (or cache fallback on 80ms timeout)"
    Srv->>Srv: "Guard: !cancelled && doc open && workspace.begin(doc) === file"
    Srv->>Feat: "new Features(ws, file, sites).complete(pos)"
    Feat->>Feat: "expression(dot - 1) [backwards eval + innermost Site] -> 6-layer members()"
    Feat-->>Ed: "CompletionItem[] (fields, methods, default iface methods, UFCS, Any::to_str)"

    Note over Ed,Feat: "Case B: Go-to-Definition into a `.bfz` dependency"
    Ed->>Srv: "textDocument/definition (synchronous, zero worker wait)"
    Srv->>Feat: "new Features(ws, workspace.begin(doc)).definition(pos)"
    Feat->>WS: "Resolve dependency -> archive(.bfz, sha256) -> in-memory unzip -> blowfish:/<sha256>/src/lib.bf"
    Feat-->>Ed: "Location { uri: 'blowfish:/<sha256>/src/lib.bf', range }"
    Ed->>Ext: "Open virtual URI scheme 'blowfish'"
    Ext->>Srv: "Custom request: blowfish/source { uri }"
    Srv->>WS: "workspace.virtual.get(uri)"
    Srv-->>Ext: "Read-only .bf source text"
```

---

## Cross-Process Wire Payloads

### 1. Extension Initialization (`extension.ts` → `server.ts`)

`activate()` ([extension.ts](../../vscode/src/extension.ts#L5-L51)) passes `initializationOptions` on startup and re-pushes the same object via `workspace/didChangeConfiguration` whenever `onDidGrantWorkspaceTrust` or `blowfish.*` settings change:

```json
{
  "trusted": true,
  "diagnostics": true,
  "diagnosticDelay": 160,
  "packages": {
    "acme/http-client": "../http-client"
  }
}
```

Virtual `.bfz` document fetches use the custom LSP request ([extension.ts](../../vscode/src/extension.ts#L45-L49), [server.ts](../../vscode/src/server.ts#L52-L55)):
- Request `blowfish/source`: `{"uri": "blowfish:/9f86d081.../src/lib.bf"}`
- Response: raw UTF-8 source text string from `workspace.virtual.get(uri) ?? ""`.

### 2. Persistent `bf-analyzer` JSON-Lines Protocol (`analyzer.ts` ↔ `crates/bf-analyzer/src/main.rs`)

**Request (one line on `stdin` — dependency-ordered `Module[]`, root file ALWAYS last):**

```json
[
  {
    "name": "editor_1",
    "text": "pub fn get() -> Int { 42 }",
    "imports": {}
  },
  {
    "name": "editor_0",
    "text": "use util\nfn main() { let x = util.get()\n x   }",
    "imports": { "util": "editor_1" }
  }
]
```

**Success Response (one line on `stdout` — UTF-16 code unit offsets):**

```json
{
  "diagnostics": [
    {
      "file": 1,
      "start": 25,
      "end": 35,
      "severity": 1,
      "code": "E_TYPE_MISMATCH",
      "message": "type mismatch: expected `Str`, found `Int`",
      "notes": ["in function `main`"]
    }
  ],
  "types": [
    [29, 39, "Int", []],
    [41, 42, "{ host: Str, port: Int }", [["host", "Str"], ["port", "Int"]]]
  ]
}
```

**Error Response (malformed JSON, empty array, or caught compiler panic):**

```json
{ "error": "compiler failed during analysis" }
```

---

## Deep Dive: Key Algorithms Across the Pipeline

### 1. Workspace Discovery, Trust Sandbox & `.bfz` Virtual FS (`vscode/src/workspace.ts`)

`Workspace` ([workspace.ts](../../vscode/src/workspace.ts#L31-L401)) is initialized **untrusted** (`new Workspace(false)` in [server.ts](../../vscode/src/server.ts#L13)) until `onInitialize` confirms `trusted === true`.

- **Untrusted mode invariants:**
  - `read(p)` and `file(p)` ([workspace.ts](../../vscode/src/workspace.ts#L84-L105)) block every filesystem path outside bundled `stdlib/`.
  - `project(file)` ([workspace.ts](../../vscode/src/workspace.ts#L132-L152)) skips searching ancestor directories for `bundle.json`.
  - `roots(file)` ([workspace.ts](../../vscode/src/workspace.ts#L306-L349)) exposes only `std`.
- **Bounded cache & external invalidation:** `cache` stores up to **256** `Source` objects keyed by lowercase-normalized path on Windows and verified by `mtimeMs:size`. `workspace.begin(doc)` ([workspace.ts](../../vscode/src/workspace.ts#L79-L83)) calls `invalidate()` before every interactive request so edits to dependencies outside the open VS Code workspace folder are immediately observed.
- **Dependency resolution precedence (`Workspace::dependency`, [workspace.ts](../../vscode/src/workspace.ts#L195-L264)):**
  1. `blowfish.packages[name]` VS Code setting override (skips SHA-256 verification).
  2. `source.path` or `source.zip` from `bundle.json`.
  3. `source.registry` + `bundle.lock` pin (`lock.root.dependencies[alias]` / `lock.dev_imports[alias]` → `lock.bundles[id]` / `lock.dev_bundles[id]`).
  4. Unlocked local filesystem registry fallback via `manifest.registries` or `~/.blowfish/config.json` (never makes network calls — rejects `http://`/`https://`), parsing `<index>/<scope>/<pkg>.json`, filtering `!yanked`, translating Cargo-style caret SemVer (`1.2.3` → `^1.2.3`), and picking `semver.maxSatisfying`.
- **In-memory `.bfz` safety (`Workspace::archive`, [workspace.ts](../../vscode/src/workspace.ts#L167-L194)):** Caps both compressed and total decompressed bytes at **128 MiB**, verifies SHA-256 against `expected`, filters to `bundle.json` and `*.bf` while blocking path traversal (`.`, `..`, `\`, `:`), and populates `this.virtual` under `blowfish:/<sha256>/<entry>`. Dependencies inside a `blowfish:` root cannot escape via relative paths.

---

### 2. Fault-Tolerant Lexical Scanner & Backwards Type Evaluator (`indexer.ts` + `features.ts`)

When the workspace is untrusted, `bf-analyzer` times out (>80 ms), or the buffer has syntax errors mid-edit, the TypeScript engine still serves completions, hover, and definitions:

- **Resilient scanning (`Source::scan` / `index`, [indexer.ts](../../vscode/src/indexer.ts#L96-L465)):**
  - Tracks nested `/* ... */` comments, `//!` module docs, and doc-comment attachment (`line <= last + 1`).
  - Tracks active string-interpolation `{` tokens on a `strings: number[]` stack so closing `}` resumes lexing the surrounding `"..."` literal.
  - Unclosed `{`/`(`/ `[` at EOF leave `pair === undefined` (`end(i) == tokens.length`), preserving local variable visibility while typing an unfinished function body.
  - ASI-aware `lineEnd` ([indexer.ts](../../vscode/src/indexer.ts#L219-L237)) continues across newlines when the next line starts with `.`/`?.`/`::` or the previous ended with `=`/`->`/`::`/`.`/`?.`.
  - Extracts `Binding` tables for functions (including `effect<...>` prefixes, `fn Type.method`, and UFCS first-parameter `receiver`), interfaces, `impl [T] Iface for Type`, records/fields, locals (`let`, `for x in iter`, match `#Tag(...) =>`), and `use` imports.
- **Innermost `Site` merging & backwards expression evaluation (`Features`, [features.ts](../../vscode/src/features.ts#L72-L353)):**
  - Indexes compiler `Site`s by `end` UTF-16 offset, preferring the largest `start` offset when multiple expressions share an ending token (innermost receiver).
  - `expression()` / `evaluate()` walks backwards across `?`, generic calls `f[T](...)` (substituting generic params), indexing `x[i]`, literals, and `.`/`?.`/`::` chains (memoized, `depth <= 32`), overlaying compiler `Site` types and structural record fields via `inferred()`.
  - `members()` resolves candidates across **6 layers**: (1) module namespaces, (2) structural/inferred record fields, (3) nominal fields (hidden if `opaque` from another file) & `alias` unwrapping, (4) inherent + trait methods (inheriting interface doc comments), (5) default interface methods from `impl Iface for Type`, and (6) UFCS functions matching first-param `receiver` plus `Any::to_str`.

---

### 3. Debounced Queue, Selective Dirtying & Speculative Dot Recovery (`vscode/src/analyzer.ts`)

```python
# End-to-end Analyzer scheduling, snapshot construction & dot recovery — vscode/src/analyzer.ts#L24-L346
class AnalyzerFlow:
    def on_change(self, uri: str | None = None, closed: bool = False) -> None:
        self.epoch += 1
        cancel_timer(self.timer)
        for job in self.queue.drain():
            job.finish(None)                    # abort stale queued jobs
        self.last_query = None
        if closed and uri:
            self.send_diagnostics(uri, None, [])

        # Selective dependency dirtying: only invalidate open files affected by `uri`
        for file in self.ws.open.values():
            if not self.active(file):           # requires enabled && trusted && !stdlib && !blowfish:
                self.send_diagnostics(file.doc.uri, file.doc.version, [])
                continue
            deps = self.dependencies.get(file)
            if (uri is None or deps is None or file.doc.uri == uri
                    or uri in deps or any(i.path[0] != "std" and not deps for i in file.imports)):
                self.cache.pop(file, None)
                self.dirty.add(file)

        self.timer = set_timeout(self.enqueue_dirty_and_pump, clamp(self.delay, 0, 2000))

    def build_snapshot(self, root: Source, text: str) -> Snapshot:
        modules, files, via, names = [], [], [], {}
        def visit(file: Source, through_tok: int) -> str:
            if file.path in names:
                return names[file.path]
            # Preserve `std::<stem>` when editing stdlib/*.bf directly; synthetic `editor_<N>` otherwise
            name = f"std::{stem(file.path)}" if is_stdlib_path(file.path) else f"editor_{len(names)}"
            names[file.path] = name
            imports = {}
            for imp in file.imports:
                if imp.path[0] == "std": continue
                # Module-prefix-only invariant: stop at the .bf file boundary so leaf typos
                # and private items still reach bf-types to emit real compiler diagnostics.
                binding = self.ws.roots(file).get(imp.path[0])
                for n in range(1, len(imp.path) + 1):
                    if not binding or not binding.module: break
                    if binding.module.endswith(".bf"):
                        if dep := self.ws.file(binding.module):
                            imports["::".join(imp.path[:n])] = visit(dep, imp.at if file is root else through_tok)
                        break
                    if n >= len(imp.path): break
                    binding = find_member(self.ws.members(binding), imp.path[n])
            modules.append({"name": name, "text": text if file is root else file.text, "imports": imports})
            files.append(file)
            via.append(through_tok)
            return name
        visit(root, -1)                         # post-order: root is ALWAYS modules[-1]
        return Snapshot(modules, files, via)

    async def sites_for_completion(self, file: Source, pos: Position | None) -> list[Site]:
        if not self.active(file):
            return []
        text = file.text
        if pos is not None:
            off = file.doc.offset_at(pos)
            i = file.before(off)
            word = file.tokens[i] if i >= 0 else None
            if word and is_ident_start(word.text) and off <= word.end:
                i -= 1
            dot = file.tokens[i] if i >= 0 else None
            if not dot or dot.text not in (".", "?."):
                return self.cache.get(file, [])
            end = dot.end if word is dot else word.end
            if file.word(i + 2) == "(":
                if file in self.cache: return self.cache[file]
            else:
                # Replace dangling `.prefix` with equal-length spaces -> zero offset shift!
                text = text[:dot.start] + (" " * (end - dot.start)) + text[end:]
            if not text[end:].strip():
                # Synthetically close unclosed `{`, `(`, `[` at EOF so parser recovers the function body
                for j in range(i, -1, -1):
                    t = file.tokens[j]
                    if t.pair is None and t.text in ("{", "(", "["):
                        text += {"{": "}", "(": ")", "[": "]"}[t.text]
        elif file in self.cache:
            return self.cache[file]

        if self.last_query and self.last_query.file is file and self.last_query.text == text:
            return self.last_query.sites

        # Priority preempt (`queue.unshift`), never publish speculative diagnostics, 80 ms cap
        return await self.enqueue_priority_query(file, text, publish=False, timeout_ms=80)
```

> [!IMPORTANT]
> **Single-In-Flight Worker Safety (`Worker`, [analyzer.ts](../../vscode/src/analyzer.ts#L109-L161)):** Only one JSON-line request is ever in flight (`this.pending`) with a 10,000 ms kill timer. Every stdout/error/exit handler checks `if (this.child !== child) return;`, ensuring a dying or timed-out `bf-analyzer` process can never resolve a request sent to its freshly spawned replacement.

---

### 4. Native Worker: Panic Isolation, Span-Preserving `qualify`, Stdlib Dedup & UTF-16 Mapping (`crates/bf-analyzer/src/main.rs`)

`bf-analyzer` runs `serve()` on a **16 MiB stack thread** ([main.rs](../../crates/bf-analyzer/src/main.rs#L168-L176)) to match `bf-cli` on Windows' 1 MiB default stack, wrapping each stdin line in `std::panic::catch_unwind` ([main.rs](../../crates/bf-analyzer/src/main.rs#L156-L161)) so malformed input or an internal compiler panic returns `{"error": ...}` without killing the worker.

```python
# bf-analyzer::analyze — crates/bf-analyzer/src/main.rs#L19-L150
def bf_analyzer_handle_snapshot(modules: list[Module]) -> dict:
    if not modules:
        return {"error": "missing root module"}
    root = len(modules) - 1
    db, diags, programs, positions = SourceDb(), DiagnosticBag(), [], []

    # 1. Lex, parse, build UTF-8 -> UTF-16 offset closures, and rewrite AST `use` items in place
    for m in modules:
        file_id = db.add_str(m.name, m.text)
        positions.append(build_utf8_to_utf16_mapper(m.text))  # O(1) identity on ASCII; table on Unicode
        tokens = bf_syntax.lex(db, file_id, diags)
        ast = bf_syntax.parse(tokens, file_id, diags)
        # In-place AST `Item::Use` rewrite (longest-prefix match on m.imports; flattens grouped `use a::{b as c}`)
        # Preserves EVERY token Span byte-for-byte against the editor's unsaved buffer!
        qualify_use_items_in_place(ast, m.imports)
        programs.append(ast)

    # 2. Short-circuit typecheck on syntax errors; deduplicate stdlib when editing stdlib/*.bf directly
    types_out = []
    if not diags.has_errors():
        std_modules = bf_stdlib.load_std_modules(programs, db, diags) or []
        inputs = [
            ModuleInput(name, prog)
            for (name, prog) in std_modules
            if not any(m.name == name for m in modules)  # lets developers edit stdlib/fs.bf as "std::fs"
        ]
        inputs.extend(ModuleInput(m.name, prog) for m, prog in zip(modules, programs))

        # 3. Run full Stage 2/3 HM inference (with 2-pass collection-shape retry inside check_inputs)
        #    and keep ONLY root-file spans whose resolved type is concrete (not ?T / {integer} / {float})
        for ed_type in bf_types.analyze_modules(inputs, diags):
            if ed_type.span.file == root:
                pos = positions[root]
                types_out.append([pos(ed_type.span.start), pos(ed_type.span.end), ed_type.name, ed_type.fields])

    # 4. Emit diagnostics for all snapshot files (0..=root), excluding auto-loaded std::* (> root)
    diags_out = [
        {
            "file": d.span.file,
            "start": positions[d.span.file](d.span.start),
            "end": positions[d.span.file](d.span.end),
            "severity": 1 if d.severity == Severity.Error else 2,
            "code": d.code,
            "message": d.message,
            "notes": d.notes,
        }
        for d in diags.items()
        if d.span.file <= root
    ]
    return {"diagnostics": diags_out, "types": types_out}
```

Inside `bf_types::analyze_modules` ([bf-types/src/lib.rs](../../crates/bf-types/src/lib.rs#L2144-L2148), post-pass emission at [bf-types/src/lib.rs](../../crates/bf-types/src/lib.rs#L2282-L2300)):
- Records `(span, ty)` pairs via `record_editor_type` ([bf-types/src/lib.rs](../../crates/bf-types/src/lib.rs#L6436-L6442)) only when `cur_module_id == root_module_id`.
- Resolves types **after** the entire inference pass (including speculative two-pass collection-shape retry, clearing stale pass-1 sites via `output.clear()`) so later generic call and mailbox `send` constraints are reflected.
- Skips unresolved placeholder types (`?T*`, `{integer}`, `{float}`) and attaches `fields` **only for structural `Ty::Record`** — letting `features.ts` handle nominal and `opaque type` visibility/doc encapsulation itself.

---

## Indented Cross-Process Call-Stacks

### Call-Stack A: Keystroke → Background Diagnostics (`publishDiagnostics`)

```text
VS Code Editor Buffer (textDocument/didChange over IPC)
  └─ server.ts: documents.onDidChangeContent                   [../../vscode/src/server.ts#L44-L47]
       ├─ Workspace::change(doc) -> new Source(doc)            [../../vscode/src/workspace.ts#L67-L74]
       │    └─ Source::scan() + Source::index()                [../../vscode/src/indexer.ts#L96-L465]
       └─ Analyzer::changed(doc.uri)                           [../../vscode/src/analyzer.ts#L216-L256]
            └─ (after diagnosticDelay=160ms) Analyzer::pump()  [../../vscode/src/analyzer.ts#L257-L294]
                 ├─ snapshot(ws, file, file.text)              [../../vscode/src/analyzer.ts#L24-L64]
                 │    └─ Workspace::{roots, members, file, dependency, archive} [../../vscode/src/workspace.ts#L167-L379]
                 ├─ Worker::run(snapshot.modules) [stdin JSON] [../../vscode/src/analyzer.ts#L145-L160]
                 │    └─ [bf-analyzer process, 16 MiB thread] serve() [../../crates/bf-analyzer/src/main.rs#L152-L176]
                 │         └─ std::panic::catch_unwind -> analyze(modules) [../../crates/bf-analyzer/src/main.rs#L80-L150]
                 │              ├─ offsets(&m.text)            [../../crates/bf-analyzer/src/main.rs#L61-L78]
                 │              ├─ bf_syntax::lexer::lex + parser::parse
                 │              ├─ qualify(&mut ast, &m.imports) [../../crates/bf-analyzer/src/main.rs#L19-L59]
                 │              ├─ bf_stdlib::load_std_modules [../../crates/bf-stdlib/src/lib.rs#L232-L275]
                 │              └─ bf_types::analyze_modules   [../../crates/bf-types/src/lib.rs#L2144-L2148]
                 │                   └─ check_inputs -> check_pass (2-pass retry) [../../crates/bf-types/src/lib.rs#L2169-L2300]
                 └─ diagnostics(snapshot, reply.diagnostics)   [../../vscode/src/analyzer.ts#L66-L105]
                      └─ connection.sendDiagnostics(...)       [../../vscode/src/server.ts#L16-L17]
```

### Call-Stack B: Dot-Completion (`req.`) & Hover with Cancellation Guard

```text
VS Code Editor (textDocument/completion | textDocument/hover)
  └─ server.ts: connection.onCompletion / onHover              [../../vscode/src/server.ts#L61-L86]
       ├─ Workspace::begin(doc) -> invalidate() + open.get()   [../../vscode/src/workspace.ts#L79-L83]
       ├─ Analyzer::sites(file, pos?)                          [../../vscode/src/analyzer.ts#L297-L346]
       │    ├─ (if pos) dangling-dot space-blanking + EOF delimiter closing
       │    ├─ queue.unshift({ publish: false }) [80ms cap] -> Analyzer::pump()
       │    └─ Worker::run(modules) -> bf-analyzer -> Site[]
       ├─ Verify !token.isCancellationRequested && workspace.begin(doc) === file [../../vscode/src/server.ts#L66-L71]
       └─ new Features(workspace, file, sites)                 [../../vscode/src/features.ts#L72-L82]
            ├─ [onCompletion] Features::complete(pos)          [../../vscode/src/features.ts#L459-L510]
            │    ├─ expression(file, dot - 1, 0)               [../../vscode/src/features.ts#L139-L168]
            │    │    ├─ evaluate() + inferred() (innermost Site) [../../vscode/src/features.ts#L84-L236]
            │    └─ members(receiver, file) [6-layer lookup]   [../../vscode/src/features.ts#L237-L353]
            └─ [onHover] Features::hover(pos)                  [../../vscode/src/features.ts#L415-L458]
                 └─ resolve target -> docs() (hides foreign opaque RHS)
```

### Call-Stack C: Synchronous Go-to-Definition into `.bfz` Archive

```text
VS Code Editor (textDocument/definition)
  └─ server.ts: connection.onDefinition                        [../../vscode/src/server.ts#L87-L89]
       └─ new Features(workspace, workspace.begin(doc)).definition(pos) [../../vscode/src/features.ts#L387-L414]
            ├─ target(pos) -> Workspace::{roots, resolve, dependency} [../../vscode/src/workspace.ts#L195-L379]
            │    └─ Workspace::archive(bfzPath, sha256)        [../../vscode/src/workspace.ts#L167-L194]
            │         └─ unzipSync (<= 128 MiB, path-safe) -> virtual.set("blowfish:/<sha>/...", text)
            └─ return Location { uri: "blowfish:/<sha>/src/lib.bf", range }

VS Code Virtual Document Open ("blowfish" scheme)
  └─ extension.ts: provideTextDocumentContent(uri)             [../../vscode/src/extension.ts#L45-L49]
       └─ server.sendRequest("blowfish/source", { uri })
            └─ server.ts: connection.onRequest("blowfish/source") [../../vscode/src/server.ts#L52-L55]
                 └─ return workspace.virtual.get(uri) ?? ""
```
