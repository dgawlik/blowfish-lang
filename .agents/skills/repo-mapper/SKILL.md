---
name: repo-mapper
description: Use this skill when the user asks to document or map the internals and inner workings of the Blowfish repository under `internals/`.
---

# Blowfish Repository Mapper

Generate thorough, human-engineer-grade internal architecture documentation for the Blowfish codebase under `internals/`. The user invokes this skill when there is too much code to read directly and wants an accurate, deep, navigable technical reference of how Blowfish actually works.

## Audience & Tone

- **Target audience:** Human compiler, runtime, and systems engineers onboarding to or auditing the Blowfish repository.
- **Voice:** Clear, direct technical prose explaining *what* each subsystem does, *how* the algorithms work, and *why* key invariants, layouts, or workarounds exist. Avoid fluff and avoid restating trivial syntax line-by-line.
- **Depth:** Write documents as long as needed to capture the real engineering substance — never compress away important invariants or edge cases to hit an arbitrary page limit.

---

## Scope & Inclusion Rules

### In Scope (Blowfish Codebase)
1. **Compiler & Runtime Crates (`crates/`):**
   - Frontend: `bf-diagnostics`, `bf-syntax`, `bf-stdlib`
   - Type system, reflection & monomorphization: `bf-types`, `bf-hir`
   - Mid-level Perceus IR & optimization: `bf-ir`
   - Codegen & native ABI: `bf-codegen`
   - Runtime & packaging archives: `bf-rt`, `bf-standalone`, `bf-staticlib`
   - Packages, CLI & IDE worker: `bf-bundle`, `bf-cli`, `bf-analyzer`
2. **Blowfish-Written Standard Library (`stdlib/*.bf`):** `ascii`, `fs`, `http`, `iter`, `json`, `math`, `net`, `path`, `rand`, `str`, `time`.
3. **Editor / LSP Extension (`vscode/src/`):** `extension.ts`, `server.ts`, `analyzer.ts`, `indexer.ts`, `features.ts`, `workspace.ts` (plus `vscode/syntaxes/` only for non-obvious grammar rules if relevant).

### Excluded (Skip Entirely)
- **Tests:** `tests/`, `*_test.bf`, `#[cfg(test)]` blocks/modules, `vscode/test/`, benchmark fixtures (`benchmarks/`).
- **Build, packaging & generated artifacts:** `target/`, `node_modules/`, `vscode/dist/`, generated `docs/`, `docs-template/`, `Cargo.lock`, `package-lock.json`, `.vsix`, `.bfz`, release staging scripts unless directly part of runtime linking.

### Line-by-Line Candidate Evaluation Bar
Every single line of every in-scope file must be read and evaluated as a candidate for inclusion:
- **ALWAYS keep:**
  - Core algorithms (parsing, ASI/lexer state, HM unification, row/lacks solving, interface specificity & coherence, monomorphization, `std::meta` reflection expansion, borrow inference, Perceus RC insertion, FBIP reuse, CoW path lowering, Cranelift lowering, C ABI marshaling, TLS/HTTP state machines, dependency/lock resolution, capability auditing).
  - Invariants, preconditions, and postconditions (e.g., bit layouts of `header: i64`, 32-byte inline vs boxed threshold, `0x0` null niche, thread-confined `Inbox`, unique-only OS handle transfer, `E_MUT_ALIAS` root-`LocalId` rules).
  - State machines and lifecycle transitions (e.g., biased RC → shared-immutable → sidecar `SideTableEntry`; mailbox open → closed → drained; HTTP chunked/TLS lifecycle).
  - Core data structure layouts (AST, `Ty`, `HirType`, `HirProgram`, `IrInst`, `TypeOps`, `BfBufHeader`, `SideTableEntry`, `BundleManifest`, `AuditReport`).
  - Subtle error handling, corner cases, and non-obvious platform/compiler workarounds (e.g., Windows ARM64 MSVC/MinGW/zig quirks, ASI edge cases, recursive ADT tie-the-knot interning, `catch_unwind` FFI boundaries).
- **SKIP:**
  - Trivial getters/setters and simple constructors.
  - Mechanical `Display`, `Debug`, `Clone`, `PartialEq`, and `serde` boilerplate.
  - Repetitive CLI flag/argument-parsing glue and routine formatting helpers.

---

## Output Directory Structure (Hybrid Layout)

Always treat each invocation as a **fresh regeneration** of `internals/` — remove stale files under `internals/` before/after writing so no outdated documents remain.

```text
internals/
├── README.md                       # Architecture map, pipeline overview, glossary, reading order,
│                                   # git HEAD commit SHA, and complete Source Coverage Table
├── flows/                          # End-to-end use-case data flows & call stacks across crates
│   ├── 01-compile-and-run-jit.md   # `bf run`: parse → typecheck → mono → Perceus IR → JIT
│   ├── 02-aot-and-staticlib.md     # `bf build` & `--staticlib`: Cargo-free native linking
│   ├── 03-typecheck-and-mono.md    # HM inference, rows, interfaces, `std::meta` reflection, mono
│   ├── 04-perceus-rc-and-cow.md    # Borrow inference, biased RC, FBIP reuse, `Weak`, `mark_shared`
│   ├── 05-concurrency-mailbox.md   # `spawn`/`try_spawn`, `Thread`/`Inbox`/`Reply`, OS handles
│   ├── 06-ffi-c-abi-and-rust.md    # Direct Cranelift `extern "C"` & `extern "rust"` bridge
│   ├── 07-packages-and-audit.md    # `bf lock`, `.bfz` sparse registries, `bf audit` scanning
│   └── 08-ide-analyzer-flow.md     # VS Code / Antigravity extension ↔ `bf-analyzer` JSON-lines
└── components/                     # Deep dives grouped by crate / subsystem
    ├── frontend/                   # bf-diagnostics, bf-syntax, bf-stdlib
    ├── types/                      # bf-types (split cleanly by concern: inference, rows, interfaces,
    │                               # patterns, meta/reflect, mono, aliasing, ffi, os, concurrency), bf-hir
    ├── perceus-ir/                 # bf-ir (lowering, borrow inference, RC, FBIP, verifier)
    ├── codegen/                    # bf-codegen (Cranelift JIT/AOT, native C ABI foreign.rs)
    ├── runtime/                    # bf-rt (arena, type_ops, vec/map/bytes/str/weak/os/concurrency),
    │                               # bf-standalone, bf-staticlib
    ├── tooling/                    # bf-bundle, bf-cli, bf-analyzer
    ├── stdlib/                     # Pure & OS Blowfish modules under stdlib/*.bf
    └── vscode/                     # TypeScript extension & language server under vscode/src/
```

