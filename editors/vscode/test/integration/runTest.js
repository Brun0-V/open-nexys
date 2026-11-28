// Launches a real VS Code with the extension and runs suite/index.js inside it.
// Needs the open-nexys CLI: set OPEN_NEXYS_CLI to its path. On Linux CI use xvfb-run.
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { runTests } = require("@vscode/test-electron");

async function main() {
  const repo = path.resolve(__dirname, "../../../..");
  const ws = fs.mkdtempSync(path.join(os.tmpdir(), "open-nexys-ws-"));
  for (const f of ["blinky.vhd", "nexys2.ucf", "nexys.toml"]) {
    fs.copyFileSync(path.join(repo, "examples/blinky", f), path.join(ws, f));
  }
  // A deliberate mistake for the checks to find: a UCF net that is not a port.
  fs.appendFileSync(path.join(ws, "nexys2.ucf"), 'NET "sw<0>" LOC = "G18";\n');
  fs.mkdirSync(path.join(ws, ".vscode"));
  fs.writeFileSync(
    path.join(ws, ".vscode/settings.json"),
    JSON.stringify({ "openNexys.cliPath": process.env.OPEN_NEXYS_CLI ?? "" }, null, 2),
  );
  await runTests({
    version: process.env.VSCODE_VERSION ?? "stable",
    extensionDevelopmentPath: path.resolve(__dirname, "../.."),
    extensionTestsPath: path.resolve(__dirname, "suite/index.js"),
    launchArgs: [ws, "--disable-extensions", "--disable-workspace-trust"],
    extensionTestsEnv: { OPEN_NEXYS_WS: ws },
  });
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
