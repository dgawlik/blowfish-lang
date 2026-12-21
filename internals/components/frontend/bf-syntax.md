# `bf-syntax` — Lexer, ASI Line-Continuation Filter, AST & Parser

## Executive Brief

`bf-syntax` implements **Stage 1** of the Blowfish compiler: converting UTF-8 source text from `SourceDb` into a complete, spanned Abstract Syntax Tree (`Program`). It is structured into five modules:

- **`lib.rs`** ([lib.rs](../../../crates/bf-syntax/src/lib.rs)): Public facade exposing `parse_source(db, file, diags) -> Program`.
- **`token.rs`** ([token.rs](../../../crates/bf-syntax/src/token.rs)): `Token`, `TokenKind` (identifiers, tags, literals, interpolation chunks, 34 keywords, operators, delimiters), and §2.2 line-continuation predicates (`continues_line_after`, `continues_line_before`).
- **`lexer.rs`** ([lexer.rs](../../../crates/bf-syntax/src/lexer.rs)): Single-pass Unicode XID lexer with an explicit mode stack for nested `{expr}` string interpolation, nestable `/* ... */` block comments, `after_dot` tuple-index protection, the §2.2 ASI newline-suppression state machine (`filter_newlines`), and post-filter contextual `.spawn`/`::spawn` re-lexing.
- **`ast.rs`** ([ast.rs](../../../crates/bf-syntax/src/ast.rs)): Complete AST definitions (`Program`, `Item`, `TypeExpr`, `ConstExpr`, `Block`, `Stmt`, `Expr`, `Pattern`) plus the deterministic `format_program` printer used by `bf dump ast`.
- **`parser.rs`** ([parser.rs](../../../crates/bf-syntax/src/parser.rs)): Recursive-descent parser for declarations, types, statements, and patterns combined with a flat 7-level precedence expression parser, bounded lookahead disambiguators, `in_header_expr` brace-disambiguation, and statement/item error recovery.

**Upstream / Downstream Boundaries:**
- **Upstream:** `bf-diagnostics` (`SourceDb`, `SourceId`, `Span`, `Spanned<T>`, `DiagnosticBag`).
- **Downstream:** `bf-stdlib` (parses embedded `stdlib/*.bf`), `bf-types` (Stage 2 name resolution, HM inference, row/interface solving), `bf-analyzer` (IDE AST indexing & diagnostics), `bf-cli` (`bf dump ast`).

---

## Stage 1 Pipeline Overview

```mermaid
flowchart LR
    SRC["SourceDb + SourceId"] --> RAW["lexer::lex_raw (Mode-Stack Lexer)"]
    RAW -->|"raw Token stream (all Newlines)"| FILTER["lexer::filter_newlines (ASI Filter)"]
    FILTER -->|"filtered Token stream"| RELEX["Contextual .spawn / ::spawn Re-lex"]
    RELEX -->|"Token stream"| PARSE["parser::parse (RD + 7-Level Expr Parser)"]
    PARSE --> AST["ast::Program"]
    RAW -.->|"E_INVALID_TAG / E_INVALID_ESCAPE / ..."| DIAGS["DiagnosticBag"]
    PARSE -.->|"E_PARSE_* / E_NON_ASSOC_* / E_MIXED_LOGIC_OP"| DIAGS
```

### `parse_source` Call Stack

```text
bf_syntax::parse_source(db, file, diags) -> Program                         [lib.rs#L11-L14]
  ├─ bf_syntax::lexer::lex(db, file, diags) -> Vec<Token>                   [lexer.rs#L8-L20]
  │    ├─ lexer::lex_raw(db, file, diags) -> Vec<Token>                     [lexer.rs#L23-L33]
  │    │    └─ Lexer::lex_all(&mut self)                                    [lexer.rs#L69-L364]
  │    │         ├─ Lexer::lex_nested_block_comment(start)                  [lexer.rs#L376-L399]
  │    │         ├─ Lexer::lex_ident_or_keyword(start, first)               [lexer.rs#L401-L449]
  │    │         ├─ Lexer::lex_number(start, after_dot)                     [lexer.rs#L451-L556]
  │    │         ├─ Lexer::lex_string_start / lex_string_continuation       [lexer.rs#L591-L666]
  │    │         ├─ Lexer::lex_bytes / lex_bytes_escape                     [lexer.rs#L669-L779]
  │    │         └─ Lexer::lex_char / lex_escape                            [lexer.rs#L781-L923]
  │    ├─ lexer::filter_newlines(raw) -> Vec<Token>                         [lexer.rs#L934-L1042]
  │    └─ contextual `.spawn` / `::spawn` -> `Ident("spawn")` rewrite       [lexer.rs#L11-L18]
  └─ bf_syntax::parser::parse(tokens, file, diags) -> Program               [parser.rs#L13-L22]
       └─ Parser::parse_program(&mut self)                                  [parser.rs#L134-L177]
            ├─ Parser::parse_extern(docs, &mut items)                       [parser.rs#L179-L246]
            ├─ Parser::parse_item(docs)                                     [parser.rs#L266-L368]
            │    ├─ Parser::parse_fn / parse_type_decl / parse_alias_decl   [parser.rs#L446-L758]
            │    ├─ Parser::parse_type_expr / parse_base_type_expr          [parser.rs#L785-L1183]
            │    └─ Parser::parse_block -> parse_stmt                       [parser.rs#L1185-L1340]
            │         ├─ Parser::parse_expr (7-level precedence chain)      [parser.rs#L1351-L1673]
            │         ├─ Parser::parse_primary                              [parser.rs#L2086-L2561]
            │         └─ Parser::parse_pattern / parse_atom_pattern         [parser.rs#L2719-L3066]
            └─ Parser::recover_item / Parser::recover_stmt                  [parser.rs#L248-L264, L1244-L1251]
```

