import {
  createConnection,
  TextDocuments,
  TextDocumentSyncKind,
} from "vscode-languageserver/node";
import { TextDocument } from "vscode-languageserver-textdocument";
import { Workspace } from "./workspace";
import { Analyzer } from "./analyzer";
import { Features } from "./features";

const connection = createConnection();
const documents = new TextDocuments(TextDocument);
const workspace = new Workspace(false);
const analyzer = new Analyzer(
  workspace,
  (uri, version, diagnostics) =>
    void connection.sendDiagnostics({ uri, version, diagnostics }),
  (message) => connection.console.warn(message),
);
connection.onShutdown(() => analyzer.stop());
connection.onExit(() => analyzer.stop());
connection.onInitialize((params) => {
  workspace.trusted = params.initializationOptions?.trusted === true;
  workspace.packages = params.initializationOptions?.packages ?? {};
  analyzer.configure(params.initializationOptions ?? {});
  return {
    capabilities: {
      textDocumentSync: TextDocumentSyncKind.Incremental,
      completionProvider: { triggerCharacters: [".", ":"] },
      definitionProvider: true,
      hoverProvider: true,
    },
  };
});
connection.onDidChangeConfiguration(({ settings }) => {
  workspace.trusted = settings.trusted === true;
  workspace.packages = settings.packages ?? {};
  workspace.invalidate();
  analyzer.configure(settings);
});
connection.onDidChangeWatchedFiles(() => {
  workspace.invalidate();
  analyzer.changed();
});
documents.onDidChangeContent(({ document }) => {
  workspace.change(document);
  analyzer.changed(document.uri);
});
documents.onDidClose(({ document }) => {
  workspace.close(document.uri);
  analyzer.changed(document.uri, true);
});
connection.onRequest(
  "blowfish/source",
  ({ uri }: { uri: string }) => workspace.virtual.get(uri) ?? "",
);
function features(uri: string) {
  const doc = documents.get(uri);
  if (doc) return new Features(workspace, workspace.begin(doc));
}
connection.onCompletion(async (p, token) => {
  const doc = documents.get(p.textDocument.uri);
  if (!doc) return [];
  const file = workspace.begin(doc);
  const sites = await analyzer.sites(file, p.position);
  if (
    token.isCancellationRequested ||
    !documents.get(doc.uri) ||
    workspace.begin(doc) !== file
  )
    return [];
  return new Features(workspace, file, sites).complete(p.position);
});
connection.onHover(async (p, token) => {
  const doc = documents.get(p.textDocument.uri);
  if (!doc) return null;
  const file = workspace.begin(doc);
  const sites = await analyzer.sites(file);
  if (
    token.isCancellationRequested ||
    !documents.get(doc.uri) ||
    workspace.begin(doc) !== file
  )
    return null;
  return new Features(workspace, file, sites).hover(p.position);
});
connection.onDefinition(
  (p) => features(p.textDocument.uri)?.definition(p.position) ?? null,
);
documents.listen(connection);
connection.listen();
