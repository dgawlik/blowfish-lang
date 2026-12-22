/**
 * @module host
 *
 * End-to-end extension-host integration test suite for the Blowfish VS Code
 * extension.
 *
 * Executed inside a real VS Code instance by `vscode/test/run-host.cjs` via
 * `@vscode/test-electron` (using `--extensionDevelopmentPath` and
 * `--extensionTestsPath`). Note that `run-host.cjs` launches with
 * `--disable-workspace-trust` so the extension runs in trusted mode with
 * background compiler diagnostics enabled.
 *
 * Verifies the full stack—extension manifest registration, LSP client/server
 * wiring over IPC, stdlib resolution, and the `bf-analyzer` worker—by checking:
 * - Extension discovery, `.bf` file language association, and activation.
 * - Completion, hover documentation, and go-to-definition providers on an
 *   in-memory Blowfish document.
 * - Asynchronous compiler diagnostics (`source === "bf"`) reporting
 *   `E_EFFECT_IN_PURE_FN` for an unannotated effectful call and clearing once
 *   the buffer is replaced with valid pure code.
 */
// Run with --extensionDevelopmentPath and --extensionTestsPath.
const vscode = require("vscode");
const assert = require("node:assert/strict");

/**
 * Entry point invoked by the VS Code extension test runner.
 *
 * Activates the `blowfish-local.blowfish-language` extension, opens an untitled
 * Blowfish document in the active editor, exercises built-in language provider
 * commands and live compiler diagnostics, and closes the modified editor so the
 * host exits cleanly.
 *
 * @returns {Promise<void>} Resolves once all integration assertions pass;
 *   rejects with an `AssertionError` if any provider result or diagnostic
 *   expectation fails (including if diagnostics do not settle within ~5 s).
 */
exports.run = async () => {
  const extension = vscode.extensions.getExtension(
    "blowfish-local.blowfish-language",
  );
  assert.ok(extension);
  // Open an actual `.bf` repository file before activating to confirm the
  // contributed language association applies statically via package.json.
  const benchmark = await vscode.workspace.openTextDocument(
    vscode.Uri.file(
      require("node:path").resolve(
        __dirname,
        "../../benchmarks/1brc/src/main.bf",
      ),
    ),
  );
  assert.equal(benchmark.languageId, "blowfish");
  await extension.activate();
  // Deliberately calls `io.println` inside a pure function `greet` so the
  // analyzer emits `E_EFFECT_IN_PURE_FN` while still providing a doc comment
  // and stdlib reference for hover, completion, and definition checks.
  const content =
    'use std::io\n/// Show a message.\nfn greet(name: Str) { io.println(name) }\nfn main(){ greet("world") }';
  const doc = await vscode.workspace.openTextDocument({
    language: "blowfish",
    content,
  });
  await vscode.window.showTextDocument(doc);
  // Use `lastIndexOf` to target the call/use site rather than the declaration,
  // and add 1 so the cursor sits strictly inside the identifier token.
  const pos = (text) => doc.positionAt(content.lastIndexOf(text) + 1);
  // Route requests through VS Code's standard provider commands so the test
  // exercises the full client-server round trip instead of mocking LSP calls.
  const invoke = (name, at) =>
    vscode.commands.executeCommand(
      "vscode.execute" + name + "Provider",
      doc.uri,
      at,
    );
  const items = await invoke(
    "CompletionItem",
    doc.positionAt(content.indexOf("println")),
  );
  assert.ok(items.items.some((item) => item.label === "println"));
  const hover = await invoke("Hover", pos("greet"));
  assert.match(
    hover.flatMap((h) => h.contents.map((c) => c.value)).join("\n"),
    /Show a message/,
  );
  const defs = await invoke("Definition", pos("println"));
  // Definition providers may return either `Location` (`uri`) or
  // `LocationLink` (`targetUri`) entries depending on the LSP response shape.
  assert.match(
    defs.map((d) => (d.uri ?? d.targetUri).toString()).join("\n"),
    /io\.bf/,
  );
  // Filter to diagnostics published by the Blowfish compiler (`source: "bf"`).
  const diagnostics = () =>
    vscode.languages.getDiagnostics(doc.uri).filter((d) => d.source === "bf");
  // Poll up to ~5 s because the server debounces edits (`diagnosticDelay`,
  // default 160 ms) and runs `bf-analyzer` asynchronously in a worker process.
  for (let i = 0; i < 100 && !diagnostics().length; i++)
    await new Promise((r) => setTimeout(r, 50));
  assert.ok(
    diagnostics().some((d) => d.code === "E_EFFECT_IN_PURE_FN"),
    JSON.stringify(diagnostics()),
  );
  // Replace the buffer with valid pure code to ensure diagnostics clear on
  // re-analysis instead of remaining stale.
  const fix = new vscode.WorkspaceEdit();
  fix.replace(
    doc.uri,
    new vscode.Range(doc.positionAt(0), doc.positionAt(content.length)),
    'fn id[T](x:T) -> T { x }\nfn f(){ id(b"hello") }',
  );
  assert.ok(await vscode.workspace.applyEdit(fix));
  for (let i = 0; i < 100 && diagnostics().length; i++)
    await new Promise((r) => setTimeout(r, 50));
  assert.deepEqual(diagnostics(), []);
  // Discard the dirty untitled buffer so VS Code can shut down cleanly without
  // save prompts or lingering editors.
  await vscode.commands.executeCommand(
    "workbench.action.revertAndCloseActiveEditor",
  );
};
