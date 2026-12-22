/**
 * @module extension
 *
 * VS Code extension host entry point for Blowfish language support.
 *
 * This module wires VS Code to the bundled Blowfish LSP server (`dist/server.js`)
 * over IPC. During activation it:
 * - Snapshots workspace trust and `blowfish.*` settings for initialization and
 *   subsequent configuration updates.
 * - Watches Blowfish sources, archive bundles, manifests, and lockfiles so the
 *   server can invalidate its dependency cache on disk changes.
 * - Registers a read-only `blowfish:` document content provider that proxies
 *   in-memory archive source files from the server via the custom
 *   `blowfish/source` request.
 *
 * The server itself enforces restricted-mode isolation in untrusted workspaces,
 * limiting indexing and analysis to the active document and bundled stdlib.
 */

import * as vscode from "vscode";
import { LanguageClient, TransportKind } from "vscode-languageclient/node";

/** Active language client instance, retained so {@link deactivate} can stop it cleanly. */
let client: LanguageClient | undefined;

/**
 * Activates the Blowfish extension by spawning and configuring the LSP client.
 *
 * All created disposables (file watcher, language client, event listeners, and
 * virtual document provider) are registered on `context.subscriptions` so VS Code
 * tears them down automatically when the extension unloads.
 *
 * @param context Extension lifecycle context providing path resolution and disposable tracking.
 * @returns A promise that resolves once the language server has started and initialized.
 */
export async function activate(context: vscode.ExtensionContext) {
  // Collect workspace trust alongside the `blowfish.*` settings (mirroring defaults
  // declared in package.json) so initialization and live updates send the same shape.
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
  // Forward changes to sources, `.bfz` package archives, manifests, and lockfiles
  // so the server invalidates cached module graphs and re-runs diagnostics.
  const watcher = vscode.workspace.createFileSystemWatcher(
    "**/{*.bf,*.bfz,bundle.json,bundle.lock}",
  );
  context.subscriptions.push(watcher);
  // Spawn the bundled language server over Node IPC; pass the initial settings
  // snapshot via initializationOptions before any configuration notification fires.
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
  // Push a fresh settings snapshot whenever configuration or workspace trust changes.
  // Granting trust enables cross-file workspace indexing and compiler diagnostics.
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
    // Expose read-only virtual files unpacked in memory from `.bfz` archives by the
    // server (addressed as `blowfish:/<sha256>/<path>`) for Go-to-Definition targets.
    vscode.workspace.registerTextDocumentContentProvider("blowfish", {
      provideTextDocumentContent: (uri) =>
        server.sendRequest<string>("blowfish/source", { uri: uri.toString() }),
    }),
  );
  await server.start();
}

/**
 * Stops the Blowfish language server client if one was started during activation.
 *
 * @returns A promise that resolves after the client completes shutdown, or immediately
 * if no client is active.
 */
export async function deactivate() {
  await client?.stop();
}
