import {
  createConnection,
  TextDocuments,
  TextDocumentSyncKind,
} from "vscode-languageserver/node";
import { TextDocument } from "vscode-languageserver-textdocument";
import { Workspace } from "./workspace";
import { Features } from "./features";

const connection = createConnection();
const documents = new TextDocuments(TextDocument);
const workspace = new Workspace(false);
connection.onInitialize((params) => {
  workspace.trusted = params.initializationOptions?.trusted === true;
  workspace.packages = params.initializationOptions?.packages ?? {};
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
});
documents.onDidChangeContent(({ document }) => workspace.change(document));
documents.onDidClose(({ document }) => workspace.close(document.uri));
connection.onRequest(
  "blowfish/source",
  ({ uri }: { uri: string }) => workspace.virtual.get(uri) ?? "",
);
function features(uri: string) {
  const doc = documents.get(uri);
  if (doc) return new Features(workspace, workspace.begin(doc));
}
connection.onCompletion(
  (p) => features(p.textDocument.uri)?.complete(p.position) ?? [],
);
connection.onHover(
  (p) => features(p.textDocument.uri)?.hover(p.position) ?? null,
);
connection.onDefinition(
  (p) => features(p.textDocument.uri)?.definition(p.position) ?? null,
);
documents.listen(connection);
connection.listen();
