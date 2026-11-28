// Runs inside VS Code (extension host). Minimal runner: each test throws on failure.
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vscode = require("vscode");

const ws = process.env.OPEN_NEXYS_WS;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function waitFor(what, fn, timeoutMs = 30000) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await sleep(250);
  }
}

const tests = {
  async "extension activates in a Nexys project"() {
    const ext = vscode.extensions.getExtension("brun0-v.open-nexys");
    assert.ok(ext, "extension present");
    await ext.activate();
    assert.ok(ext.isActive);
    const cmds = await vscode.commands.getCommands(true);
    for (const c of ["openNexys.build", "openNexys.check", "openNexys.program", "openNexys.generateDcm"]) {
      assert.ok(cmds.includes(c), `${c} registered`);
    }
  },

  async ".ucf files get the UCF language"() {
    const doc = await vscode.workspace.openTextDocument(path.join(ws, "nexys2.ucf"));
    assert.strictEqual(doc.languageId, "ucf");
  },

  async "check reports the bad UCF line in the Problems panel"() {
    const ucf = vscode.Uri.file(path.join(ws, "nexys2.ucf"));
    await vscode.window.showTextDocument(ucf);
    await vscode.commands.executeCommand("openNexys.check");
    const diags = await waitFor("diagnostics on nexys2.ucf", () => {
      const d = vscode.languages.getDiagnostics(ucf);
      return d.length ? d : undefined;
    });
    const lines = fs.readFileSync(ucf.fsPath, "utf8").split(/\r?\n/);
    const bad = lines.findIndex((l) => l.includes("sw<0>"));
    const d = diags.find((x) => x.message.includes("sw<0>"));
    assert.ok(d, `diagnostic for sw<0>: ${JSON.stringify(diags.map((x) => x.message))}`);
    assert.strictEqual(d.range.start.line, bad);
    assert.strictEqual(d.severity, vscode.DiagnosticSeverity.Error);
  },

  async "fixing the file and saving clears the diagnostic (check on save)"() {
    const ucf = vscode.Uri.file(path.join(ws, "nexys2.ucf"));
    const doc = await vscode.workspace.openTextDocument(ucf);
    const editor = await vscode.window.showTextDocument(doc);
    const line = doc.getText().split(/\r?\n/).findIndex((l) => l.includes("sw<0>"));
    await editor.edit((e) => e.delete(doc.lineAt(line).rangeIncludingLineBreak));
    await doc.save();
    await waitFor("diagnostics cleared", () => vscode.languages.getDiagnostics(ucf).length === 0);
  },

  async "task provider offers build, check and program tasks"() {
    const tasks = await vscode.tasks.fetchTasks({ type: "open-nexys" });
    const names = tasks.map((t) => t.name).sort();
    assert.deepStrictEqual(names, ["build", "check", "program", "program-flash"]);
    const b = tasks.find((t) => t.name === "build");
    assert.strictEqual(b.group?.id, vscode.TaskGroup.Build.id);
  },
};

exports.run = async function run() {
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    try {
      await fn();
      console.log(`  ok   ${name}`);
    } catch (e) {
      failed++;
      console.log(`  FAIL ${name}\n       ${e && e.stack ? e.stack : e}`);
    }
  }
  if (failed) throw new Error(`${failed} integration test(s) failed`);
};
