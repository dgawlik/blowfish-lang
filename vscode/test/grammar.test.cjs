/**
 * @fileoverview Tokenization tests for the Blowfish VS Code extension's
 * `source.blowfish` TextMate grammar (`vscode/syntaxes/blowfish.tmLanguage.json`).
 *
 * Executed via Node's built-in test runner (`npm test` -> `node --test test/*.test.cjs`).
 * Exercises representative Blowfish syntax through `vscode-textmate` backed by
 * `vscode-oniguruma` to verify scope assignment for documentation comments,
 * nested multi-line block comments, declarations, variants, numeric literals,
 * string interpolation and escapes, type aliases, byte strings, and character
 * literals.
 */

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { Registry, INITIAL } = require("vscode-textmate");
const onig = require("vscode-oniguruma");

test("TextMate grammar recognizes comments, escapes, interpolation and Blowfish declarations", async () => {
  // vscode-textmate delegates regex matching to Oniguruma, whose WASM binary
  // must be loaded before any grammar rules can be compiled.
  await onig.loadWASM(
    fs.readFileSync(require.resolve("vscode-oniguruma/release/onig.wasm")),
  );
  const registry = new Registry({
    onigLib: Promise.resolve(onig),
    loadGrammar: async () => require("../syntaxes/blowfish.tmLanguage.json"),
  });
  const grammar = await registry.loadGrammar("source.blowfish");

  // Carry the TextMate rule stack across consecutive `check` calls so lines
  // are tokenized as a single continuous document (e.g. preserving open nested
  // block comments across line boundaries).
  let stack = INITIAL;

  /**
   * Tokenizes the next line using the persistent rule stack, advances that
   * stack, and asserts that each substring's covering token includes the
   * expected TextMate scope fragment.
   *
   * Lookup uses `line.indexOf(text)`, so expected keys should uniquely match
   * their first occurrence on the line. Scopes are matched by substring so
   * assertions remain resilient to outer scope prefixes and `.blowfish`
   * language suffixes.
   *
   * @param {string} line - Source line to tokenize sequentially after prior lines.
   * @param {Record<string, string>} expected - Map of substring to expected scope fragment.
   */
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
  // Opens two nested block comments and closes only one; `still` must remain a block comment.
  check("/* nested /* block */ still", { still: "comment.block" });
  // Closes the outer block comment mid-line and verifies the grammar resumes
  // normal declaration tokenization immediately after `*/`.
  check("closed */ pub effect fn add[T](x: Int) {", {
    closed: "comment.block",
    pub: "modifier",
    fn: "storage.type",
    add: "function",
    Int: "support.type",
  });
  check("let p = #Ok(0x10)", { "#Ok": "variant", "0x10": "numeric" });
  // Verifies interpolated expressions recurse back into Blowfish rules while
  // an escaped brace (`\{`) is captured as an escape rather than interpolation.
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
  // Release compiled grammar and Oniguruma resources held by the registry.
  registry.dispose();
});
