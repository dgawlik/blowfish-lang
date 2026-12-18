# Blowfish for VS Code

Open a `.bf` file to activate syntax highlighting and the Blowfish language
server. The extension includes the server and standard-library declarations.
No compiler or separate Node installation is needed to use the VSIX.

## Install

From the repository root, run `code --install-extension vscode/blowfish.vsix`
or choose **Extensions: Install from VSIX…** in VS Code. If another extension
owns the `.bf` suffix, select **Blowfish** from the language mode menu.

## Editing

- Type `.`, `?.`, or `::` for member and import suggestions. Use **Ctrl+Space**
  to request names in the current scope.
- Hover over calls, methods, variables, fields, aliases, and module names.
  Press **F12** to go to a definition. Built-ins open their reference
  declarations. Archived sources open in a read-only document.
- Write `///` above a declaration and `//!` for a module. Adjacent ordinary
  line comments and block comments are included as hover documentation too.
  A blank line separates a standalone comment from the following declaration.
  This editor behavior does not change compiler metadata.
- Highlighting includes nested block comments, interpolated strings, tags,
  numeric and byte literals, types, declarations, and operators.

```blowfish
use std::{io, fs}

/// The label shown in the report.
alias Label = Str

/// Print a label to standard output.
effect fn show(label: Label) {
    io.println(label)
}
```

## Packages

The server uses unsaved documents first, then reads local source on demand.
It follows the nearest `bundle.json`, paths below `src/`, dependency aliases,
grouped imports, re-exports, and development dependencies in the test directory.
Local directories, local `.bfz` archives and local registry indexes are supported.
Registry lookup prefers the bundle lock and otherwise selects a compatible
non-yanked version from the local index. Use the compiler to resolve a full
dependency graph.

The server does not download packages, modify lockfiles or run project code.
For a remote package, point the extension at an available local copy in your
settings. Relative paths start at the importing bundle.

```json
{
  "blowfish.packages": {
    "acme/weather-api": "../weather-api",
    "acme/json": "C:/packages/json.bfz"
  }
}
```

Restricted mode limits indexing to the current document and built-ins.
The source index tolerates partial edits and infers common receiver types from
annotations, constructors, simple expressions, and return types. Complex
generic constraints, flow narrowing and overload selection may need an
explicit type annotation. The extension does not perform compiler diagnostics.
Files in `stdlib/` describe built-ins for the editor and are not executable modules.

## Development

Use Node.js 22 or newer and npm in this directory.

```powershell
npm ci
npm test
npm run test:host
npm run package
```

`npm test` type-checks and bundles both programs, exercises the LSP over stdio,
and tests the TextMate grammar with Oniguruma. The host test downloads a
portable copy of VS Code on first use and runs with a separate user profile.
Packaging writes `blowfish.vsix`. Other LSP clients can launch
`node dist/server.js --stdio` with initialization option `trusted: true`
to enable project reads.