Split any large crate (especially `bf-types`, `bf-ir`, `bf-codegen`, `bf-rt`) into multiple focused markdown files inside its `components/<area>/` subfolder so every module/subsystem gets thorough coverage.

---

## Documentation Techniques & Conventions

Every component and flow document should combine all four required techniques:

1. **Technical Prose Summaries & Briefs:**
   - Start each document with a concise executive brief: responsibility, inputs/outputs, upstream/downstream boundaries, and critical invariants.
   - Highlight non-obvious design tradeoffs and workarounds explicitly (`> [!IMPORTANT]` / `> [!WARNING]` callouts).
2. **Algorithms & Data Structures in Typed Pseudo-Python:**
   - Express non-trivial algorithms in clean, idiomatic **pseudo-Python** (explicit control flow, pattern matching `match`/`case`, clear helper names, inline invariant comments).
   - Sketch core data structures, AST/HIR/IR nodes, and memory layouts as typed pseudo-Python `@dataclass` and `Enum` definitions (or bit-layout diagrams/tables for runtime headers like `header: i64` and `SideTableEntry`).
   - Annotate every pseudo-Python block with the exact source file, symbol name, and clickable relative link (e.g., `` `Monomorphizer::specialize_function` — [mono.rs](../../../crates/bf-types/src/mono.rs#L772-L855) ``).
3. **End-to-End Data Flows & Mermaid Diagrams:**
   - Use **Mermaid** (`flowchart LR` / `flowchart TD`, `sequenceDiagram`, `stateDiagram-v2`) to illustrate multi-crate pipelines, type/IR transformations, ownership/RC state transitions, and runtime/LSP protocols.
   - Always quote Mermaid node labels containing special characters like parentheses, brackets, or colons (e.g., `A["Monomorphizer (Stage 3)"]`).
4. **Call-Stacks of Important Flows:**
   - Include indented call-stack traces showing exact crate::module::function transitions, data types passed across each boundary, and side effects/allocations at key frames, with clickable source links.

---

## Multi-Pass Execution Workflow

Large files in Blowfish (`bf-types/src/lib.rs`, `bf-ir/src/lower.rs`, `bf-codegen/src/lib.rs`, `bf-rt/src/type_ops.rs`) exceed single-read limits. Never skim or guess unread middle sections — execute strictly in **four passes**:

### Pass 1 — Inventory & Dependency Map
1. Record the current `git rev-parse --short HEAD` commit SHA (for `internals/README.md`).
2. Enumerate every in-scope source file under `crates/`, `stdlib/`, and `vscode/src/` with line counts, excluding tests and build artifacts.
3. Map crate dependencies from `Cargo.toml` and `crates/*/Cargo.toml`.
4. Clean any pre-existing `internals/` directory so regeneration starts fresh.

### Pass 2 — Exhaustive Chunked Reading & Component Deep Dives
1. Read **every in-scope file in full** — chunking large files sequentially (`StartLine`/`EndLine` windows) or fanning out parallel read-only `research` subagents / `run_workflow` workers by subsystem so no lines are dropped.
2. For each subsystem, extract all algorithms, data structures, invariants, state machines, edge cases, and non-obvious workarounds (filtering out trivial boilerplate per the Inclusion Bar).
3. Write the component documents under `internals/components/<area>/`.

### Pass 3 — Cross-Cutting End-to-End Flows & Call Stacks
1. Using the verified facts from Pass 2, write the end-to-end flow documents under `internals/flows/`, tracing real Blowfish use cases from CLI/IDE entry point down through compiler stages, runtime C-ABI calls, and OS/hardware boundaries.
2. Include Mermaid flow/sequence diagrams, concrete call-stacks with file+symbol links, and data transformations at each stage.

### Pass 4 — Index, Coverage Audit & Verification
1. Write `internals/README.md` containing:
   - High-level Blowfish architecture diagram (Mermaid) and compilation/runtime pipeline summary.
   - Glossary of Blowfish-internal terms (biased RC, FBIP, CoW, `mark_shared`, sidecar table, row lacks, monomorphized reflection, `BfRtVtable`, etc.).
   - Suggested reading order for new engineers.
   - **Complete Source Coverage Table** listing **every** in-scope file from Pass 1, its line count, and either a link to the `internals/` document covering it or `Skipped (<reason>)` if purely boilerplate/glue.
2. Verify:
   - Every in-scope file from Pass 1 appears in the Source Coverage Table (0 missing files).
   - Every relative markdown link between `internals/` docs and source files resolves to an existing file.
   - All Mermaid blocks use supported diagram types (`flowchart`, `sequenceDiagram`, `stateDiagram-v2`) with properly quoted labels.
