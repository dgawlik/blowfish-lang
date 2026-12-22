/**
 * @module indexer
 *
 * Fast, fault-tolerant lexical scanner and structural indexer for Blowfish
 * (`.bf`) source files.
 *
 * Rather than running a full parser on every keystroke, the language server
 * builds a {@link Source} instance containing balanced tokens, UTF-16 comment
 * spans, doc comments, imports, declarations, and lexical scopes. Callers in
 * `Workspace`, `Analyzer`, and `Features` query this index directly for
 * completions, hover docs, go-to-definition, and dependency snapshotting.
 */

import { CompletionItemKind as Kind } from "vscode-languageserver/node";
import { TextDocument } from "vscode-languageserver-textdocument";

/** Matches a valid Blowfish Unicode identifier (excluding `#`-prefixed variant tags). */
export const identifier = /^[_\p{ID_Start}][_\p{ID_Continue}]*$/u;

/**
 * A single lexed token produced by {@link Source}.
 *
 * Offsets are UTF-16 code-unit positions matching LSP and {@link TextDocument}.
 */
export interface Token {
  /** Raw source slice for this token. */
  text: string;
  /** Inclusive UTF-16 start offset in the document. */
  start: number;
  /** Exclusive UTF-16 end offset in the document. */
  end: number;
  /** Zero-based starting line number of the token. */
  line: number;
  /** Doc comment lines immediately preceding this token, joined with `\n`. */
  docs: string;
  /** Token index of the innermost enclosing `{` brace, or `-1` at top level. */
  scope: number;
  /** Token index of the matching delimiter for `()`, `[]`, and `{}`, if balanced. */
  pair?: number;
}

/**
 * Unified symbol descriptor for declarations, locals, fields, and synthetic
 * module or expression-result bindings across the language server.
 *
 * Fields are populated selectively depending on `kind` and whether the binding
 * originated from {@link Source}, `Workspace`, or `Features`.
 */
export interface Binding {
  /** Unqualified identifier name as bound in scope (or `""` for anonymous values). */
  name: string;
  /** Token index of the binding's identifier in `file`, or `-1` for synthetic bindings. */
  at: number;
  /** LSP symbol classification used for completions and lookup rules. */
  kind: Kind;
  /** Normalized single-line declaration signature rendered in hover cards. */
  signature: string;
  /** Extracted doc comment text attached to this binding. */
  docs: string;
  /** Source file that owns this binding. */
  file: Source;
  /** Whether the declaration is exported with `pub` (or belongs to a public impl/interface). */
  pub?: boolean;
  /** Whether a type declaration is marked `opaque` (hiding fields outside its declaring file). */
  opaque?: boolean;
  /** Owning type or interface name for associated functions and methods. */
  owner?: string;
  /** Interface name when a method is defined inside an `impl Iface for Type` block. */
  iface?: string;
  /** True for owner methods that do not take a `self` or `mut self` parameter. */
  static?: boolean;
  /** Explicit type annotation, alias target, or function return type text. */
  type?: string;
  /** Declared generic type parameter names (e.g. `["T", "U"]`). */
  params?: string[];
  /** Trailing token index of an initializer or implicit return expression for lazy type lookup. */
  expr?: number;
  /** Inclusive starting token index where a local binding is visible. */
  from?: number;
  /** Inclusive ending token index where a local binding is visible. */
  until?: number;
  /** Target directory or `.bf` file path for namespace/module bindings. */
  module?: string;
  /** Structural or declared record fields attached to a type or variable binding. */
  fields?: Binding[];
  /** True for `for x in iter` loop variables whose type is the element type of `expr`. */
  element?: boolean;
  /** First parameter type text for free functions, enabling receiver-style method lookup. */
  receiver?: string;
}

/**
 * Represents a single imported name from a Blowfish `use` statement, including
 * individual entries expanded from braced groups such as `use foo::{a, b as c}`.
 */
export interface Import {
  /** Qualified module/item path segments (omitting `::` separators). */
  path: string[];
  /** Local identifier introduced by the import (after `as` if aliased). */
  alias: string;
  /** Token index of the bound alias or trailing identifier in the source file. */
  at: number;
  /** Whether the `use` statement is a `pub use` re-export. */
  pub: boolean;
  /** Doc comment attached to the leading `pub`/`use` token. */
  docs: string;
}

