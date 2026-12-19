import * as vscode from "vscode";
import { LanguageClient, TransportKind } from "vscode-languageclient/node";

let client: LanguageClient | undefined;
export async function activate(context: vscode.ExtensionContext) {
  const settings = () => ({
    trusted: vscode.workspace.isTrusted,
    diagnostics: vscode.workspace
      .getConfiguration("blowfish")
      .get("diagnostics", true),
    diagnosticDelay: vscode.workspace
      .getConfiguration("blowfish")
      .get("diagnosticDelay", 160),
    packages: vscode.workspace.getConfiguration("blowfish").get("packages", {}),
  });
  const watcher = vscode.workspace.createFileSystemWatcher(
    "**/{*.bf,*.bfz,bundle.json,bundle.lock}",
  );
  context.subscriptions.push(watcher);
  const server = new LanguageClient(
    "blowfish",
    "Blowfish",
    {
      module: context.asAbsolutePath("dist/server.js"),
      transport: TransportKind.ipc,
    },
    {
      documentSelector: [{ language: "blowfish" }],
      initializationOptions: settings(),
      synchronize: {
        fileEvents: watcher,
      },
    },
  );
  client = server;
  const configure = () =>
    server.sendNotification("workspace/didChangeConfiguration", {
      settings: settings(),
    });
  context.subscriptions.push(
    server,
    vscode.workspace.onDidGrantWorkspaceTrust(configure),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration("blowfish")) void configure();
    }),
    vscode.workspace.registerTextDocumentContentProvider("blowfish", {
      provideTextDocumentContent: (uri) =>
        server.sendRequest<string>("blowfish/source", { uri: uri.toString() }),
    }),
  );
  await server.start();
}
export async function deactivate() {
  await client?.stop();
}