---

## Token Model & Lexical Casing Invariant (`token.rs`)

Blowfish uses **lexical casing** as a syntactic disambiguator in Stage 1 ([token.rs](../../../crates/bf-syntax/src/token.rs#L7-L108), [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L401-L449)):

| Token Variant | Lexical Rule (UAX #31 XID) | Syntactic Role in Parser |
|---|---|---|
| `Ident(String)` | `_` or non-uppercase `is_xid_start` + `is_xid_continue*` | Local bindings, fields, functions, module segments, row variables (`r`), wildcard `_` |
| `PascalIdent(String)` | Uppercase `is_xid_start` + `is_xid_continue*` | Nominal types (`ServerConfig`), type params (`T`), consts (`MAX_PORT`), `TypeRef` heads |
| `Tag(String)` | `#` immediately followed by uppercase `is_xid_start` + `is_xid_continue*` | Structural variant tags (`#Ok`, `#Circle`); non-uppercase after `#` emits `E_INVALID_TAG` |

**Contextual (non-keyword) identifiers:** `repr` (for `repr(C)`), `from` (for `extern "rust" from "..."`), and `cap` (for `spawn(inbox, cap: n)`) remain regular `Ident` tokens and are matched by string content only in their specific syntactic positions.

**Doc comments vs. regular comments** ([lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L114-L135)):
- `//! ...` produces `TokenKind::ModuleDoc` (stripping at most one leading ASCII space via `strip_doc_space`).
- `/// ...` produces `TokenKind::DocComment` **only when not starting with `////`** (`////` is treated as a regular line comment and discarded).
- Nestable `/* ... */` block comments track nesting depth; if a block comment spans at least one `\n` or `\r`, it emits a `TokenKind::Newline` token so multi-line block comments act as ASI statement terminators. Unterminated block comments emit `E_UNTERMINATED_COMMENT`.

**Backslash dual role** ([lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L80-L97)):
A `\` followed by optional horizontal whitespace (`' ' | '\t'`) and a line break (`\r\n` or `\n`) is consumed as an explicit line continuation (emitting no token). Otherwise, the lexer rewinds to immediately after `\` and emits `TokenKind::Backslash` for row-lacks constraints (`r \ {debug}`).

---

## Lexer Mechanisms & State Machines (`lexer.rs`)

### 1. Explicit Mode Stack for Nested `{expr}` String Interpolation

`Lexer::interp_brace_stack`, `lex_string_start`, `lex_string_continuation`, `{`/`}` arms — [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L35-L44), [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L321-L343), [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L591-L666).

Instead of re-invoking a sub-lexer on raw string slices, the lexer maintains an explicit stack `interp_brace_stack: list[tuple[int, int]]` storing `(nested_brace_depth, string_lit_start_offset)` for every enclosing interpolated string.

```mermaid
stateDiagram-v2
    [*] --> Normal
    Normal --> StringLit: opening quote
    StringLit --> Normal: closing quote -> emit StrLit
    StringLit --> Normal: unescaped LBrace -> push (0, start), emit InterpStart
    Normal --> Normal: LBrace with stack non-empty -> top.depth += 1, emit LBrace
    Normal --> Normal: RBrace with top.depth > 0 -> top.depth -= 1, emit RBrace
    Normal --> StringCont: RBrace with top.depth == 0 -> pop (0, lit_start)
    StringCont --> Normal: closing quote -> emit InterpEnd
    StringCont --> Normal: unescaped LBrace -> push (0, lit_start), emit InterpMid
```

```python
# Lexer string interpolation state transitions — lexer.rs#L321-L343, #L591-L666
def handle_lbrace(lexer: Lexer, start: int, tokens: list[Token]) -> None:
    lexer.bump()
    if lexer.interp_brace_stack:
        depth, lit_start = lexer.interp_brace_stack[-1]
        lexer.interp_brace_stack[-1] = (depth + 1, lit_start)
    tokens.append(Token(TokenKind.LBrace, lexer.span(start)))

def handle_rbrace(lexer: Lexer, start: int, tokens: list[Token]) -> None:
    lexer.bump()
    if lexer.interp_brace_stack:
        depth, lit_start = lexer.interp_brace_stack[-1]
        if depth > 0:
            lexer.interp_brace_stack[-1] = (depth - 1, lit_start)
            tokens.append(Token(TokenKind.RBrace, lexer.span(start)))
        else:
            lexer.interp_brace_stack.pop()
            lex_string_continuation(lexer, start, lit_start, tokens)
    else:
        tokens.append(Token(TokenKind.RBrace, lexer.span(start)))

def lex_string_continuation(lexer: Lexer, seg_start: int, lit_start: int, tokens: list[Token]) -> None:
    buf = []
    while True:
        match lexer.bump():
            case '"':
                tokens.append(Token(TokenKind.InterpEnd("".join(buf)), lexer.span(seg_start)))
                return
            case '{':
                lexer.interp_brace_stack.append((0, lit_start))
                tokens.append(Token(TokenKind.InterpMid("".join(buf)), lexer.span(seg_start)))
                return
            case '\\':
                if (ch := lex_escape(lexer, lit_start)) is not None:
                    buf.append(ch)
            case '\r':
                if lexer.peek() == '\n':
                    lexer.bump()
                buf.append('\n')  # CRLF / CR normalized to LF inside strings
            case c if c is not None:
                buf.append(c)
            case None:
                lexer.diags.error("E_UNTERMINATED_STRING", "unterminated string literal", lexer.span(lit_start))
                tokens.append(Token(TokenKind.InterpEnd("".join(buf)), lexer.span(seg_start)))
                return
```

Key properties of this design:
- **Arbitrary nesting:** `"a {"b {x + 1}"}"` pushes a second `(0, inner_start)` entry; nested block expressions `"v={ { let t = 2\n t * 3 } }"` increment and decrement `depth` without prematurely closing the interpolation.
- **Literal braces:** `\{` escapes an opening brace; bare `}` inside literal string text is a normal character (never special outside interpolation mode).
- **EOF cleanup:** At EOF, any entries remaining on `interp_brace_stack` emit `E_UNTERMINATED_STRING` anchored at their saved `lit_start` ([lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L352-L359)).
- **Escape & `b"..."` rules** ([lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L669-L779), [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L831-L923)):
  - `Str` / `Char`: `\xHH` is restricted to ASCII `0x00..=0x7F`; `\u{1..6 hex}` validates Unicode scalar values via `char::from_u32`, rejecting surrogates (`U+D800..=U+DFFF`) and `> U+10FFFF` with `E_INVALID_UNICODE_SCALAR`.
  - `b"..."` bytes literals disable interpolation entirely, allow full `\x00..=\xFF`, reject raw non-ASCII characters with `E_INVALID_BYTES_CHAR`, and reject `\u{...}` with `E_INVALID_ESCAPE`.

### 2. `after_dot` Tuple Index Scanning & Numeric Literals

`Lexer::lex_number` — [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L170-L176), [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L451-L556).

> [!IMPORTANT]
> **Preventing `pair.0.1` from lexing as `pair` `.` `0.1`:** When scanning a digit `'0'..='9'`, the lexer inspects the immediately preceding raw token:
> `after_dot = matches!(tokens.last().map(|t| &t.kind), Some(TokenKind::Dot | TokenKind::QDot))`.
> When `after_dot` is `true`, `lex_number` disables radix prefixes (`0x`/`0b`/`0o`), fractional `.digit` scanning, and scientific `e`/`E` exponents so nested tuple projections like `pair.0.1` and `x?.0.1` tokenize as separate `IntLit(0)` and `IntLit(1)` tokens.

Even when `after_dot` is `false`, a `.` following integer digits starts a float fraction **only if `peek_second()` is an ASCII digit**. This ensures:
- `0..10` lexes as `IntLit(0)`, `DotDot`, `IntLit(10)` (range).
- `42.trunc_to_i32()` lexes as `IntLit(42)`, `Dot`, `Ident("trunc_to_i32")` (UFCS method call on integer literal).

Underscores `_` are stripped from integer, radix, fractional, and exponent digit runs. Float overflow/non-finite values emit `E_INVALID_NUMBER`; `u128` overflow emits `E_INT_LITERAL_OVERFLOW`.

### 3. §2.2 ASI / Newline Suppression State Machine (`filter_newlines`)

`lexer::filter_newlines` — [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L934-L1042), `TokenKind::continues_line_after` & `continues_line_before` — [token.rs](../../../crates/bf-syntax/src/token.rs#L112-L147).

```python
class Delim(Enum):
    PAREN = 1
    BRACKET = 2
    BRACE = 3
    INTERP = 4

CONTINUES_AFTER = {
    Plus, Minus, Star, Slash, Percent,
    EqEq, BangEq, Lt, LtEq, Gt, GtEq,
    KwAnd, KwOr, QQ, DotDotEq,
    Comma, Eq, Arrow, FatArrow, Colon, Pipe, Backslash,
    LParen, LBracket, LBrace,
}
# Note: DotDot (`..`) is deliberately EXCLUDED so open-ended `a..` terminates at EOL.
# DotDotEq (`..=`) IS included because inclusive ranges always require an upper bound.

CONTINUES_BEFORE = {Dot, QDot}

def filter_newlines(raw: list[Token]) -> list[Token]:
    out: list[Token] = []
    stack: list[Delim] = []

    for i, tok in enumerate(raw):
        match tok.kind:
            case LParen:      stack.append(Delim.PAREN);   out.append(tok)
            case RParen:
                if stack and stack[-1] == Delim.PAREN:   stack.pop()
                out.append(tok)
            case LBracket:    stack.append(Delim.BRACKET); out.append(tok)
            case RBracket:
                if stack and stack[-1] == Delim.BRACKET: stack.pop()
                out.append(tok)
            case LBrace:      stack.append(Delim.BRACE);   out.append(tok)
            case RBrace:
                if stack and stack[-1] == Delim.BRACE:   stack.pop()
                out.append(tok)
            case InterpStart: stack.append(Delim.INTERP);  out.append(tok)
            case InterpMid:   out.append(tok)  # stays inside Delim.INTERP
            case InterpEnd:
                if stack and stack[-1] == Delim.INTERP:  stack.pop()
                out.append(tok)
            case Newline:
                # Rule 1: Suppress inside (...), [...], or direct {expr} interpolation.
                # A `{ ... }` block inside an interpolation pushes Delim.BRACE on top,
                # restoring statement-terminating newlines inside that block.
                if stack and stack[-1] in (Delim.PAREN, Delim.BRACKET, Delim.INTERP):
                    continue
                # Collapse consecutive newlines and drop leading newlines.
                if not out or out[-1].kind == Newline:
                    continue
                # Rule 2: Suppress after trailing binary op / delimiter / `=`, `->`, `=>`, etc.
                if out[-1].kind in CONTINUES_AFTER:
                    continue
                # Rule 3: Suppress before leading `.` or `?.` (look ahead past extra Newlines).
                next_non_nl = next((t for t in raw[i + 1:] if t.kind != Newline), None)
                if next_non_nl is not None and next_non_nl.kind in CONTINUES_BEFORE:
                    continue
                # Preserve Newline before `(` and `[` so `foo()\n(1 + 2)` is two statements.
                out.append(tok)
            case _:
                out.append(tok)
    return out
```

### 4. Contextual `.spawn` / `::spawn` Re-Lexing

`lexer::lex` — [lexer.rs](../../../crates/bf-syntax/src/lexer.rs#L8-L20):

```python
def lex(db: SourceDb, file: SourceId, diags: DiagnosticBag) -> list[Token]:
    raw = lex_raw(db, file, diags)
    tokens = filter_newlines(raw)
    # `proc.spawn(...)` and `std::proc::spawn(...)` use keyword `spawn` as a member name.
    for i in range(1, len(tokens)):
        if tokens[i - 1].kind in (TokenKind.Dot, TokenKind.ColonColon) and tokens[i].kind == TokenKind.KwSpawn:
            tokens[i].kind = TokenKind.Ident("spawn")
    return tokens
```

> [!IMPORTANT]
> **Pass ordering invariant:** Contextual `.spawn` rewriting runs **after** `filter_newlines`, not inside `lex_raw`. Because Rule 3 removes newlines before `.`, a fluent multiline call like `proc\n    .spawn()` still has `Dot` directly adjacent to `KwSpawn` when the rewrite executes. (Note: `?.spawn` is not rewritten; only `.` and `::`.)

---

## Core AST Data Structures (`ast.rs`)

Core AST layout — [ast.rs](../../../crates/bf-syntax/src/ast.rs#L7-L652):

```python
@dataclass
class Program:
    module_docs: list[str]
    items: list[Item]

# Item union
type Item = (
    InterfaceDecl | ImplDecl | UseDecl | TypeDecl | AliasDecl | ConstDecl | FnDecl
)

# TypeParam union (bracketed generic parameters `[T: Bound, r \ {f}, const N: usize]`)
@dataclass class TypeParamType:  name: Spanned[str]; bounds: list[TypeExpr]; span: Span
@dataclass class TypeParamRow:   name: Spanned[str]; lacks: list[Spanned[str]]; span: Span
@dataclass class TypeParamConst: name: Spanned[str]; ty: TypeExpr; span: Span
type TypeParam = TypeParamType | TypeParamRow | TypeParamConst

@dataclass
class Foreign:
    abi: str                  # "C" or "rust"
    source: str | None        # crate/bridge path for `extern "rust" from "..."`
    export: bool              # True for `pub extern "C" fn ...`, False for `extern ... { ... }`

@dataclass
class EffectSpec:
    explicit_tags: list[Spanned[str]] | None  # None = `effect` (inferred); Some = `effect<io, ...>`
    span: Span

@dataclass
class FnDecl:
    foreign: Foreign | None
    refs: list[int]                           # 0-based param indices declared with `ref`
    signature_only: bool                      # True for interface stubs & extern imports
    docs: list[str]
    is_pub: bool
    effect: EffectSpec | None
    assoc_type: list[Spanned[str]] | None     # e.g. `Matrix` or `mod::Type` in `fn Type.zeros`
    name: Spanned[str]
    type_params: list[TypeParam]
    params: list[Param]
    ret_type: TypeExpr | None
    body: Block                               # empty dummy block if signature_only
    span: Span

@dataclass
class TypeDecl:
    repr_c: bool
    docs: list[str]
    is_pub: bool
    is_opaque: bool
    name: Spanned[str]
    type_params: list[TypeParam]
    body: TypeExpr
    span: Span

@dataclass
class InterfaceDecl:
    docs: list[str]
    is_pub: bool
    name: Spanned[str]
    type_params: list[TypeParam]
    supers: list[TypeExpr]
    associated: list[tuple[Spanned[str], list[TypeExpr]]]  # (AssocTypeName, bounds)
    methods: list[FnDecl]
    span: Span

@dataclass
class ImplDecl:
    type_params: list[TypeParam]
    interface: TypeExpr
    target: TypeExpr
    associated: list[tuple[Spanned[str], TypeExpr]]        # (AssocTypeName, concrete_ty)
    methods: list[FnDecl]
    span: Span

# TypeArg union inside `[...]`
@dataclass class TypeArgType:      ty: TypeExpr
@dataclass class TypeArgConst:     expr: ConstExpr
@dataclass class TypeArgEffectRow: tags: list[Spanned[str]]; span: Span
type TypeArg = TypeArgType | TypeArgConst | TypeArgEffectRow

# TypeExprKind variants (ast.rs#L225-L258)
# Dyn(bounds) | Named(path, args) | Unit | Tuple(elems) | Array(elem, len: ConstExpr)
# Record(fields: list[RecordTypeField], tail: Spanned[str] | None)
# Nullable(inner) | Variant(arms: list[VariantTypeArm], tail: Spanned[str] | None)
# Fn(inout: bool, effect: EffectSpec | None, params: list[TypeExpr], ret: TypeExpr | None)

# ConstExprKind variants (ast.rs#L168-L180)
# IntLit(u128) | Path(list[str]) | Unary(UnaryOp, ConstExpr) | Binary(BinaryOp, ConstExpr, ConstExpr)

@dataclass
class Block:
    stmts: list[Stmt]
    tail_expr: Expr | None  # final StmtKind::Expr without trailing `;`
    span: Span

@dataclass
class Place:
    base: Spanned[str]
    projections: list[PlaceProj]  # Field(Spanned[str]) | TupleIndex(Spanned[int]) | Index(Expr)
    span: Span

# StmtKind variants (ast.rs#L298-L327)
# Let(is_mut, pattern, ty, value) | Assign(target: Place, value)
# While(cond, body) | WhileLet(pattern, scrutinee, body) | For(pattern, iter, body) | Expr(expr)

# ExprKind variants (ast.rs#L379-L561)
# Literals: IntLit | FloatLit | BoolLit | CharLit | StrLit | BytesLit | InterpStr(list[InterpPart]) | NullLit | UnitLit
# Names/Ctors: Ident | Path | TypeRef(path, type_args) | Tag(name, args)
# Aggregates: TupleLit | ArrayLit | ArrayRepeat(elem, count: ConstExpr) | RecordLit(base, fields) | NominalRecordLit(path, type_args, base, fields)
# Ops: Unary | Binary | Coalesce | Range(start, end, inclusive) | Index | Try
# Calls/Access: Call(callee, type_args, args) | MethodCall | FieldAccess | TupleIndex | OptFieldAccess | OptTupleIndex | OptMethodCall
# Control/Concurrency: Spawn(fallible, inbox, capacity, body) | Closure(effect, params, ret_type, body)
#                      Block | If | IfLet | Match(scrutinee, arms) | Loop | Break | Continue | Return

# PatternKind variants (ast.rs#L583-L652)
# Wildcard | Binding(is_mut, name) | IntLit(neg, val) | FloatLit(neg, val) | BoolLit | CharLit | StrLit | NullLit | UnitLit
# ConstPath(path) | Tag(name, args) | NominalTuple(path, args) | NominalRecord(path, fields, has_rest)
# Record(fields, has_rest) | Tuple(elems) | Array(elems, rest: Option<Option<Spanned<str>>>) | Or(pats)
```

`ast::format_program` ([ast.rs](../../../crates/bf-syntax/src/ast.rs#L656-L1638)) renders a deterministic canonical text dump of any `Program` (with an optional function-name filter for `bf dump ast`).

---

## Parser Architecture & Algorithms (`parser.rs`)

### 1. Flat 7-Level Expression Precedence Hierarchy

Blowfish intentionally avoids a deep C-style precedence table (no bitwise operators, no assignment expressions). `parser.rs` implements the flat 7-level hierarchy via layered recursive-descent functions ([parser.rs](../../../crates/bf-syntax/src/parser.rs#L1351-L1673)):

| Level | Function | Operators | Associativity / Error Rule |
|---|---|---|---|
| **7 (lowest)** | `parse_range` ([L1356](../../../crates/bf-syntax/src/parser.rs#L1356-L1414)) | `..`, `..=` (prefix, infix, open-ended, bare `..`) | **Non-associative** (`0..5..10` → `E_NON_ASSOC_RANGE`); `..=` requires upper bound (`0..=` → `E_PARSE_RANGE`) |
| **6** | `parse_coalesce` ([L1443](../../../crates/bf-syntax/src/parser.rs#L1443-L1459)) | `??` | **Right-associative** (`a ?? b ?? c` = `a ?? (b ?? c)`) |
| **5** | `parse_logic` ([L1463](../../../crates/bf-syntax/src/parser.rs#L1463-L1498)) | `and`, `or` | **Left-associative**, homogeneous chains only; unparenthesized mixing (`a and b or c`) emits `E_MIXED_LOGIC_OP` |
| **4** | `parse_cmp` ([L1501](../../../crates/bf-syntax/src/parser.rs#L1501-L1538)) | `==`, `!=`, `<`, `<=`, `>`, `>=` | **Strictly non-associative** (`a < b < c` → `E_NON_ASSOC_CMP`) |
| **3** | `parse_add` ([L1552](../../../crates/bf-syntax/src/parser.rs#L1552-L1573)) | `+`, `-` | **Left-associative** |
| **2** | `parse_mul` ([L1576](../../../crates/bf-syntax/src/parser.rs#L1576-L1598)) | `*`, `/`, `%` | **Left-associative** |
| **1a** | `parse_unary` ([L1601](../../../crates/bf-syntax/src/parser.rs#L1601-L1630)) | prefix `-`, `not` | Right-recursive |
| **1b (highest)** | `parse_postfix` ([L1634](../../../crates/bf-syntax/src/parser.rs#L1634-L1673)) | `.f`, `.0`, `.m[T](a)`, `?.f`, `?.0`, `?.m[T](a)`, `[T](a)`, `(a)`, `[i]`, `?` | Left-associative loop; **never skips `Newline`** before `(` or `[` |

```python
# Level 5 (`and`/`or` anti-footgun) & Level 4 (non-associative comparisons) — parser.rs#L1463-L1538
def parse_logic(p: Parser) -> Expr:
    lhs = parse_cmp(p)
    chain_op: BinaryOp | None = None
    while p.kind() in (TokenKind.KwAnd, TokenKind.KwOr):
        op = BinaryOp.AND if p.kind() == TokenKind.KwAnd else BinaryOp.OR
        op_span = p.bump().span
        if chain_op is not None and chain_op != op:
            p.diags.error("E_MIXED_LOGIC_OP", "mixing `and` and `or` without parentheses is disallowed", op_span)
        elif chain_op is None:
            chain_op = op
        rhs = parse_cmp(p)
        lhs = Expr(Binary(op, lhs, rhs), lhs.span.merge(rhs.span))
    return lhs

def parse_cmp(p: Parser) -> Expr:
    lhs = parse_add(p)
    if (op := p.peek_cmp_op()) is None:
        return lhs
    p.bump()
    rhs = parse_add(p)
    expr = Expr(Binary(op, lhs, rhs), lhs.span.merge(rhs.span))
    # Consume any extra chained comparisons so parsing recovers cleanly while reporting every violation.
    while (extra_op := p.peek_cmp_op()) is not None:
        op_span = p.bump().span
        p.diags.error("E_NON_ASSOC_CMP", "comparison operators are non-associative", op_span)
        extra_rhs = parse_add(p)
        expr = Expr(Binary(extra_op, expr, extra_rhs), expr.span.merge(extra_rhs.span))
    return expr
```

### 2. Bounded Lookahead Disambiguators

Because Blowfish uses `[...]` for generics, array literals, and indexing, and `{...}` for both blocks and anonymous record literals, `parser.rs` uses five explicit lookahead helpers:

#### A. Anonymous Record Literal vs. Block (`looks_like_record_lit`)
`Parser::looks_like_record_lit` — [parser.rs](../../../crates/bf-syntax/src/parser.rs#L1755-L1801):
- **Empty `{}` is ALWAYS a block** evaluating to `Unit` (only nominal record literals like `Config {}` allow empty braces when all fields are optional).
- Skips newlines after `{`, then inspects the next tokens:
  1. `Ident` followed immediately by `Colon` → record literal (`{ a: 1 }`).
  2. `DotDot` → scans forward tracking nested delimiter depth (`()`, `[]`, `{}`); returns `True` **iff** a depth-0 `Comma` is seen before the matching `}` (distinguishing record update `{ ..base, a: 2 }` from a block returning a range `{ ..10 }` or `{ .. }`).
  3. Anything else → block expression.

```python
# Parser::looks_like_record_lit — parser.rs#L1755-L1801
def looks_like_record_lit(p: Parser) -> bool:
    if p.kind() != TokenKind.LBrace:
        return False
    idx = p.pos + 1
    while idx < len(p.tokens) and p.tokens[idx].kind == TokenKind.Newline:
        idx += 1
    match token_kind_at(p, idx):
        case TokenKind.Ident:
            return token_kind_at(p, idx + 1) == TokenKind.Colon
        case TokenKind.DotDot:
            depth = 0
            idx += 1
            while idx < len(p.tokens):
                match p.tokens[idx].kind:
                    case LParen | LBracket | LBrace: depth += 1
                    case RParen | RBracket | RBrace:
                        if depth == 0:
                            return False
                        depth -= 1
                    case Comma if depth == 0:
                        return True
                    case Eof:
                        return False
                idx += 1
            return False
        case _:
            return False
```

#### B. Generic Call vs. Indexing (`looks_like_type_args_call`, `_dot`, `_brace`)
`Parser::looks_like_type_args_call` ([L1677-L1700](../../../crates/bf-syntax/src/parser.rs#L1677-L1700)), `looks_like_type_args_dot` ([L1703-L1726](../../../crates/bf-syntax/src/parser.rs#L1703-L1726)), `looks_like_type_args_brace` ([L1729-L1752](../../../crates/bf-syntax/src/parser.rs#L1729-L1752)):
- All three scan forward from `[` counting balanced `[` / `]` depth until `depth == 0`, then check the single token immediately after the matching `]`:
  - Followed by `(` → generic function/method call (`foo[T](args)`, `x.m[T](args)`), rather than `ExprKind::Index` (`arr[i]`).
  - Followed by `.` → parameterized `TypeRef` for associated function calls (`Matrix[Int, 2, 3].zeros()`).
  - Followed by `{` → parameterized `NominalRecordLit` (`Box[Int] { val: 1 }`).

#### C. Const Generic Arg vs. Type Arg (`looks_like_const_type_arg`)
`Parser::looks_like_const_type_arg` & `parse_type_arg` — [parser.rs](../../../crates/bf-syntax/src/parser.rs#L1928-L2015):
Inside `[...]`:
1. Leading `<` → `TypeArg::EffectRow` (`<io, net>`).
2. `IntLit` or leading `-` → `TypeArg::Const`.
3. `(` → scans inside parens: returns `True` if it immediately sees `IntLit`/`-`, encounters any arithmetic op (`+`, `-`, `*`, `/`, `%`), or is followed by an arithmetic op after `)`; returns `False` if it hits a depth-1 `,` (indicating a tuple type `(Int, Str)`).
4. `Ident` / `PascalIdent` path → skips `::seg` segments and returns `True` iff followed by an arithmetic op (`N + 1`, `mod::LEN * 2`).

> [!IMPORTANT]
> **Bare const generic identifiers:** A single un-operated identifier like `R` in `Matrix[Int, R, C]` returns `False` from `looks_like_const_type_arg` and parses as `TypeArg::Type(Named { path: ["R"], args: [] })`. Stage 2 (`bf-types`) reinterprets `TypeArg::Type` into a const parameter when the corresponding `TypeParam` is `TypeParam::Const`.

#### D. Associated Function Declaration (`looks_like_assoc_fn_path`)
`Parser::looks_like_assoc_fn_path` — [parser.rs](../../../crates/bf-syntax/src/parser.rs#L761-L783):
In `parse_fn`, recognizes `fn Type.func(...)` and `fn mod::Type.func(...)` by checking for `PascalIdent` or scanning `(Ident | PascalIdent) (:: (Ident | PascalIdent))* .`.

### 3. `in_header_expr` Restriction in Control-Flow Headers

`Parser::in_header_expr` & `parse_header_expr` — [parser.rs](../../../crates/bf-syntax/src/parser.rs#L28-L31), [L1342-L1348](../../../crates/bf-syntax/src/parser.rs#L1342-L1348), [L1416-L1426](../../../crates/bf-syntax/src/parser.rs#L1416-L1426), [L2277-L2366](../../../crates/bf-syntax/src/parser.rs#L2277-L2366).

In `if cond { ... }`, `if let pat = scrutinee { ... }`, `while cond { ... }`, `while let pat = scrutinee { ... }`, `for pat in iter { ... }`, and `match scrutinee { ... }`, the header expression is parsed with `self.in_header_expr = true`. This flag suppresses two `{`-consuming ambiguities:
1. **`starts_range_endpoint`:** A bare `{` cannot start the upper bound of an open-ended range (`for i in 0.. { ... }`).
2. **Nominal record literals in `parse_primary`:** Neither `Type { ... }` nor `Type[T] { ... }` (for both `PascalIdent` and `mod::Type` paths) is parsed as a `NominalRecordLit`, so `if Flag { ... }` parses `Flag` as the condition and `{ ... }` as `then_block`.

`in_header_expr` is **saved and reset to `false`** inside any delimiting construct nested within the header:
- Parenthesized expressions / tuples (`( ... )`)
- Call argument lists (`parse_call_arg_list`, `parse_expr_arg_list`)
- Array literals / repeat expressions (`[ ... ]`)
- Anonymous record literals (`{ a: 1 }`)
- Nested blocks (`parse_block`)

This allows `if (Config { host: "x" }) == cfg { ... }` and `if check(fn(k) { Matrix { rows: ... } }) { ... }` to parse unambiguously.

### 4. Statement Termination, Assignment-Only Places & Subtle Grammar Rules

- **Block tail expressions & statement separation** (`parse_block`, [parser.rs](../../../crates/bf-syntax/src/parser.rs#L1185-L1242)):
  - The final statement before `}` becomes `block.tail_expr` iff it is `StmtKind::Expr(expr)` and was **not** followed by `;` (a trailing newline before `}` still yields a tail expression).
  - Consecutive statements must be separated by `Newline` or `Semi`, **except** when `stmt_ends_with_block(&stmt)` ([L3133-L3148](../../../crates/bf-syntax/src/parser.rs#L3133-L3148)) is true (`while`, `while let`, `for`, `block`, `loop`, `match`, or `if`/`if let` whose `else` chain ends in a block). Missing separators emit `E_PARSE_STMT_SEP`.
- **No assignment-as-expression** (`parse_stmt` [L1314-L1337](../../../crates/bf-syntax/src/parser.rs#L1314-L1337), `expr_to_place` [L3105-L3131](../../../crates/bf-syntax/src/parser.rs#L3105-L3131)):
  - `=` is checked only at statement level after `parse_expr()`. `expr_to_place` unwinds postfix `FieldAccess`, `TupleIndex`, and `Index` chains down to a root `ExprKind::Ident`, reversing the projections into `Place`. Any other LHS (e.g., `foo() = 1` or `x?.a = 1`) emits `E_ASSIGN_TARGET`.
- **`return` / `break` newline termination** ([L2529-L2559](../../../crates/bf-syntax/src/parser.rs#L2529-L2559)):
  - Checks `starts_expr()` before parsing an optional value; because `TokenKind::Newline` is not in `starts_expr()`, `return\nlet x = 1` parses `Return { value: None }`.
- **Multiline `else` rollback** (`parse_optional_else`, [L2663-L2684](../../../crates/bf-syntax/src/parser.rs#L2663-L2684)):
  - Saves `self.pos`, skips newlines to check for `KwElse`, and restores `self.pos = saved` if absent so the separator newline before the next statement is preserved.
- **Nullable `T??` splitting** (`parse_type_expr`, [L785-L809](../../../crates/bf-syntax/src/parser.rs#L785-L809)):
  - Because `??` lexes as a single `TokenKind::QQ`, `parse_type_expr` explicitly accepts `QQ` and wraps `Nullable(Nullable(ty))` for idempotent flattening in Stage 2.
- **Foreign declarations** (`parse_extern`, [L179-L246](../../../crates/bf-syntax/src/parser.rs#L179-L246)):
  - Validates `(abi, export, source.is_some())` against `("C", _, false) | ("rust", false, true)` (otherwise `E_FFI_ABI`).
  - `pub extern "C" fn ...` parses a single exported function with body.
  - `extern "C" { ... }` and `extern "rust" from "crate" { ... }` parse signature-only imports (`E_FFI_BODY` if a body is present) and **automatically attach `EffectSpec { explicit_tags: None }`** if no `effect` keyword was written on the import signature.
- **`repr(C)` & `impl` visibility** ([L268-L281](../../../crates/bf-syntax/src/parser.rs#L268-L281), [L315](../../../crates/bf-syntax/src/parser.rs#L315)):
  - `pub` may appear either before or after `repr(C)` (`is_pub |= ...`). Only `C` is accepted (`E_REPR_C`).
  - `impl` blocks reject `pub` (guarded by `TokenKind::KwImpl if !is_pub`).

### 5. Error Recovery

- **Top-level recovery (`recover_item`, [parser.rs](../../../crates/bf-syntax/src/parser.rs#L248-L264)):** When `parse_item` or `parse_extern` returns `None`, advances tokens until reaching `KwFn`, `KwEffect`, `KwPub`, `KwUse`, `KwType`, `KwOpaque`, `KwAlias`, `KwConst`, or `Eof`.
- **Statement-level recovery (`recover_stmt`, [parser.rs](../../../crates/bf-syntax/src/parser.rs#L1244-L1251)):** Inside `parse_block`, advances until `Newline`, `Semi`, `RBrace`, or `Eof`.
- **Progress guarantee:** `parse_item` ([L364](../../../crates/bf-syntax/src/parser.rs#L364)) and `parse_primary` ([L2557](../../../crates/bf-syntax/src/parser.rs#L2557)) consume at least one token on unexpected input before returning `None` to prevent infinite recovery loops.

> [!WARNING]
> **Recovery sync-set gap:** `recover_item` ([parser.rs](../../../crates/bf-syntax/src/parser.rs#L248-L264)) does not currently include `KwInterface`, `KwImpl`, or `KwExtern` in its synchronization token list, so a syntax error immediately preceding a private `interface`, `impl`, or `extern` block will skip past that declaration until the next recognized item keyword or `Eof`.
