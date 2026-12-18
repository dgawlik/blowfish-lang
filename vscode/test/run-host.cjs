const { runTests } = require("@vscode/test-electron");
const path = require("node:path");
runTests({
  version: "1.99.3",
  extensionDevelopmentPath:
    process.env.BLOWFISH_TEST_EXTENSION || path.resolve(__dirname, ".."),
  extensionTestsPath: path.resolve(__dirname, "host.cjs"),
  launchArgs: [
    "--disable-extensions",
    "--disable-gpu",
    "--disable-workspace-trust",
    "--skip-welcome",
    "--skip-release-notes",
  ],
}).catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
