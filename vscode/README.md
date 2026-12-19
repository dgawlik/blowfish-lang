# Blowfish for VS Code

Open a `.bf` file to activate syntax highlighting and the Blowfish language
server. The extension ships the server, standard-library declarations and a native
compiler frontend. Use a VSIX built for your OS and CPU. No separate Blowfish,
Rust or Node installation is needed to use it.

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

## Compiler feedback

In a trusted workspace the server keeps one `bf-analyzer` process alive.
It sends unsaved text and imported sources to the same lexer, parser, type
checker, effect inference and aliasing checks as the CLI. Errors and warnings
appear in **Problems** with the compiler code, notes and source range. Follow
related locations on an import to see a problem inside the dependency.
Fixes update the report without saving. A syntax error in a module can
prevent type checking until the parser succeeds.

Try this in a new file. Hover over `packet` to see the inferred `Bytes` type.
Type a dot after `packet` to explore its methods. The compiler flags the
return type mismatch. Change `Str` to `Bytes` to clear it.

```blowfish
fn identity[T] (x: T) -> T { x }

fn example() -> Str {
    let packet = identity(b"sun")
    packet
}
```

- `blowfish.diagnosticDelay` sets the idle delay in milliseconds, from 0 to
  2000. The default is 160. Dot completion can request types immediately.
- `blowfish.diagnostics` defaults to true. Disable it to turn off the compiler
  worker. Restricted mode also disables it and limits indexing to the active
  file and built-ins.
- Completions use cached types and a source index. The editor can check a
  temporary version with a dangling dot removed. Those checks never publish
  diagnostics. After 80 ms it falls back to the index. Incomplete syntax or
  an unavailable worker can therefore give fewer suggestions.
- Each open source is checked with its reachable imports. This does not run
  native builds, verify lockfiles, load Rust providers or check every file in
  the package. Run the CLI for build, audit and test results. The declarations
  in `stdlib/` are for navigation and documentation only.

## Development

Use the repository Rust toolchain, Node.js 22 or newer and npm in this
directory. The build copies the host release binary from Cargo into `dist/`.
Build each VSIX on the matching platform. For example, on Windows ARM64 run
`npm run package -- --target win32-arm64`.

```powershell
npm ci
npm test
npm run test:host
npm run package
```

`npm test` type-checks and bundles both programs, exercises the LSP over stdio,
checks diagnostics across edits and reports edit-to-completion times on the
1BRC sample. It also tests the TextMate grammar with Oniguruma. The host test downloads a
portable copy of VS Code on first use and runs with a separate user profile.
Packaging writes `blowfish.vsix`. Other LSP clients can launch
`node dist/server.js --stdio` with initialization option `trusted: true`
to enable project reads.
