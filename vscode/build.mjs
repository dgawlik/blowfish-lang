/**
 * @file Build script for the Blowfish VS Code extension distribution (`dist/`).
 *
 * Produces a self-contained extension payload executed by VS Code without
 * requiring installed users to have Cargo, the full `bf` compiler CLI, or
 * `node_modules`:
 *
 * 1. Compiles the `bf-analyzer` Rust frontend crate in release mode and copies
 *    its executable into `dist/` where `src/analyzer.ts` spawns it relative to
 *    `__dirname`.
 * 2. Bundles the extension host entry (`src/extension.ts`) and IPC language
 *    server entry (`src/server.ts`) into standalone Node.js files via `esbuild`.
 * 3. Collects license texts for all non-dev packages recorded in
 *    `package-lock.json` and writes `dist/THIRD_PARTY_NOTICES.txt`.
 *
 * Invoked by `npm run build` (and transitively by `vscode:prepublish`,
 * `npm test`, and `npm run package` in `package.json`).
 *
 * Side effects: runs `cargo build`, creates/writes files under `dist/`, and
 * throws if compilation fails, no `bf-analyzer` executable artifact is emitted,
 * or any bundled runtime dependency lacks a license file.
 */

import fs from "node:fs";
import { execFileSync } from "node:child_process";
import path from "node:path";

// Stage 1: Build and stage the native compiler frontend binary.
// Ship only the compiler frontend (`bf-analyzer`, which depends on diagnostics,
// syntax, stdlib, and type checking without codegen/runtime/CLI). Installed
// users need neither Cargo nor `bf`. Using `--locked` enforces `Cargo.lock`,
// and `--message-format=json` lets us locate the executable reliably across
// platforms (e.g., `bf-analyzer` vs. `bf-analyzer.exe`) and custom target dirs.
const output = execFileSync(
  "cargo",
  [
    "build",
    "--locked",
    "--release",
    "-p",
    "bf-analyzer",
    "--message-format=json",
  ],
  { encoding: "utf8" },
);

// Cargo emits one JSON object per line (compiler artifacts, build scripts, etc.);
// pick the final executable artifact matching the `bf-analyzer` binary target.
const artifact = output
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line))
  .find((item) => item.target?.name === "bf-analyzer" && item.executable);

// Place the binary next to `dist/server.js`, where `Worker.start()` resolves it.
fs.mkdirSync("dist", { recursive: true });
fs.copyFileSync(
  artifact.executable,
  path.join("dist", path.basename(artifact.executable)),
);

// Stage 2: Bundle the extension host client and language server.
// Because `vsce package` runs with `--no-dependencies`, all runtime npm
// dependencies must be inlined into the two output bundles. Only `vscode` is
// left external since the VS Code extension host provides it at runtime.
// Target Node 18 to align with the supported VS Code runtime (`engines.vscode`).
import { build } from "esbuild";
await build({
  entryPoints: ["src/extension.ts", "src/server.ts"],
  bundle: true,
  outdir: "dist",
  platform: "node",
  target: "node18",
  external: ["vscode"],
  sourcemap: false,
  minify: false,
});

// Stage 3: Generate third-party license notices.
// Keep attribution for the runtime libraries embedded in the two portable
// bundles by scanning `package-lock.json` entries (skipping the root package
// key `""` and `dev` dependencies). Fails fast if a runtime package lacks a
// recognizable `LICENSE` file so an unattributed VSIX cannot be built.
const lock = JSON.parse(fs.readFileSync("package-lock.json", "utf8"));
const notices = [];
for (const [dir, entry] of Object.entries(lock.packages)) {
  if (!dir || entry.dev) continue;
  const license = fs.readdirSync(dir).find((f) => /^license(\.|$)/i.test(f));
  if (!license) throw new Error("Missing license for " + dir);
  // Use the last path segment so nested `node_modules/...` keys display the
  // package name rather than the full lockfile directory path.
  notices.push(
    dir.split("/").pop() +
      " " +
      entry.version +
      "\n" +
      fs.readFileSync(dir + "/" + license, "utf8"),
  );
}
fs.writeFileSync("dist/THIRD_PARTY_NOTICES.txt", notices.join("\n\n"));
