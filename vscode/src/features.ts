import {
  CompletionItemKind as Kind,
  MarkupKind,
  Location,
  Range,
  Position,
} from "vscode-languageserver/node";
import { Source, Binding, identifier } from "./indexer";
import type { Site } from "./analyzer";
import { Workspace } from "./workspace";

const access = [".", "?.", "::"];
const keywords =
  "fn effect pub use as let mut if else while for in loop match break continue return true false null type alias opaque const interface impl extern dyn ref spawn try_spawn and or not".split(
    " ",
  );
const typeName = (s: string) =>
  s
    .replace(/^dyn\s+/, "")
    .split(/[\[?\s]/)[0]
    .split("::")
    .at(-1)!;
const typeArgs = (s: string) => {
  const start = s.indexOf("["),
    end = s.lastIndexOf("]");
  if (start < 0 || end <= start) return [];
  const args: string[] = [];
  let depth = 0,
    a = start + 1;
  for (let i = a; i <= end; i++) {
    if (i === end || (!depth && s[i] === ",")) {
      args.push(s.slice(a, i).trim());
      a = i + 1;
    } else if ("[({".includes(s[i])) depth++;
    else if ("])}".includes(s[i])) depth--;
  }
  return args;
};
function specialize(item: Binding, params: string[], args: string[]) {
  const sub = (text: string) =>
    text.replace(/\b[A-Za-z_]\w*\b/g, (x) => args[params.indexOf(x)] || x);
  return {
    ...item,
    type: item.type && sub(item.type),
    signature: sub(item.signature),
  };
}
function unique(items: Binding[]) {
  const names = new Set<string>();
  return items.filter((b) => !names.has(b.name) && names.add(b.name));
}
function range(file: Source, at: number) {
  const t = file.tokens[at];
  return Range.create(
    file.doc.positionAt(t?.start ?? 0),
    file.doc.positionAt(t?.end ?? 0),
  );
}

export class Features {
  private expressions = new Map<Source, Map<number, Binding | undefined>>();

  private symbols = new Map<Source, Binding[]>();
  private globals(file: Source) {
    const cached = this.symbols.get(file);
    if (cached) return cached;
    const imported = this.ws.imported(file);
    const all = [...file.globals, ...imported, ...this.ws.builtins];
    this.symbols.set(file, all);
    return all;
  }
  constructor(
    private ws: Workspace,
    private file: Source,
    sites: Site[] = [],
  ) {
    for (const site of sites) {
      // Prefer the innermost expression ending at the receiver token.
      const previous = this.sites.get(site[1]);
      if (!previous || site[0] >= previous[0]) this.sites.set(site[1], site);
    }
  }
  private sites = new Map<number, Site>();
  private inferred(b: Binding, index: number): Binding {
    if (b.file !== this.file || b.kind !== Kind.Variable) return b;
    const site = this.sites.get(this.file.tokens[index]?.end);
    if (!site) return b;
    const [, , type, fields] = site;
    return {
      ...b,
      type,
      signature:
        !b.type && b.signature ? b.signature + ": " + type : b.signature,
      fields:
        b.fields ??
        (fields.length
          ? fields.map(([name, fieldType]) => ({
              name,
              type: fieldType,
              kind: Kind.Field,
              signature: name + ": " + fieldType,
              docs: "",
              file: b.file,
              at: -1,
            }))
          : undefined),
    };
  }
  private typedLocal(b: Binding) {
    if (b.type) return b;
    const binding = this.inferred(b, b.at);
    if (binding.type || b.element || b.expr === undefined) return binding;
    return this.inferred(b, b.expr);
  }
  private visible(file: Source, index: number) {
    const locals = file.locals
      .filter((l) => l.from! <= index && index <= l.until!)
      .reverse();
    return [...locals.map((b) => this.typedLocal(b)), ...this.globals(file)];
  }
  private lookup(file: Source, index: number, name: string) {
    return (
      this.visible(file, index).find((b) => b.name === name) ??
      this.ws.roots(file).get(name)
    );
  }
  private type(b: Binding, depth = 0): string {
    if (depth > 32) return "";
    if (b.type) return b.type;
    if (b.expr === undefined) return "";
    const value = this.expression(b.file, b.expr, depth + 1);
    if (!value) return "";
    const ty = this.type(value, depth + 1);
    if (b.element) return typeArgs(ty)[0] ?? ty;
    return ty;
  }
  // Work backwards through a receiver. Matched delimiters let us step past
  // argument lists without parsing the rest of an unfinished statement.
  private expression(
    file: Source,
    i: number,
    depth: number,
  ): Binding | undefined {
    if (i < 0 || depth > 32) return;
    let cache = this.expressions.get(file);
    if (!cache) {
      cache = new Map();
      this.expressions.set(file, cache);
    }
    if (cache.has(i)) return cache.get(i);
    cache.set(i, undefined);
    let item = this.evaluate(file, i, depth);
    if (file === this.file && this.sites.has(file.tokens[i]?.end)) {
      item = this.inferred(
        item ?? {
          file,
          at: i,
          name: "",
          signature: "",
          docs: "",
          kind: Kind.Variable,
        },
        i,
      );
    }
    cache.set(i, item);
    return item;
  }
  private evaluate(
    file: Source,
    i: number,
    depth: number,
  ): Binding | undefined {
    const w = file.word(i),
      pair = file.tokens[i]?.pair;
    const value = (type: string, origin = file): Binding => ({
      file: origin,
      at: i,
      name: "",
      signature: "",
      docs: "",
      type,
      kind: Kind.Variable,
    });
    if (w === "?") {
      const result = this.expression(file, i - 1, depth + 1);
      if (!result) return;
      const t = this.type(result, depth + 1);
      return value(
        t.match(/#Ok\((.+?)\)\s*(?:\||\])/)?.[1] ?? t.replace(/\?$/, ""),
        result.file,
      );
    }
    if (w === ")" && pair !== undefined) {
      let at = pair - 1,
        args: string[] = [];
      if (file.word(at) === "]" && file.tokens[at].pair !== undefined) {
        const left = file.tokens[at].pair!;
        args = file.split(left + 1, at).map(([a, b]) => file.slice(a, b));
        at = left - 1;
      }
      if (!identifier.test(file.word(at)))
        return this.expression(file, i - 1, depth + 1);
      const fn = this.expression(file, at, depth + 1);
      if (!fn) return;
      const typed = specialize(fn, fn.params ?? [], args);
      if (!typed.type && typed.expr === undefined) return;
      return value(this.type(typed, depth + 1), typed.file);
    }
    if (w === "]" && pair !== undefined) {
      const recv = this.expression(file, pair - 1, depth + 1);
      if (!recv) return;
      const type = this.type(recv, depth + 1);
      if (typeName(type) === "Str") return value("Char", recv.file);
      if (typeName(type) === "Bytes") return value("u8", recv.file);
      return value(typeArgs(type).at(-1) ?? "", recv.file);
    }
    if (w === "}" && pair !== undefined) {
      if (/^\p{Lu}/u.test(file.word(pair - 1)))
        return value(file.word(pair - 1));
      if (file.word(pair - 1) === "=")
        return { ...value(""), fields: file.recordFields(pair) };
    }
    if (w.startsWith('"')) return value("Str");
    if (w.startsWith('b"')) return value("Bytes");
    if (w.startsWith("'")) return value("Char");
    if (/^\d/.test(w)) return value(w.includes(".") ? "Float" : "Int");
    if (w === "true" || w === "false") return value("Bool");
    if (access.includes(file.word(i - 1))) {
      const recv = this.expression(file, i - 2, depth + 1);
      return (
        recv && this.members(recv, file, depth + 1).find((m) => m.name === w)
      );
    }
    return this.lookup(file, i, w);
  }
  private members(b: Binding, context: Source, depth = 0): Binding[] {
    if (depth > 32) return [];
    if (b.module !== undefined) return this.ws.members(b);
    const staticAccess = b.kind === Kind.Struct || b.kind === Kind.Interface;
    const ty = staticAccess ? b.file.word(b.at) : this.type(b, depth + 1);
    const name = typeName(ty),
      args = typeArgs(ty);
    const inScope = this.globals(context);
    const origin =
      b.expr !== undefined
        ? this.expression(b.file, b.expr, depth + 1)?.file
        : b.file;
    const qualified = ty.split(/[\[?]/)[0].split("::");
    const namespace =
      qualified.length > 1
        ? this.lookup(origin ?? b.file, b.at, qualified[0])
        : undefined;
    let qualifiedType = namespace;
    for (const segment of qualified.slice(1)) {
      qualifiedType =
        qualifiedType &&
        this.ws.members(qualifiedType).find((g) => g.name === segment);
    }
    const decl = staticAccess
      ? b
      : (qualifiedType ??
        [...this.globals(origin ?? b.file), ...inScope].find(
          (g) =>
            (g.kind === Kind.Struct || g.kind === Kind.Interface) &&
            (g.name === name || g.file.word(g.at) === name),
        ));
    const result: Binding[] = [];
    if (!staticAccess && b.fields) result.push(...b.fields);
    else if (b.expr !== undefined && !ty)
      result.push(
        ...(this.expression(b.file, b.expr, depth + 1)?.fields ?? []),
      );
    if (decl) {
      const canonical = decl.file.word(decl.at);
      const params = decl.params ?? [];
      if (
        !staticAccess &&
        decl.fields &&
        (!decl.opaque || decl.file === context)
      )
        result.push(...decl.fields.map((f) => specialize(f, params, args)));
      if (decl.type && decl.signature.includes("alias ")) {
        const alias = specialize(decl, params, args);
        const target = this.globals(decl.file).find(
          (d) => d.name === typeName(alias.type!),
        );
        if (target && target !== decl)
          result.push(
            ...this.members(
              staticAccess ? target : { ...alias, kind: Kind.Variable },
              context,
              depth + 1,
            ),
          );
      }
      const ifaces = inScope.filter((g) => g.kind === Kind.Interface);
      const sources = new Set([
        decl.file,
        context,
        ...ifaces.map((g) => g.file),
      ]);
      for (const source of sources) {
        for (const method of source.methods) {
          if (method.owner !== canonical && method.owner !== name) continue;
          if (
            !!method.static !== staticAccess ||
            (!method.pub && source !== context)
          )
            continue;
          const iface = ifaces.find((g) => g.file.word(g.at) === method.iface);
          if (method.iface && !iface && source !== context) continue;
          const inherited = iface?.file.methods.find(
            (m) => m.owner === method.iface && m.name === method.name,
          );
          const resolved = specialize(method, params, args);
          result.push({
            ...resolved,
            docs: method.docs || inherited?.docs || "",
          });
        }
      }
      // Fall back to interface declarations for methods with default bodies.
      for (const source of sources) {
        for (const impl of source.implementations) {
          if (impl.name !== canonical && impl.name !== name) continue;
          const iface = ifaces.find((g) => g.file.word(g.at) === impl.iface);
          if (iface)
            result.push(
              ...iface.file.methods.filter(
                (m) => m.owner === impl.iface && !!m.static === staticAccess,
              ),
            );
        }
      }
    }
    if (!staticAccess) {
      for (const fn of inScope) {
        if (
          fn.receiver &&
          name &&
          (typeName(fn.receiver) === name ||
            typeName(fn.receiver) === decl?.file.word(decl.at))
        )
          result.push({ ...fn, kind: Kind.Method });
      }
      const display = this.ws.prelude.methods.find(
        (m) => m.name === "to_str" && m.owner === "Any",
      );
      if (name && display) result.push(display);
    }
    return unique(result);
  }
  private inImport(i: number): string[] | undefined {
    const f = this.file;
    let j = i;
    while (j >= 0 && f.word(j) !== "use") {
      if (
        !["::", ",", "{", "as"].includes(f.word(j)) &&
        !identifier.test(f.word(j))
      )
        return;
      if (
        [
          "let",
          "fn",
          "return",
          "type",
          "alias",
          "impl",
          "const",
          "interface",
          "match",
        ].includes(f.word(j))
      )
        return;
      if (
        j < i &&
        f.tokens[j].line !== f.tokens[j + 1].line &&
        !["::", ",", "{"].includes(f.word(j))
      )
        return;
      j--;
    }
    if (j < 0) return;
    const parts: string[] = [];
    for (let k = j + 1; k <= i; k++) {
      if (f.word(k) === "{") break;
      if (f.word(k) !== "::") parts.push(f.word(k));
    }
    return parts;
  }
  private target(at: number) {
    const f = this.file;
    const declaration = f.declarations.get(at);
    if (declaration) {
      if (!declaration.docs && declaration.iface) {
        const iface = this.globals(f).find((g) => g.name === declaration.iface);
        const inherited = iface?.file.methods.find(
          (m) => m.owner === declaration.iface && m.name === declaration.name,
        );
        if (inherited) return { ...declaration, docs: inherited.docs };
      }
      return declaration;
    }
    const imp = f.imports.find((imp) => imp.at === at);
    if (imp) {
      const imported = this.ws.resolve(f, imp.path);
      if (imported) return { ...imported, docs: imp.docs || imported.docs };
    }
    const path = this.inImport(at - 1);
    if (path) return this.ws.resolve(f, [...path, f.word(at)]);
    return this.expression(f, at, 0);
  }
  private docs(b: Binding) {
    const text =
      b.docs || (b.module ? this.ws.file(b.module)?.moduleDocs : "") || "";
    const inferred = b.kind === Kind.Variable && !b.type ? this.type(b) : "";
    const signature =
      b.opaque && b.file !== this.file
        ? b.signature.split("=")[0].trim()
        : b.signature;
    return {
      kind: MarkupKind.Markdown,
      value:
        "~~~blowfish\n" +
        signature +
        (inferred ? ": " + inferred : "") +
        "\n~~~" +
        (text ? "\n\n" + text : ""),
    };
  }
  private tokenAt(pos: Position) {
    const f = this.file,
      offset = f.doc.offsetAt(pos);
    const i = f.before(offset + 1),
      t = f.tokens[i];
    if (t && identifier.test(t.text) && offset <= t.end) return i;
    return f.tokens[i - 1]?.end === offset && identifier.test(f.word(i - 1))
      ? i - 1
      : -1;
  }
  hover(pos: Position) {
    const at = this.tokenAt(pos),
      raw = at >= 0 ? this.target(at) : undefined,
      target = raw && this.typedLocal(raw);
    return target?.signature
      ? { contents: this.docs(target), range: range(this.file, at) }
      : null;
  }
  definition(pos: Position) {
    const at = this.tokenAt(pos),
      target = at >= 0 ? this.target(at) : undefined;
    if (!target || !target.signature) return null;
    const file =
      target.module !== undefined ? this.ws.file(target.module) : target.file;
    return file ? Location.create(file.doc.uri, range(file, target.at)) : null;
  }
  complete(pos: Position) {
    const f = this.file,
      off = f.doc.offsetAt(pos);
    if (
      f.comments.some(
        ([a, b]) =>
          off > a && (off < b || (off === b && f.text.startsWith("//", a))),
      )
    )
      return [];
    let i = f.before(off);
    const t = f.tokens[i];
    if (t && /^(?:b?"|')/.test(t.text) && off < t.end) return [];
    if (t && identifier.test(t.text) && off <= t.end) i--;
    const path = this.inImport(i);
    let candidates: Binding[] = [];
    if (path) {
      const parent = this.ws.resolve(f, path);
      candidates = parent
        ? this.ws.members(parent)
        : path.length
          ? []
          : [...this.ws.roots(f).values()];
    } else if (access.includes(f.word(i))) {
      const receiver = this.expression(f, i - 1, 0);
      if (receiver) candidates = this.members(receiver, f);
    } else {
      candidates = this.visible(f, i + 1);
      for (const name of keywords)
        candidates.push({
          name,
          kind: Kind.Keyword,
          signature: name,
          docs: "",
          file: f,
          at: -1,
        });
    }
    return unique(candidates).map((b) => ({
      label: b.name,
      kind: b.kind,
      detail:
        b.opaque && b.file !== f
          ? b.signature.split("=")[0].trim()
          : b.signature,
      documentation:
        b.kind === Kind.Keyword || (b.module !== undefined && !b.docs)
          ? undefined
          : this.docs(b),
      sortText: (b.kind === Kind.Variable ? "0" : "1") + b.name,
    }));
  }
}
