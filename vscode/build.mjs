import fs from "node:fs";
import { execFileSync } from "node:child_process";
import path from "node:path";

// Ship only the compiler frontend. Installed users need neither Cargo nor bf.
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
const artifact = output
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line))
  .find((item) => item.target?.name === "bf-analyzer" && item.executable);
fs.mkdirSync("dist", { recursive: true });
fs.copyFileSync(
  artifact.executable,
  path.join("dist", path.basename(artifact.executable)),
);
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

// Keep attribution for the libraries embedded in the two portable bundles.
const lock = JSON.parse(fs.readFileSync("package-lock.json", "utf8"));
const notices = [];
for (const [dir, entry] of Object.entries(lock.packages)) {
  if (!dir || entry.dev) continue;
  const license = fs.readdirSync(dir).find((f) => /^license(\.|$)/i.test(f));
  if (!license) throw new Error("Missing license for " + dir);
  notices.push(
    dir.split("/").pop() +
      " " +
      entry.version +
      "\n" +
      fs.readFileSync(dir + "/" + license, "utf8"),
  );
}
fs.writeFileSync("dist/THIRD_PARTY_NOTICES.txt", notices.join("\n\n"));