/**
 * Tokenizer pattern covering comments, string/byte-string/char openers,
 * identifiers and `#`-prefixed variant tags, numeric literals (hex, binary,
 * decimal, scientific with `_` separators), multi-character Blowfish operators,
 * and fallback single non-whitespace characters.
 */
const lexeme =
  /(?:\/\/[^\r\n]*|\/\*|b?"|'|#?[_\p{ID_Start}][_\p{ID_Continue}]*|0[xX][\da-fA-F_]+|0[bB][01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?|::|->|=>|\?\.|\?\?|\.\.=?|==|!=|<=|>=|[^\s])/gu;

/** Maps each closing delimiter to its matching opening delimiter. */
const closing: Record<string, string> = { ")": "(", "]": "[", "}": "{" };

/**
 * Indexed lexical representation of a single Blowfish source document.
 *
 * Construction eagerly scans `doc` into balanced {@link Token}s and extracts
 * top-level declarations, imports, methods, interface implementations, and
 * lexical locals. Incomplete delimiters remain open at EOF so editing a call
 * or function body does not erase its enclosing scope.
 */
// Keep UTF-16 offsets throughout. Incomplete delimiters stay open at EOF so
// editing a call or a function body does not erase its enclosing scope.
export class Source {
  /** All non-comment tokens in source order. */
  tokens: Token[] = [];
  /** UTF-16 `[start, end]` spans for all line and block comments. */
  comments: [number, number][] = [];
  /** Concatenated file-level `//!` module doc comments. */
  moduleDocs = "";
  /** Top-level `type`, `alias`, `interface`, `const`, and free `fn` bindings. */
  globals: Binding[] = [];
  /** Local variable, parameter, loop-variable, and match-arm payload bindings. */
  locals: Binding[] = [];
  /** Expanded `use` imports declared in this file. */
  imports: Import[] = [];
  /** Associated functions and methods declared via `fn Type.name` or inside `interface`/`impl`. */
  methods: Binding[] = [];
  /** Pairs recorded from `impl [T] Iface for Type` blocks in this file. */
  implementations: { name: string; iface: string }[] = [];
  /** Direct lookup from declaration identifier token index to its {@link Binding}. */
  declarations = new Map<number, Binding>();
  /** Snapshot of the document's full UTF-16 text at index time. */
  text: string;

  /**
   * Scans and indexes `doc` synchronously.
   *
   * @param doc - Backing LSP text document used for UTF-16 position conversion.
   * @param path - Filesystem path or virtual URI identifying this source file.
   */
  constructor(
    public doc: TextDocument,
    public path: string,
  ) {
    this.text = doc.getText();
    this.scan();
    this.index();
  }

  /**
   * Returns the raw text of token `i`, or `""` if `i` is out of bounds.
   *
   * @param i - Token index.
   */
  word(i: number) {
    return this.tokens[i]?.text ?? "";
  }

  /**
   * Returns the token index immediately after token `i`, jumping past the entire
   * delimited group when `i` is paired with a closing delimiter.
   *
   * @param i - Token index (typically an opening delimiter or single token).
   */
  next(i: number) {
    return (this.tokens[i]?.pair ?? i) + 1;
  }

  /**
   * Returns the matching closing delimiter index for `i`, or `tokens.length` if
   * `i` is unmatched or unclosed (keeping EOF-truncated scopes open).
   *
   * @param i - Opening delimiter token index.
   */
  end(i: number) {
    return this.tokens[i]?.pair ?? this.tokens.length;
  }

  /**
   * Extracts source text covering the half-open token range `[a, b)`, collapsing
   * internal whitespace runs to single spaces.
   *
   * @param a - Inclusive starting token index.
   * @param b - Exclusive ending token index.
   * @returns Normalized text slice, or `""` when `b <= a`.
   */
  slice(a: number, b: number) {
    return b <= a
      ? ""
      : this.text
          .slice(this.tokens[a]?.start, this.tokens[b - 1]?.end)
          .replace(/\s+/g, " ")
          .trim();
  }

  /**
   * Finds the index of the last token starting strictly before UTF-16 `offset`
   * using binary search.
   *
   * @param offset - UTF-16 document offset.
   * @returns Token index before `offset`, or `-1` if no token starts earlier.
   */
  before(offset: number) {
    let a = 0,
      b = this.tokens.length;
    while (a < b) {
      const m = (a + b) >> 1;
      if (this.tokens[m].start < offset) a = m + 1;
      else b = m;
    }
    return a - 1;
  }

  /**
   * Lexes `this.text` into `this.tokens` and `this.comments`, pairing
   * delimiters, attaching contiguous leading doc comments, accumulating `//!`
   * module docs, and handling nested block comments and interpolated strings.
   */
  private scan() {
    const s = this.text,
      t = this.tokens,
      stack: number[] = [],
      strings: number[] = [];
    const regex = new RegExp(lexeme);
    let docs: string[] = [],
      last = -2,
      scope = -1;
    const add = (start: number, end: number) => {
      const text = s.slice(start, end),
        line = this.doc.positionAt(start).line;
      // Attach accumulated comments only when contiguous with this token's line.
      const token: Token = {
        text,
        start,
        end,
        line,
        scope,
        docs: line <= last + 1 ? docs.join("\n") : "",
      };
      docs = [];
      if (text === "{" || text === "[" || text === "(") {
        stack.push(t.length);
        if (text === "{") scope = t.length;
      } else if (Object.hasOwn(closing, text)) {
        // Unwind to the nearest matching opener so a missing inner delimiter does
        // not corrupt outer scope pairing.
        let j = stack.length - 1;
        while (j >= 0 && t[stack[j]].text !== closing[text]) j--;
        if (j >= 0) {
          const open = stack[j];
          stack.length = j;
          token.pair = open;
          t[open].pair = t.length;
          scope = t[open].scope;
        }
      }
      t.push(token);
    };
    for (let m; (m = regex.exec(s));) {
      const start = m.index,
        w = m[0];
      let end = regex.lastIndex;
      if (w.startsWith("//") || w === "/*") {
        // Blowfish supports nested /* ... */ block comments.
        if (w === "/*") {
          let depth = 1;
          while (end < s.length && depth) {
            if (s.startsWith("/*", end)) {
              depth++;
              end += 2;
            } else if (s.startsWith("*/", end)) {
              depth--;
              end += 2;
            } else end++;
          }
          regex.lastIndex = end;
        }
        this.comments.push([start, end]);
        const line = this.doc.positionAt(start).line;
        const body = s
          .slice(start, end)
          .replace(/^\/\/[!/]? ?|^\/\*+|\*\/$/g, "")
          .replace(/^\s*\* ?/gm, "")
          .trim();
        // Only standalone comment lines (not trailing inline comments) feed doc blocks.
        if (w.startsWith("//!"))
          this.moduleDocs += (this.moduleDocs ? "\n" : "") + body;
        else if (!t.length || this.doc.positionAt(t.at(-1)!.end).line < line) {
          if (line > last + 1) docs = [];
          docs.push(body);
          last = this.doc.positionAt(end).line;
        }
        continue;
      }
      // Resume scanning the surrounding interpolated string when its `{` closes.
      const resumed = w === "}" && strings.at(-1) === scope;
      if (resumed) {
        strings.pop();
        add(start, end);
      }
      if (resumed || w === '"' || w === 'b"' || w === "'") {
        const quote = w === "'" ? "'" : '"';
        let interpolate = false;
        while (end < s.length) {
          if (s[end] === "\\") {
            end = Math.min(s.length, end + 2);
            continue;
          }
          if (s[end] === quote) {
            end++;
            break;
          }
          // Only regular `"` strings interpolate `{expr}`; byte strings and chars do not.
          if (s[end] === "{" && (w === '"' || resumed)) {
            interpolate = true;
            break;
          }
          // Stop at newlines so an unclosed quote cannot swallow subsequent code.
          if (s[end] === "\n") break;
          end++;
        }
        if (!resumed || end > start + 1) add(resumed ? start + 1 : start, end);
        if (interpolate) {
          strings.push(t.length);
          add(end, end + 1);
          end++;
        }
        regex.lastIndex = end;
      } else add(start, end);
    }
  }

  /**
   * Splits the half-open token range `[a, b)` on top-level commas while skipping
   * balanced nested delimiter groups (generics, tuples, records, argument lists).
   *
   * @param a - Inclusive starting token index.
   * @param b - Exclusive ending token index.
   * @returns Non-empty `[start, end)` token index ranges for each element.
   */
  // Skip complete nested lists, including generic arguments and record types.
  split(a: number, b: number): [number, number][] {
    const parts: [number, number][] = [];
    let start = a;
    for (let i = a; i < b;) {
      if (this.word(i) === ",") {
        if (i > start) parts.push([start, i]);
        start = i + 1;
      }
      i =
        this.tokens[i]?.pair !== undefined && this.tokens[i].pair! > i
          ? this.next(i)
          : i + 1;
    }
    if (start < b) parts.push([start, b]);
    return parts;
  }

  /**
   * Scans forward from `i` to the end of the current logical declaration, clause,
   * or expression, skipping balanced delimiter groups and stopping at `;`, `}`,
   * `,`, `stop`, or a non-continuation newline.
   *
   * Lines starting with `.`, `?.`, or `::`, or following `=`, `->`, `::`, `.`,
   * or `?.`, are treated as continuations of the same expression.
   *
   * @param i - Starting token index.
   * @param stop - Optional delimiter/keyword token text that also terminates the scan.
   * @returns Exclusive ending token index (or `tokens.length` at EOF).
   */
  lineEnd(i: number, stop = "") {
    const t = this.tokens;
    for (let j = i; j < t.length;) {
      const w = this.word(j);
      if (
        w === stop ||
        w === ";" ||
        w === "}" ||
        w === "," ||
        (j > i &&
          t[j].line > this.doc.positionAt(t[j - 1].end).line &&
          ![".", "?.", "::"].includes(w) &&
          !["=", "->", "::", ".", "?."].includes(this.word(j - 1)))
      )
        return j;
      j = t[j].pair !== undefined && t[j].pair! > j ? this.next(j) : j + 1;
    }
    return t.length;
  }

  /**
   * Creates a {@link Binding} for the identifier at `at` and registers it in
   * {@link declarations}.
   *
   * Prefers doc comments attached to the declaration head (`start`) and falls
   * back to comments attached to the identifier token (`at`).
   *
   * @param at - Token index of the declared identifier.
   * @param kind - LSP symbol kind.
   * @param start - Inclusive start token of the signature slice.
   * @param end - Exclusive end token of the signature slice.
   */
  private binding(at: number, kind: Kind, start = at, end = at + 1): Binding {
    const b = {
      name: this.word(at),
      at,
      kind,
      signature: this.slice(start, end),
      docs: this.tokens[start]?.docs || this.tokens[at]?.docs || "",
      file: this,
    };
    this.declarations.set(at, b);
    return b;
  }

  /**
   * Parses record field declarations (`name: Type` or `name?: Type`) inside the
   * `{...}` block starting at token index `a`. Entries without a `:` separator
   * are ignored.
   *
   * @param a - Token index of the opening `{` brace.
   * @returns Array of `Kind.Field` bindings with extracted type text.
   */
  recordFields(a: number): Binding[] {
    return this.split(a + 1, this.end(a)).flatMap(([start, end]) => {
      const colon = start + (this.word(start + 1) === "?" ? 2 : 1);
      if (this.word(colon) !== ":") return [];
      const field = this.binding(start, Kind.Field, start, end);
      field.type = this.slice(colon + 1, end);
      return [field];
    });
  }

  /**
   * Records a local variable binding in `this.locals` when the token at `at` is
   * a valid non-wildcard (`_`) identifier.
   *
   * @param at - Identifier token index.
   * @param start - Inclusive start token of the binding's signature slice.
   * @param end - Exclusive end token of the binding's signature slice.
   * @param from - Inclusive starting token index of the variable's visible scope.
   * @param until - Inclusive ending token index of the variable's visible scope.
   * @param type - Optional explicit type annotation text.
   * @returns The created binding, or `undefined` if `at` is invalid or `_`.
   */
  private local(
    at: number,
    start: number,
    end: number,
    from: number,
    until: number,
    type?: string,
  ) {
    if (!identifier.test(this.word(at)) || this.word(at) === "_") return;
    const b = this.binding(at, Kind.Variable, start, end);
    b.from = from;
    b.until = until;
    b.type = type;
    this.locals.push(b);
    return b;
  }

  /**
   * Performs a single linear pass over `this.tokens` to populate `imports`,
   * `globals`, `methods`, `implementations`, `locals`, and `declarations`.
   *
   * Recognizes Blowfish syntax including:
   * - `use` imports and braced groups (with optional `pub` and `as` aliases).
   * - Top-level `type`, `alias`, `interface`, and `const` declarations (with
   *   optional `pub`, `opaque`, and generic `[T, ...]` parameter lists).
   * - `impl [T] Iface for Type { ... }` blocks.
   * - Free, associated (`fn Type.name`), interface, and impl functions,
   *   including `effect<...> fn` prefixes, `self`/`mut self` receiver detection,
   *   and UFCS receiver types from a free function's first parameter.
   * - `let` / `let mut` bindings, `for x in iter` loop elements, and
   *   `#Variant(a, b) => ...` match-arm payload bindings.
   */
  private index() {
    const w = (i: number) => this.word(i),
      t = this.tokens;
    // Maps the opening `{` token index of an `interface` or `impl ... for ...`
    // body to its owning type name, optional interface name, and default visibility.
    const owners = new Map<
      number,
      { name: string; iface?: string; pub: boolean }
    >();
    for (let i = 0; i < t.length; i++) {
      const kw = w(i),
        scope = t[i].scope;
      // Walk backward over declaration modifiers (`effect<...>`, `effect`, `pub`, `opaque`)
      // so signatures and doc comments start at the full declaration header.
      let start = i;
      if (w(i - 1) === ">" && kw === "fn") {
        let k = i - 1;
        while (k > 0 && w(k) !== "<" && t[k].line === t[i].line) k--;
        if (w(k - 1) === "effect") start = k - 1;
      }
      while (["effect", "pub", "opaque"].includes(w(start - 1))) start--;
      const pub = w(start) === "pub";
      if (kw === "use") {
        let j = i + 1;
        const path: string[] = [];
        while (identifier.test(w(j))) {
          path.push(w(j++));
          if (w(j) !== "::") break;
          j++;
        }
        const add = (at: number, parts: string[]) => {
          const alias = w(at + 1) === "as" ? at + 2 : at;
          if (identifier.test(w(alias)))
            this.imports.push({
              at: alias,
              alias: w(alias),
              path: parts,
              pub,
              docs: t[start].docs,
            });
        };
        if (w(j) === "{") {
          for (const [a] of this.split(j + 1, this.end(j)))
            add(a, [...path, w(a)]);
        } else if (path.length) add(j - 1, path);
      }
      if (
        scope === -1 &&
        ["type", "alias", "interface", "const"].includes(kw) &&
        identifier.test(w(i + 1))
      ) {
        const name = i + 1;
        let j = i + 2;
        const params =
          w(j) === "[" ? this.split(j + 1, this.end(j)).map(([a]) => w(a)) : [];
        if (w(j) === "[") j = this.next(j);
        const end = this.lineEnd(j, kw === "interface" ? "{" : "");
        const b = this.binding(
          name,
          kw === "const"
            ? Kind.Constant
            : kw === "interface"
              ? Kind.Interface
              : Kind.Struct,
          start,
          end,
        );
        b.pub = pub;
        b.params = params;
        b.opaque = w(i - 1) === "opaque";
        if (kw === "interface" && w(end) === "{")
          owners.set(end, { name: b.name, pub });
        if (kw === "const" && w(j) === ":")
          b.type = this.slice(j + 1, this.lineEnd(j + 1, "="));
        if (w(j) === "=") {
          if (w(j + 1) === "{") b.fields = this.recordFields(j + 1);
          else if (kw === "alias") b.type = this.slice(j + 1, end);
        }
        this.globals.push(b);
      }
      if (kw === "impl") {
        const open = this.lineEnd(i + 1, "{");
        // Skip optional generic parameter list `[T, ...]` before the interface name.
        const iface = w(i + 1) === "[" ? this.next(i + 1) : i + 1;
        for (let j = iface; j < open; j++)
          if (w(j) === "for" && w(open) === "{") {
            const implementation = { name: w(j + 1), iface: w(iface) };
            this.implementations.push(implementation);
            owners.set(open, { ...implementation, pub: true });
          }
      }
      if (kw === "fn") {
        const assoc = w(i + 2) === ".";
        const name = assoc ? i + 3 : i + 1;
        let p = w(i + 1) === "(" ? i + 1 : name + 1;
        const generic = p;
        if (w(p) === "[") p = this.next(p);
        if (w(p) !== "(") continue;
        const args = this.split(p + 1, this.end(p));
        const after = this.next(p);
        const ret = w(after) === "->" ? after + 1 : undefined;
        const open = ret !== undefined ? this.lineEnd(ret, "{") : after;
        const owner = owners.get(scope);
        const receiver = assoc ? w(i + 1) : owner?.name;
        if (identifier.test(w(name)) && (scope === -1 || owner)) {
          const b = this.binding(
            name,
            receiver ? Kind.Method : Kind.Function,
            start,
            open,
          );
          b.owner = receiver;
          b.iface = owner?.iface;
          b.pub = pub || owner?.pub;
          b.params =
            generic === p
              ? []
              : this.split(generic + 1, p - 1).map(([a]) => w(a));
          // Record the first typed parameter of free functions for UFCS method lookup.
          if (!receiver && args.length) {
            const [a, end] = args[0],
              x = w(a) === "mut" ? a + 1 : a;
            if (w(x + 1) === ":") b.receiver = this.slice(x + 2, end);
          }
          b.static =
            !!receiver &&
            !args.some(
              ([a]) =>
                w(a) === "self" || (w(a) === "mut" && w(a + 1) === "self"),
            );
          if (ret !== undefined) b.type = this.slice(ret, open);
          else if (w(open) === "{" && this.end(open) > open + 1)
            b.expr = this.end(open) - 1;
          (receiver ? this.methods : this.globals).push(b);
        }
        if (w(open) === "{") {
          for (const [a, end] of args) {
            const at = w(a) === "mut" ? a + 1 : a;
            const type =
              w(at + 1) === ":"
                ? this.slice(at + 2, end)
                : w(at) === "self"
                  ? receiver
                  : undefined;
            const local = this.local(
              at,
              a,
              end,
              open + 1,
              this.end(open),
              type,
            );
            if (local && w(at + 2) === "{")
              local.fields = this.recordFields(at + 2);
          }
        }
      }
      if (kw === "let") {
        const at = i + (w(i + 1) === "mut" ? 2 : 1);
        let eq = at + 1;
        if (w(eq) === ":") eq = this.lineEnd(eq + 1, "=");
        if (w(eq) !== "=") continue;
        const end = this.lineEnd(eq + 1);
        // Scope starts at `end` so the binding does not shadow itself in its own initializer.
        const b = this.local(
          at,
          i,
          eq,
          end,
          this.end(scope),
          w(at + 1) === ":" ? this.slice(at + 2, eq) : undefined,
        );
        if (b && end > eq + 1) b.expr = end - 1;
        if (b && w(at + 2) === "{" && w(at + 1) === ":")
          b.fields = this.recordFields(at + 2);
      }
      if (kw === "for" && w(i + 2) === "in") {
        const open = this.lineEnd(i + 3, "{");
        if (w(open) === "{") {
          const b = this.local(i + 1, i + 1, i + 2, open + 1, this.end(open));
          if (b) {
            b.expr = open - 1;
            b.element = true;
          }
        }
      }
      // Bind payload identifiers introduced by `#Variant(a, b) => ...` match arms.
      if (
        kw === "=>" &&
        w(i - 1) === ")" &&
        w(t[i - 1].pair! - 1).startsWith("#")
      ) {
        const open = t[i - 1].pair!;
        const end = w(i + 1) === "{" ? this.end(i + 1) : this.lineEnd(i + 1);
        for (const [at] of this.split(open + 1, i - 1))
          this.local(at, at, at + 1, i + 1, end);
      }
    }
  }
}
