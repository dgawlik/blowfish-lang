# `bf-stdlib` — Embedded Standard Library & Transitive Dependency Loader

## Executive Brief

`bf-stdlib` ([lib.rs](../../../crates/bf-stdlib/src/lib.rs)) packages and loads all Blowfish-written `std::*` modules (`stdlib/*.bf`) on demand before Stage 2 typechecking. Its responsibilities are:

1. **Zero-external-file embedding:** Embeds all 11 Blowfish-written stdlib modules at Rust compile time via `include_str!` so standalone `bf` and `bf-analyzer` binaries work 100% offline.
2. **Development override (`BF_STDLIB_DIR`):** Allows local iteration on `stdlib/*.bf` without recompiling the Rust compiler by reading matching filenames from `$BF_STDLIB_DIR`.
3. **Demand-driven transitive loading (`load_std_modules`):** Walks parsed user ASTs to discover referenced `std::*` modules, parses them via `bf-syntax`, recursively discovers their transitive `std::*` dependencies, and returns them in **topological dependency order** ready to prepend to the compiler's `ModuleInput` list.

**Upstream / Downstream Boundaries:**
- **Upstream:** `bf-diagnostics` (`SourceDb`, `DiagnosticBag`), `bf-syntax` (`ast::*`, `parse_source`), and raw source files under `stdlib/*.bf`.
- **Downstream:** `bf-cli` and `bf-analyzer` invoke `load_std_modules` after parsing user modules and before calling `bf-types` typechecking.

---

## Embedded Module Table & `BF_STDLIB_DIR` Override

