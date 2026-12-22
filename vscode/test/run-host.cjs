/**
 * @module run-host
 *
 * Launcher for the Blowfish VS Code extension-host integration tests.
 *
 * Invoked via `npm run test:host` in `vscode/package.json` (after building the
 * extension). Downloads or reuses a pinned VS Code desktop binary through
 * `@vscode/test-electron` and executes `vscode/test/host.cjs` inside a real
 * extension host process.
 *
 * Environment variables:
 * - `BLOWFISH_TEST_EXTENSION`: Optional absolute or relative path to an
 *   alternate extension directory (for example, an unpacked `.vsix` staging
 *   folder) to load instead of the local `vscode/` workspace root.
 */
const { runTests } = require("@vscode/test-electron");
const path = require("node:path");

// Execute the extension-host suite in a clean, pinned VS Code instance.
runTests({
  // Pin a specific VS Code release (within the `^1.90.0` engine range) for
  // reproducible behavior across local and CI runs.
  version: "1.99.3",
  // Allow callers to point at an unpacked or staged build; otherwise load the
  // parent `vscode/` directory containing `package.json` and `dist/`.
  extensionDevelopmentPath:
    process.env.BLOWFISH_TEST_EXTENSION || path.resolve(__dirname, ".."),
  // Entry module exporting `run()`, invoked inside the extension host.
  extensionTestsPath: path.resolve(__dirname, "host.cjs"),
  launchArgs: [
    // Isolate from unrelated extensions installed in the host environment.
    "--disable-extensions",
    // Avoid GPU initialization failures in headless or virtualized CI runners.
    "--disable-gpu",
    // Run in trusted mode so background compiler diagnostics remain enabled,
    // as expected by `host.cjs`.
    "--disable-workspace-trust",
    // Suppress startup tabs that could steal focus or clutter the editor.
    "--skip-welcome",
    "--skip-release-notes",
  ],
}).catch((e) => {
  // Set `exitCode` instead of calling `process.exit(1)` so buffered stderr
  // output finishes flushing before Node terminates.
  console.error(e);
  process.exitCode = 1;
});
