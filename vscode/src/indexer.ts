import { CompletionItemKind as Kind } from "vscode-languageserver/node";
import { TextDocument } from "vscode-languageserver-textdocument";

export const identifier = /^[_\p{ID_Start}][_\p{ID_Continue}]*$/u;
export interface Token {
  text: string;
  start: number;
  end: number;
  line: number;
  docs: string;
  scope: number;
  pair?: number;
}
export interface Binding {
  name: string;
  at: number;
  kind: Kind;
  signature: string;
  docs: string;
  file: Source;
  pub?: boolean;
  opaque?: boolean;
  owner?: string;
  iface?: string;
  static?: boolean;
  type?: string;
  params?: string[];
  expr?: number;
  from?: number;
  until?: number;
  module?: string;
  fields?: Binding[];
  element?: boolean;
  receiver?: string;
}
export interface Import {
  path: string[];
  alias: string;
  at: number;
  pub: boolean;
  docs: string;
}

const lexeme =
  /(?:\/\/[^\r\n]*|\/\*|b?"|'|#?[_\p{ID_Start}][_\p{ID_Continue}]*|0[xX][\da-fA-F_]+|0[bB][01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?|::|->|=>|\?\.|\?\?|\.\.=?|==|!=|<=|>=|[^\s])/gu;
const closing: Record<string, string> = { ")": "(", "]": "[", "}": "{" };

// Keep UTF-16 offsets throughout. Incomplete delimiters stay open at EOF so
// editing a call or a function body does not erase its enclosing scope.
export class Source {
  tokens: Token[] = [];
  comments: [number, number][] = [];
  moduleDocs = "";
  globals: Binding[] = [];
  locals: Binding[] = [];
  imports: Import[] = [];
  methods: Binding[] = [];
  implementations: { name: string; iface: string }[] = [];
  declarations = new Map<number, Binding>();
  text: string;
  constructor(
    public doc: TextDocument,
    public path: string,
  ) {
    this.text = doc.getText();
    this.scan();
    this.index();
  }
  word(i: number) {
    return this.tokens[i]?.text ?? "";
  }
  next(i: number) {
    return (this.tokens[i]?.pair ?? i) + 1;
  }
  end(i: number) {
    return this.tokens[i]?.pair ?? this.tokens.length;
  }
  slice(a: number, b: number) {
    return b <= a
      ? ""
      : this.text
          .slice(this.tokens[a]?.start, this.tokens[b - 1]?.end)
          .replace(/\s+/g, " ")
          .trim();
  }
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
        if (w.startsWith("//!"))
          this.moduleDocs += (this.moduleDocs ? "\n" : "") + body;
        else if (!t.length || this.doc.positionAt(t.at(-1)!.end).line < line) {
          if (line > last + 1) docs = [];
          docs.push(body);
          last = this.doc.positionAt(end).line;
        }
        continue;
      }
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
          if (s[end] === "{" && (w === '"' || resumed)) {
            interpolate = true;
            break;
          }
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
  recordFields(a: number): Binding[] {
    return this.split(a + 1, this.end(a)).flatMap(([start, end]) => {
      const colon = start + (this.word(start + 1) === "?" ? 2 : 1);
      if (this.word(colon) !== ":") return [];
      const field = this.binding(start, Kind.Field, start, end);
      field.type = this.slice(colon + 1, end);
      return [field];
    });
  }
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
  private index() {
    const w = (i: number) => this.word(i),
      t = this.tokens;
    const owners = new Map<
      number,
      { name: string; iface?: string; pub: boolean }
    >();
    for (let i = 0; i < t.length; i++) {
      const kw = w(i),
        scope = t[i].scope;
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
