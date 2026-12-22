/**
 * @module server
 *
 * LSP server entry point for Blowfish language support.
 *
 * Connects the LSP protocol layer (`vscode-languageserver/node`) to three
 * collaborating components:
 * - {@link Workspace} manages open buffers, trust-gated disk and stdlib access,
 *   package/module resolution, and virtual sources unpacked from `.bfz` archives.
 * - {@link Analyzer} drives the external `bf-analyzer` worker process for
 *   debounced background diagnostics and short-deadline inferred type queries.
 * - {@link Features} evaluates per-request completion, hover, and go-to-definition
 *   against the lexical index, optionally enriched with inferred {@link Site} data.
 *
 * The server starts in restricted mode (`trusted = false`) until the client
 * explicitly reports a trusted workspace via `initializationOptions` or a
 * subsequent `workspace/didChangeConfiguration` notification. In addition to
 * standard LSP capabilities (incremental sync, completion, definition, hover),
 * it exposes the custom `blowfish/source` request so the extension host can
 * render read-only `blowfish:` virtual documents.
 */

import {
  createConnection,
  TextDocuments,
  TextDocumentSyncKind,
} from "vscode-languageserver/node";
import { TextDocument } from "vscode-languageserver-textdocument";
import { Workspace } from "./workspace";
import { Analyzer } from "./analyzer";
import { Features } from "./features";

/** Active LSP transport connection (IPC when launched by the VS Code extension). */
const connection = createConnection();

/** Synchronized open-document store backing incremental text edits. */
const documents = new TextDocuments(TextDocument);

/**
 * Shared workspace state initialized in untrusted (restricted) mode so disk
 * reads outside the bundled stdlib remain blocked until the client confirms trust.
 */
const workspace = new Workspace(false);

/**
 * Semantic analyzer wired to publish compiler diagnostics back to the client
 * and forward worker errors or timeouts to the LSP console log.
 */
const analyzer = new Analyzer(
  workspace,
  (uri, version, diagnostics) =>
    void connection.sendDiagnostics({ uri, version, diagnostics }),
  (message) => connection.console.warn(message),
);

// Terminate the `bf-analyzer` worker cleanly on both graceful shutdown and abrupt exit.
connection.onShutdown(() => analyzer.stop());
connection.onExit(() => analyzer.stop());

// Apply initial trust, package mappings, and analyzer settings before any document
// requests arrive, and advertise supported LSP capabilities.
connection.onInitialize((params) => {
  // Require strict `true` so missing or non-boolean initialization options fail closed.
  workspace.trusted = params.initializationOptions?.trusted === true;
  workspace.packages = params.initializationOptions?.packages ?? {};
  analyzer.configure(params.initializationOptions ?? {});
  return {
    capabilities: {
      textDocumentSync: TextDocumentSyncKind.Incremental,
      // Trigger on `.` for member access/optional chaining and `:` for `::` paths.
      completionProvider: { triggerCharacters: [".", ":"] },
      definitionProvider: true,
      hoverProvider: true,
    },
  };
});

// React to live configuration or workspace-trust updates by resetting workspace
// caches and restarting the analyzer with the new settings snapshot.
connection.onDidChangeConfiguration(({ settings }) => {
  workspace.trusted = settings.trusted === true;
  workspace.packages = settings.packages ?? {};
  workspace.invalidate();
  analyzer.configure(settings);
});

// Invalidate cached module graphs and re-analyze all open documents when watched
// sources, `.bfz` archives, manifests, or lockfiles change on disk.
connection.onDidChangeWatchedFiles(() => {
  workspace.invalidate();
  analyzer.changed();
});

// Keep open-document snapshots synchronized and schedule debounced re-analysis.
documents.onDidChangeContent(({ document }) => {
  workspace.change(document);
  analyzer.changed(document.uri);
});

// Evict closed documents from the workspace and immediately clear their diagnostics.
documents.onDidClose(({ document }) => {
  workspace.close(document.uri);
  analyzer.changed(document.uri, true);
});

/**
 * Custom LSP request handler serving read-only virtual file contents (such as
 * sources unpacked from `.bfz` package archives) to the extension host's
 * `blowfish:` document content provider.
 */
connection.onRequest(
  "blowfish/source",
  ({ uri }: { uri: string }) => workspace.virtual.get(uri) ?? "",
);

/**
 * Constructs a fresh {@link Features} evaluator for an open document using a
 * newly invalidated workspace lookup snapshot.
 *
 * @param uri - LSP document URI to resolve from the active {@link documents} store.
 * @returns A {@link Features} instance for the document, or `undefined` if it is not open.
 */
function features(uri: string) {
  const doc = documents.get(uri);
  if (doc) return new Features(workspace, workspace.begin(doc));
}

// Provide completion items enriched with inferred expression types. Passes the
// cursor position to `analyzer.sites` so dangling `.` / `?.` member accesses can
// be recovered in a private snapshot without publishing transient errors.
connection.onCompletion(async (p, token) => {
  const doc = documents.get(p.textDocument.uri);
  if (!doc) return [];
  const file = workspace.begin(doc);
  const sites = await analyzer.sites(file, p.position);
  // Drop results if the request was canceled, the document closed, or an edit
  // replaced the indexed `Source` instance while awaiting the analyzer. Calling
  // `workspace.begin(doc)` also refreshes cross-file caches before `Features` runs.
  if (
    token.isCancellationRequested ||
    !documents.get(doc.uri) ||
    workspace.begin(doc) !== file
  )
    return [];
  return new Features(workspace, file, sites).complete(p.position);
});

// Provide hover documentation enriched with cached or freshly inferred type sites.
// Omits position when querying `analyzer.sites` so cached sites return immediately.
connection.onHover(async (p, token) => {
  const doc = documents.get(p.textDocument.uri);
  if (!doc) return null;
  const file = workspace.begin(doc);
  const sites = await analyzer.sites(file);
  // Guard against cancellation, document closure, or concurrent edits during await.
  if (
    token.isCancellationRequested ||
    !documents.get(doc.uri) ||
    workspace.begin(doc) !== file
  )
    return null;
  return new Features(workspace, file, sites).hover(p.position);
});

// Resolve go-to-definition synchronously from the lexical index without waiting
// on the background analyzer worker.
connection.onDefinition(
  (p) => features(p.textDocument.uri)?.definition(p.position) ?? null,
);

// Bind document synchronization events before starting the LSP message loop.
documents.listen(connection);
connection.listen();
