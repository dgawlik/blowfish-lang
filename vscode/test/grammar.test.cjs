const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { Registry, INITIAL } = require("vscode-textmate");
const onig = require("vscode-oniguruma");

test("TextMate grammar recognizes comments, escapes, interpolation and Blowfish declarations", async () => {
  await onig.loadWASM(
    fs.readFileSync(require.resolve("vscode-oniguruma/release/onig.wasm")),
  );
  const registry = new Registry({
    onigLib: Promise.resolve(onig),
    loadGrammar: async () => require("../syntaxes/blowfish.tmLanguage.json"),
  });
  const grammar = await registry.loadGrammar("source.blowfish");
  let stack = INITIAL;
  function check(line, expected) {
    const { tokens, ruleStack } = grammar.tokenizeLine(line, stack);
    stack = ruleStack;
    for (const [text, scope] of Object.entries(expected)) {
      const found = tokens.find(
        (t) =>
          t.startIndex <= line.indexOf(text) && line.indexOf(text) < t.endIndex,
      );
      assert.ok(
        found?.scopes.some((s) => s.includes(scope)),
        text + " - " + found?.scopes,
      );
    }
  }
  check("/// Details", { Details: "documentation" });
  check("/* nested /* block */ still", { still: "comment.block" });
  check("closed */ pub effect fn add[T](x: Int) {", {
    closed: "comment.block",
    pub: "modifier",
    fn: "storage.type",
    add: "function",
    Int: "support.type",
  });
  check("let p = #Ok(0x10)", { "#Ok": "variant", "0x10": "numeric" });
  check('io.println("value {x.get(2)} \\{escaped}")', {
    value: "string",
    get: "function",
    2: "numeric",
    "\\{": "escape",
  });
  check("alias Example = Bytes", {
    alias: "storage.type",
    Example: "entity.name.type",
  });
  check("b\"data\" + 'x'", { data: "bytes", x: "single" });
  registry.dispose();
});
