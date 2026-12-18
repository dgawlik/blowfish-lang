// Run with --extensionDevelopmentPath and --extensionTestsPath.
const vscode = require("vscode");
const assert = require("node:assert/strict");
exports.run = async () => {
  const extension = vscode.extensions.getExtension(
    "blowfish-local.blowfish-language",
  );
  assert.ok(extension);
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
  const content =
    'use std::io\n/// Show a message.\nfn greet(name: Str) { io.println(name) }\nfn main(){ greet("world") }';
  const doc = await vscode.workspace.openTextDocument({
    language: "blowfish",
    content,
  });
  await vscode.window.showTextDocument(doc);
  const pos = (text) => doc.positionAt(content.lastIndexOf(text) + 1);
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
  assert.match(
    defs.map((d) => (d.uri ?? d.targetUri).toString()).join("\n"),
    /io\.bf/,
  );
  await vscode.commands.executeCommand(
    "workbench.action.revertAndCloseActiveEditor",
  );
};