`EMBEDDED_MODULES`, `all_module_names`, `lookup` — [lib.rs](../../../crates/bf-stdlib/src/lib.rs#L16-L49):

| Canonical Module Name | Relative File (`stdlib/`) |
|---|---|
| `std::ascii` | `ascii.bf` |
| `std::fs` | `fs.bf` |
| `std::time` | `time.bf` |
| `std::rand` | `rand.bf` |
| `std::net` | `net.bf` |
| `std::http` | `http.bf` |
| `std::math` | `math.bf` |
| `std::str` | `str.bf` |
| `std::path` | `path.bf` |
| `std::iter` | `iter.bf` |
| `std::json` | `json.bf` |

```python
# bf_stdlib::lookup — crates/bf-stdlib/src/lib.rs#L37-L49
def lookup(module_name: str) -> str | None:
    entry = find(EMBEDDED_MODULES, lambda name, _, _: name == module_name)
    if entry is None:
        return None
    _, rel_file, embedded_src = entry

    # Allow live override during stdlib development; silently falls back to embedded
    # source if the file does not exist or cannot be read.
    if (override_dir := os.environ.get("BF_STDLIB_DIR")) is not None:
        override_path = Path(override_dir) / rel_file
        if override_path.is_file():
            try:
                return override_path.read_text(encoding="utf-8")
            except OSError:
                pass
    return embedded_src
```

> [!IMPORTANT]
> **Allowlist invariant:** `lookup` checks `EMBEDDED_MODULES` **before** consulting `BF_STDLIB_DIR`. Setting `BF_STDLIB_DIR` can only override the 11 registered `std::*` modules; it cannot inject arbitrary filesystem paths or unregistered module names, and native/builtin modules handled directly in `bf-types` (such as `std::collections`, `std::io`, `std::proc`, `std::meta`) return `None` so they are never treated as `.bf` files to parse.

---

## Transitive `std::*` Dependency Walker & Topological Load Order

`collect_std_from_program`, `collect_std_from_block`, `collect_std_from_expr`, `load_std_modules`, `load_one` — [lib.rs](../../../crates/bf-stdlib/src/lib.rs#L51-L275).

### Discovery Rules

The AST walker scans each `Program` for references matching registered `EMBEDDED_MODULES` (`lookup(&cand).is_some()`):

1. **Import items (`Item::Use`, [L193-L208](../../../crates/bf-stdlib/src/lib.rs#L193-L208)):**
   - Path import `use std::<mod>(::...)` (`path.len() >= 2 and path[0] == "std"`) → candidate `"std::<path[1]>"`.
   - Grouped root import `use std::{ascii, json}` (`path == ["std"]`) → candidate `"std::<member.name>"` for each item in `u.group`.
2. **Qualified expressions (`collect_std_from_expr`, [L51-L158](../../../crates/bf-stdlib/src/lib.rs#L51-L158)):**
   - Walks bodies of `Item::Fn`, `Item::Impl` methods, `Item::Interface` default methods, and `Item::Const` values.
   - Matches `ExprKind::Path(parts)` and `ExprKind::TypeRef { path: parts, .. }` where `parts.len() >= 2 and parts[0] == "std"` → candidate `"std::<parts[1]>"`.
   - Recurses through all nested expressions and statements (`Let`, `Assign.value`, `While`, `WhileLet`, `For`, `Expr`, `InterpStr`, `Call`, `MethodCall`, `OptMethodCall`, `Spawn`, `Closure`, `If`, `IfLet`, `Match`, `RecordLit`, `NominalRecordLit`, `Range`, etc.).

> [!WARNING]
> **Syntactic discovery limitations:**
> 1. The walker does **not** inspect type annotations (`Item::Type`, `Item::Alias`, `FnDecl.params`/`ret_type`, `StmtKind::Let.ty`), `ExprKind::NominalRecordLit.path`, `PatternKind::ConstPath`/`NominalTuple`/`NominalRecord`, `StmtKind::Assign.target` index expressions, or `ExprKind::ArrayRepeat.count`. A program that mentions a `std::<mod>::Type` solely in a type signature without a `use std::<mod>` import or a value/constructor expression from `std::<mod>` will not auto-load that module.
> 2. `load_one` checks `if diags.has_errors()` on the caller's shared `DiagnosticBag` immediately after parsing each stdlib module ([L263-L265](../../../crates/bf-stdlib/src/lib.rs#L263-L265)). Callers must ensure `diags` contains no pre-existing errors before invoking `load_std_modules`, or the first stdlib module will fail-fast and return those rendered errors.

### DFS Post-Order Topological Loader

```python
# bf_stdlib::load_std_modules & load_one — crates/bf-stdlib/src/lib.rs#L232-L275
def load_std_modules(
    programs: list[Program],
    db: SourceDb,
    diags: DiagnosticBag,
) -> list[tuple[str, Program]] | str:
    visited: set[str] = set()
    loaded: list[tuple[str, Program]] = []
    initial: list[str] = []

    for prog in programs:
        collect_std_from_program(prog, initial)

    for mod_name in initial:
        err = load_one(mod_name, db, diags, visited, loaded)
        if err is not None:
            return err
    return loaded

def load_one(
    mod_name: str,
    db: SourceDb,
    diags: DiagnosticBag,
    visited: set[str],
    loaded: list[tuple[str, Program]],
) -> str | None:
    # Mark visited BEFORE recursing to guard against cyclic stdlib imports.
    if mod_name in visited:
        return None
    visited.add(mod_name)

    src = lookup(mod_name)
    if src is None:
        return None

    # Register under synthetic display path `<std::...>` so diagnostics remain readable.
    file_id = db.add_str(f"<{mod_name}>", src)
    ast = parse_source(db, file_id, diags)
    if diags.has_errors():
        return diags.render_all(db)

    transitive: list[str] = []
    collect_std_from_program(ast, transitive)
    for dep in transitive:
        if (err := load_one(dep, db, diags, visited, loaded)) is not None:
            return err

    # Post-order emit: every dependency is appended before any module that uses it.
    loaded.append((mod_name, ast))
    return None
```

---

## Data Flow & Call Stack

```mermaid
flowchart TD
    USER["Parsed User Programs (slice of Program)"] --> COLLECT1["collect_std_from_program (initial refs)"]
    COLLECT1 --> LOOP["load_one (DFS with visited HashSet)"]
    LOOP --> LOOKUP["lookup(mod_name)"]
    LOOKUP -->|"BF_STDLIB_DIR set and file exists"| DISK["Read BF_STDLIB_DIR / rel_file"]
    LOOKUP -->|"Default or fallback"| EMBED["EMBEDDED_MODULES (include_str!)"]
    DISK --> DB["SourceDb::add_str(synthetic std path, src)"]
    EMBED --> DB
    DB --> PARSE["bf_syntax::parse_source(db, file_id, diags)"]
    PARSE -->|"diags.has_errors()"| ERR["Return Err(diags.render_all(db))"]
    PARSE -->|"OK"| COLLECT2["collect_std_from_program(ast) (transitive refs)"]
    COLLECT2 -->|"for dep in transitive"| LOOP
    COLLECT2 -->|"post-order push"| OUT["Ordered list of (mod_name, Program) (deps before dependents)"]
```

```text
bf_stdlib::load_std_modules(programs, db, diags) -> Result<Vec<(String, Program)>, String>  [lib.rs#L232-L246]
  ├─ for p in programs:
  │    bf_stdlib::collect_std_from_program(p, &mut initial)                                 [lib.rs#L190-L228]
  │      ├─ Item::Use -> check lookup("std::<seg>")                                         [lib.rs#L193-L208]
  │      └─ Item::Fn / Impl / Interface / Const -> collect_std_from_block / _expr           [lib.rs#L51-L188]
  └─ for mod_name in initial:
       bf_stdlib::load_one(mod_name, db, diags, &mut visited, &mut loaded)                  [lib.rs#L248-L275]
         ├─ visited.insert(mod_name)                                                        # cycle guard
         ├─ bf_stdlib::lookup(mod_name) -> Option<Cow<'static, str>>                        [lib.rs#L37-L49]
         ├─ SourceDb::add_str("<std::mod>", &text) -> SourceId                              [bf-diagnostics/src/lib.rs#L156-L162]
         ├─ bf_syntax::parse_source(db, file_id, diags) -> Program                          [bf-syntax/src/lib.rs#L11-L14]
         ├─ collect_std_from_program(&ast, &mut transitive)                                 [lib.rs#L190-L228]
         ├─ for dep in transitive: load_one(dep, ...)                                       # DFS recurse
         └─ loaded.push((mod_name, ast))                                                    # post-order emit
```
