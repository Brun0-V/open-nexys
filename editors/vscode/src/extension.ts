import * as cp from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";

import { Cli } from "./cli";
import { downloadCli } from "./download";
import {
  CliEvent,
  clockEntityName,
  DiagnosticEvent,
  firstEntity,
  isVhdlIdentifier,
  ModuleEvent,
  parsePositiveInt,
  ResultEvent,
} from "./parse";

const PROJECT_FILE = "nexys.toml";

let output: vscode.OutputChannel;
let diagnostics: vscode.DiagnosticCollection;
let cli: Cli;
let statusMain: vscode.StatusBarItem;
let statusProgram: vscode.StatusBarItem;
let busy = false;
/** Last successful check result per project folder. */
const lastCheck = new Map<string, ResultEvent>();

export function activate(context: vscode.ExtensionContext): void {
  output = vscode.window.createOutputChannel("Open Nexys");
  diagnostics = vscode.languages.createDiagnosticCollection("open-nexys");
  cli = new Cli(context.globalStorageUri, output);

  statusMain = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  statusMain.command = "openNexys.build";
  statusProgram = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 49);
  statusProgram.command = "openNexys.program";
  statusProgram.text = "$(zap)";
  statusProgram.tooltip = "Open Nexys: program the FPGA over USB";

  const reg = (id: string, fn: (...args: any[]) => unknown) =>
    context.subscriptions.push(vscode.commands.registerCommand(id, fn));
  reg("openNexys.build", () => build());
  reg("openNexys.check", () => check(true));
  reg("openNexys.simulate", (uri?: vscode.Uri) => simulate(uri));
  reg("openNexys.rtlSchematic", () => rtlSchematic());
  reg("openNexys.program", (uri?: vscode.Uri) => program(uri, false));
  reg("openNexys.programFlash", (uri?: vscode.Uri) => program(uri, true));
  reg("openNexys.makeMcs", (uri?: vscode.Uri) => makeMcs(uri));
  reg("openNexys.generateDcm", () => generateDcm());
  reg("openNexys.generateMemory", (uri?: vscode.Uri) => generateMemory(uri));
  reg("openNexys.init", () => initProject());
  reg("openNexys.selectBackend", () => selectBackend());
  reg("openNexys.doctor", () => doctor());
  reg("openNexys.downloadCli", () => download());
  reg("openNexys.showOutput", () => output.show(true));

  context.subscriptions.push(
    output,
    diagnostics,
    statusMain,
    statusProgram,
    vscode.workspace.onDidSaveTextDocument((doc) => {
      const name = path.basename(doc.fileName).toLowerCase();
      if (/\.(vhd|vhdl|ucf)$/.test(name) || name === PROJECT_FILE) {
        scheduleCheck();
      }
    }),
    vscode.window.onDidChangeActiveTextEditor(() => refreshStatus()),
    vscode.tasks.registerTaskProvider("open-nexys", new TaskProvider()),
  );
  void refreshStatus().then(() => scheduleCheck());
}

export function deactivate(): void {
  // Disposables are released through the extension context.
}

// ---------------------------------------------------------------------------------------
// Project discovery

/** The folder holding the nexys.toml for the current context, if any. */
async function findProjectDir(quiet = false): Promise<string | undefined> {
  const active = vscode.window.activeTextEditor?.document.uri;
  // Walk up from the active file.
  if (active?.scheme === "file") {
    let dir = path.dirname(active.fsPath);
    const roots = (vscode.workspace.workspaceFolders ?? []).map((f) => f.uri.fsPath);
    for (;;) {
      if (fs.existsSync(path.join(dir, PROJECT_FILE))) {
        return dir;
      }
      const parent = path.dirname(dir);
      if (parent === dir || roots.includes(dir)) {
        break;
      }
      dir = parent;
    }
  }
  const found = await vscode.workspace.findFiles(`**/${PROJECT_FILE}`, "**/{build,node_modules,.git}/**", 20);
  if (found.length === 1) {
    return path.dirname(found[0].fsPath);
  }
  if (found.length > 1) {
    if (quiet) {
      return path.dirname(found[0].fsPath);
    }
    const pick = await vscode.window.showQuickPick(
      found.map((u) => ({ label: vscode.workspace.asRelativePath(path.dirname(u.fsPath)), dir: path.dirname(u.fsPath) })),
      { placeHolder: "Which Open Nexys project?" },
    );
    return pick?.dir;
  }
  return undefined;
}

async function requireProject(): Promise<string | undefined> {
  const dir = await findProjectDir();
  if (dir) {
    return dir;
  }
  const pick = await vscode.window.showInformationMessage(
    "No nexys.toml project found. Create one from the .vhd and .ucf files in this folder?",
    "Create project",
  );
  if (pick === "Create project") {
    return initProject();
  }
  return undefined;
}

function backendArgs(): string[] {
  const cfg = vscode.workspace.getConfiguration("openNexys");
  const args: string[] = [];
  const backend = cfg.get<string>("backend", "project");
  if (backend === "ise" || backend === "open") {
    args.push("--backend", backend);
  }
  const ise = cfg.get<string>("isePath", "").trim();
  if (ise) {
    args.push("--ise-path", ise);
  }
  return args;
}

// ---------------------------------------------------------------------------------------
// Diagnostics

function applyDiagnostics(events: CliEvent[], projectDir: string): number {
  const byFile = new Map<string, vscode.Diagnostic[]>();
  let errors = 0;
  for (const e of events) {
    if (e.event !== "diagnostic") {
      continue;
    }
    const d = e as DiagnosticEvent;
    if (!d.file) {
      continue;
    }
    const file = path.isAbsolute(d.file) ? d.file : path.join(projectDir, d.file);
    const line = Math.max(0, (d.line ?? 1) - 1);
    const sev =
      d.severity === "error"
        ? vscode.DiagnosticSeverity.Error
        : d.severity === "warning"
          ? vscode.DiagnosticSeverity.Warning
          : vscode.DiagnosticSeverity.Information;
    if (sev === vscode.DiagnosticSeverity.Error) {
      errors++;
    }
    const diag = new vscode.Diagnostic(new vscode.Range(line, 0, line, Number.MAX_SAFE_INTEGER), d.message, sev);
    diag.source = d.source === "check" ? "open-nexys" : `open-nexys ${d.source}`;
    const list = byFile.get(file) ?? [];
    // The same message can come from several tool lines; keep one.
    if (!list.some((x) => x.message === diag.message && x.range.start.line === line)) {
      list.push(diag);
    }
    byFile.set(file, list);
  }
  diagnostics.clear();
  for (const [file, list] of byFile) {
    diagnostics.set(vscode.Uri.file(file), list);
  }
  return errors;
}

// ---------------------------------------------------------------------------------------
// Status bar

async function refreshStatus(): Promise<void> {
  const dir = await findProjectDir(true);
  void vscode.commands.executeCommand("setContext", "openNexys.active", !!dir);
  if (!dir) {
    statusMain.hide();
    statusProgram.hide();
    return;
  }
  if (busy) {
    return;
  }
  const r = lastCheck.get(dir);
  const name = r?.top ?? path.basename(dir);
  const errs = diagnostics.get(vscode.Uri.file(dir))?.length ?? 0;
  let icon = "$(circuit-board)";
  if (r && !r.ok) {
    icon = "$(error)";
  }
  statusMain.text = `${icon} ${name}`;
  statusMain.tooltip = new vscode.MarkdownString(
    [
      `**Open Nexys**: ${name}`,
      r?.device ? `Device: ${r.device}` : "",
      r?.backend ? `Toolchain: ${vscode.workspace.getConfiguration("openNexys").get("backend") === "project" ? r.backend : vscode.workspace.getConfiguration("openNexys").get("backend")}` : "",
      r && !r.ok ? `Checks failed${errs ? ` (${errs})` : ""}: see the Problems panel` : r ? "Checks passed" : "",
      "",
      "Click to build the bitstream",
    ]
      .filter((l) => l !== undefined)
      .join("\n\n"),
  );
  statusMain.show();
  const bit = r?.bitstream;
  if (bit && fs.existsSync(bit)) {
    statusProgram.show();
  } else {
    statusProgram.hide();
  }
}

// ---------------------------------------------------------------------------------------
// Check

let checkTimer: NodeJS.Timeout | undefined;

function scheduleCheck(): void {
  if (!vscode.workspace.getConfiguration("openNexys").get<boolean>("checkOnSave", true)) {
    return;
  }
  if (checkTimer) {
    clearTimeout(checkTimer);
  }
  checkTimer = setTimeout(() => void check(false), 300);
}

async function check(explicit: boolean): Promise<void> {
  if (busy) {
    return;
  }
  const dir = explicit ? await requireProject() : await findProjectDir(true);
  if (!dir) {
    return;
  }
  if (!explicit && !cli.find()) {
    return; // don't nag on save before the CLI is installed
  }
  const res = await cli.run(["check"], dir, () => undefined);
  const result = res.events.find((e): e is ResultEvent => e.event === "result");
  const errors = applyDiagnostics(res.events, dir);
  if (result) {
    lastCheck.set(dir, result);
  }
  await refreshStatus();
  if (explicit) {
    if (result?.ok) {
      void vscode.window.showInformationMessage(`Open Nexys: checks passed (top entity ${result.top}, ${result.device}).`);
    } else if (result?.error) {
      void vscode.window.showErrorMessage(`Open Nexys: ${result.error}`);
    } else {
      void vscode.window.showWarningMessage(`Open Nexys: ${errors} problem(s); see the Problems panel.`);
    }
  }
}

// ---------------------------------------------------------------------------------------
// Build

async function build(): Promise<void> {
  if (busy) {
    void vscode.window.showInformationMessage("Open Nexys: a build is already running.");
    return;
  }
  const dir = await requireProject();
  if (!dir) {
    return;
  }
  await vscode.workspace.saveAll(false);
  busy = true;
  statusMain.text = "$(sync~spin) Building…";
  output.clear();
  if (vscode.workspace.getConfiguration("openNexys").get<boolean>("revealLogOnBuild", false)) {
    output.show(true);
  }
  let result: ResultEvent | undefined;
  try {
    const res = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title: "Open Nexys", cancellable: true },
      async (progress, token) => {
        let last = 0;
        progress.report({ message: "starting…" });
        return cli.run(
          ["build", ...backendArgs()],
          dir,
          (e) => {
            if (e.event === "stage") {
              const pct = (e.index / e.total) * 100;
              progress.report({ message: `${e.index + 1}/${e.total} ${e.name}`, increment: pct - last });
              last = pct;
              output.appendLine(`==> [${e.index + 1}/${e.total}] ${e.name}`);
            } else if (e.event === "log") {
              output.appendLine(e.line);
              if (e.notice) {
                progress.report({ message: e.line.slice(0, 100) });
              }
            }
          },
          token,
        );
      },
    );
    result = res.events.find((e): e is ResultEvent => e.event === "result");
    applyDiagnostics(res.events, dir);
    if (res.cancelled) {
      void vscode.window.showWarningMessage("Open Nexys: build cancelled.");
      return;
    }
  } finally {
    busy = false;
  }
  if (result?.ok) {
    const secs = result.seconds ? ` in ${result.seconds.toFixed(0)}s` : "";
    const timing =
      result.timing_met === true
        ? `, timing met${result.max_frequency ? ` (max ${result.max_frequency})` : ""}`
        : result.timing_met === false
          ? ", TIMING NOT MET"
          : "";
    output.appendLine(`\nBitstream ready: ${result.bitstream}`);
    for (const u of result.utilization ?? []) {
      output.appendLine(`  ${u.label.padEnd(30)} ${u.value}`);
    }
    const prev = lastCheck.get(dir);
    lastCheck.set(dir, { ...(prev ?? { event: "result", ok: true }), ok: true, bitstream: result.bitstream });
    await refreshStatus();
    const pick = await vscode.window.showInformationMessage(
      `Open Nexys: bitstream ready${secs}${timing}.`,
      "Program FPGA",
      "Write to flash",
      "Show log",
    );
    if (pick === "Program FPGA") {
      await program(undefined, false);
    } else if (pick === "Write to flash") {
      await program(undefined, true);
    } else if (pick === "Show log") {
      output.show(true);
    }
  } else {
    await refreshStatus();
    output.show(true);
    const msg = result?.error ?? "build failed";
    const hint = result?.hint ? ` Hint: ${result.hint}` : "";
    const where = result?.stage ? `${result.stage}: ` : "";
    void vscode.window.showErrorMessage(`Open Nexys: ${where}${msg}${hint}`, "Show log").then((p) => {
      if (p) {
        output.show(true);
      }
    });
  }
}

// ---------------------------------------------------------------------------------------
// Simulation

async function simulate(uri?: vscode.Uri): Promise<void> {
  if (busy) {
    void vscode.window.showInformationMessage("Open Nexys: a build or simulation is already running.");
    return;
  }
  const dir = await requireProject();
  if (!dir) {
    return;
  }
  await vscode.workspace.saveAll(false);
  const args = ["sim", "--no-view"];
  // From a testbench file's ▷ button: simulate that file's entity.
  const file = uri?.fsPath ?? vscode.window.activeTextEditor?.document.fileName;
  if (uri && file && /\.vhdl?$/i.test(file)) {
    const name = firstEntity(fs.readFileSync(file, "utf8"));
    if (name) {
      args.push("--testbench", name);
    }
  }
  busy = true;
  statusMain.text = "$(sync~spin) Simulating…";
  output.clear();
  let res;
  try {
    res = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title: "Open Nexys: simulating", cancellable: true },
      (progress, token) =>
        cli.run(
          args,
          dir,
          (e) => {
            if (e.event === "stage") {
              progress.report({ message: `${e.index + 1}/${e.total} ${e.name}` });
              output.appendLine(`==> [${e.index + 1}/${e.total}] ${e.name}`);
            } else if (e.event === "log") {
              output.appendLine(e.line);
            }
          },
          token,
        ),
    );
  } finally {
    busy = false;
  }
  applyDiagnostics(res.events, dir);
  await refreshStatus();
  if (res.cancelled) {
    return;
  }
  const result = res.events.find((e): e is ResultEvent => e.event === "result");
  if (!result) {
    output.show(true);
    void vscode.window.showErrorMessage(
      "Open Nexys: simulation needs a newer open-nexys CLI (0.7 or later).",
      "Download update",
    ).then((p) => p && vscode.commands.executeCommand("openNexys.downloadCli"));
    return;
  }
  if (!result.wave) {
    output.show(true);
    void vscode.window.showErrorMessage(`Open Nexys: ${result.error ?? "simulation failed"}`);
    return;
  }
  const actions = result.viewer ? ["Open waveform", "Show log"] : ["Show log"];
  const text = result.ok
    ? `Open Nexys: simulation of ${result.testbench} passed.`
    : `Open Nexys: simulation of ${result.testbench} failed (${result.errors ?? 0} error(s); see the Problems panel).`;
  const show = result.ok ? vscode.window.showInformationMessage : vscode.window.showErrorMessage;
  const pick = await show(
    result.viewer ? text : `${text} Install Surfer or GTKWave to look at ${path.basename(result.wave)}.`,
    ...actions,
  );
  if (pick === "Open waveform" && result.viewer) {
    cp.spawn(result.viewer, [result.wave], { detached: true, stdio: "ignore" }).unref();
  } else if (pick === "Show log") {
    output.show(true);
  }
}

// ---------------------------------------------------------------------------------------
// RTL schematic

let rtlPanel: vscode.WebviewPanel | undefined;
/** The modules opened in the panel, top first: (module, how it was reached). */
let rtlPath: { module: string; via: string }[] = [];
let rtlDir = "";
/** SVGs already drawn this session, by module: going back or reopening needs no Yosys run. */
const rtlCache = new Map<string, { title: string; svg: string }>();

/** Draw the design's RTL schematic (`open-nexys rtl`) in a panel; asks which module when there are several. */
async function rtlSchematic(): Promise<void> {
  if (busy) {
    void vscode.window.showInformationMessage("Open Nexys: a build or simulation is already running.");
    return;
  }
  const dir = await requireProject();
  if (!dir) {
    return;
  }
  await vscode.workspace.saveAll(false);
  busy = true;
  try {
    const res = await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title: "Open Nexys: reading the design (Yosys)" },
      () =>
        cli.run(["rtl", "--list"], dir, (e) => {
          if (e.event === "log") {
            output.appendLine(e.line);
          }
        }),
    );
    const result = res.events.find((e): e is ResultEvent => e.event === "result");
    if (!result) {
      void vscode.window
        .showErrorMessage("Open Nexys: the RTL schematic needs a newer open-nexys CLI (0.7.1 or later).", "Download update")
        .then((p) => p && vscode.commands.executeCommand("openNexys.downloadCli"));
      return;
    }
    if (!result.ok) {
      output.show(true);
      void vscode.window.showErrorMessage(`Open Nexys: ${result.error ?? "could not read the design"}`);
      return;
    }
    const modules = res.events.filter((e): e is ModuleEvent => e.event === "module");
    const top = modules.find((m) => m.top);
    let pick = top;
    if (modules.length > 1) {
      const chosen = await vscode.window.showQuickPick(
        [...modules]
          .sort((a, b) => Number(b.top) - Number(a.top))
          .map((m) => ({ label: m.name, description: `${m.top ? "top · " : ""}${m.cells} cells`, m })),
        { placeHolder: "Which module? (submodules can also be opened from the drawing)" },
      );
      if (!chosen) {
        return;
      }
      pick = chosen.m;
    }
    rtlDir = dir;
    rtlCache.clear(); // the sources may have changed since the last drawing
    rtlPath = pick ? [{ module: pick.id ?? pick.name, via: pick.name }] : [];
  } finally {
    busy = false;
  }
  await drawRtl();
}

/** Draw the last module of `rtlPath` in the panel. */
async function drawRtl(): Promise<void> {
  const cur = rtlPath[rtlPath.length - 1];
  const key = cur?.module ?? "";
  const cached = rtlCache.get(key);
  if (cached) {
    showSvg(cached.title, cached.svg, rtlPath.map((p) => p.via));
    return;
  }
  const res = await vscode.window.withProgress(
    { location: vscode.ProgressLocation.Window, title: "Open Nexys: drawing the RTL schematic" },
    () => cli.run(["rtl", ...(cur ? ["--module", cur.module] : [])], rtlDir, () => undefined),
  );
  const result = res.events.find((e): e is ResultEvent => e.event === "result");
  if (!result?.ok || !result.svg) {
    output.show(true);
    void vscode.window.showErrorMessage(`Open Nexys: ${result?.error ?? "could not draw the schematic"}`);
    return;
  }
  const drawn = { title: `RTL: ${result.module ?? "design"}`, svg: fs.readFileSync(result.svg, "utf8") };
  rtlCache.set(key, drawn);
  showSvg(drawn.title, drawn.svg, rtlPath.map((p) => p.via));
}

function showSvg(title: string, svg: string, crumbs: string[]): void {
  if (!rtlPanel) {
    rtlPanel = vscode.window.createWebviewPanel("openNexysRtl", title, vscode.ViewColumn.Beside, {
      enableScripts: true,
    });
    rtlPanel.onDidDispose(() => (rtlPanel = undefined));
    rtlPanel.webview.onDidReceiveMessage((m: { open?: string; via?: string; back?: number }) => {
      if (m.open) {
        rtlPath.push({ module: m.open, via: m.via ?? m.open });
        void drawRtl();
      } else if (m.back !== undefined && m.back < rtlPath.length - 1) {
        rtlPath = rtlPath.slice(0, m.back + 1);
        void drawRtl();
      }
    });
  }
  rtlPanel.title = title;
  const nonce = Math.random().toString(36).slice(2);
  const esc = (t: string) => t.replace(/&/g, "&amp;").replace(/</g, "&lt;");
  const crumbHtml = crumbs
    .map((c, i) => (i + 1 < crumbs.length ? `<a href="#" data-back="${i}">${esc(c)}</a>` : `<b>${esc(c)}</b>`))
    .join(" › ");
  rtlPanel.webview.html = `<!DOCTYPE html><html><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-${nonce}';">
<style>html,body{margin:0;height:100%;overflow:hidden;background:#fafafa;font:12px sans-serif}#v{transform-origin:0 0;cursor:grab}
#bar{position:fixed;left:0;right:0;top:0;z-index:2;background:#fffe;border-bottom:1px solid #ccc;padding:4px 8px;display:flex;gap:10px;align-items:center;color:#333}
#bar a{color:#0060c0}#q{width:180px}#n{color:#666}
.hot rect{stroke:#e07000!important;stroke-width:2.5px}path.hot{stroke:#e07000!important;stroke-width:3px}
path.stub{cursor:pointer;stroke-width:4px}
g[data-module]{cursor:pointer}</style>
</head><body><div id="bar">${crumbHtml}<input id="q" placeholder="find a cell, port or signal"><span id="n"></span>
<span style="margin-left:auto;color:#888">scroll: zoom · drag: move · click: follow wires · double-click a submodule: open · Backspace: back</span></div>
<div id="v">${svg}</div>
<script nonce="${nonce}">
const vs=acquireVsCodeApi();const v=document.getElementById('v');let s=1,x=0,y=30,d=null,moved=false;
const svg=v.querySelector('svg');const w=svg.width.baseVal.value,h=svg.height.baseVal.value;
s=Math.min(innerWidth/w,(innerHeight-30)/h,1.5);if(s<0.6){s=0.9;x=10}else{x=(innerWidth-w*s)/2;y=30+(innerHeight-30-h*s)/2}
const put=()=>v.style.transform='translate('+x+'px,'+y+'px) scale('+s+')';put();
addEventListener('wheel',e=>{e.preventDefault();const k=Math.exp(-e.deltaY/600);x=e.clientX-(e.clientX-x)*k;y=e.clientY-(e.clientY-y)*k;s*=k;put();},{passive:false});
v.addEventListener('mousedown',e=>{d=[e.clientX-x,e.clientY-y];moved=false;});addEventListener('mouseup',()=>d=null);
addEventListener('mousemove',e=>{if(d){x=e.clientX-d[0];y=e.clientY-d[1];moved=true;put();}});
const nodes=[...svg.querySelectorAll('g[data-node]')],paths=[...svg.querySelectorAll('path[data-net]')];
const clear=()=>{nodes.forEach(n=>n.classList.remove('hot'));paths.forEach(p=>p.classList.remove('hot'));};
const net=k=>paths.forEach(p=>{if(p.dataset.net===k)p.classList.add('hot')});
const goto=el=>{const b=el.getBBox();s=Math.max(s,0.9);x=innerWidth/2-(b.x+b.width/2)*s;y=innerHeight/2-(b.y+b.height/2)*s;put();};
let hop={};
v.addEventListener('click',e=>{if(moved)return;clear();
 const p=e.target.closest('path[data-net]');
 if(p){net(p.dataset.net);
  // A stub: jump to the next other end of the same net (each click the next one).
  if(p.classList.contains('stub')){const ends=paths.filter(q=>q.classList.contains('stub')&&q.dataset.net===p.dataset.net&&q!==p);
   if(ends.length){const k=p.dataset.net;hop[k]=((hop[k]??-1)+1)%ends.length;goto(ends[hop[k]]);}}
  return;}
 const g=e.target.closest('g[data-node]');if(g){g.classList.add('hot');const i=g.dataset.node;
  paths.forEach(q=>{if(q.dataset.net.split('.')[0]===i||q.dataset.to===i)q.classList.add('hot')});}});
v.addEventListener('dblclick',e=>{const g=e.target.closest('g[data-module]');if(g)vs.postMessage({open:g.dataset.module,via:g.dataset.via});});
document.querySelectorAll('a[data-back]').forEach(a=>a.addEventListener('click',e=>{e.preventDefault();vs.postMessage({back:+a.dataset.back});}));
addEventListener('keydown',e=>{if(e.key==='Backspace'&&document.activeElement!==q&&${crumbs.length}>1)vs.postMessage({back:${crumbs.length - 2}});});
const q=document.getElementById('q'),n=document.getElementById('n');
q.addEventListener('input',()=>{clear();const t=q.value.trim().toLowerCase();if(!t){n.textContent='';return;}
 const hit=nodes.filter(g=>g.textContent.toLowerCase().includes(t));hit.forEach(g=>g.classList.add('hot'));n.textContent=hit.length+' match'+(hit.length===1?'':'es');
 if(hit[0]){const r=hit[0].querySelector('rect');const bx=+r.getAttribute('x'),by=+r.getAttribute('y');s=Math.max(s,0.9);x=innerWidth/2-bx*s;y=innerHeight/2-by*s;put();}});
</script></body></html>`;
  rtlPanel.reveal(vscode.ViewColumn.Beside, true);
}

// ---------------------------------------------------------------------------------------
// Programming

function programmerArgs(): string[] {
  const cfg = vscode.workspace.getConfiguration("openNexys");
  const args: string[] = [];
  const tool = cfg.get<string>("programmer", "auto");
  if (tool === "openfpgaloader" || tool === "adept") {
    args.push("--tool", tool);
  }
  const cable = cfg.get<string>("cable", "").trim();
  if (cable) {
    args.push("--cable", cable);
  }
  return args;
}

async function program(uri: vscode.Uri | undefined, flash: boolean): Promise<void> {
  if (busy) {
    return;
  }
  const args = ["program"];
  let cwd: string;
  if (uri?.fsPath.toLowerCase().endsWith(".bit")) {
    args.push(uri.fsPath);
    cwd = path.dirname(uri.fsPath);
  } else {
    const dir = await requireProject();
    if (!dir) {
      return;
    }
    cwd = dir;
  }
  if (flash) {
    args.push("--flash");
  }
  args.push(...programmerArgs());
  busy = true;
  try {
    const res = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: flash ? "Open Nexys: writing the Platform Flash" : "Open Nexys: programming the FPGA",
        cancellable: true,
      },
      (progress, token) =>
        cli.run(
          args,
          cwd,
          (e) => {
            if (e.event === "log") {
              output.appendLine(e.line);
              progress.report({ message: e.line.slice(0, 80) });
            }
          },
          token,
        ),
    );
    const r = res.events.find((e): e is ResultEvent => e.event === "result");
    if (res.cancelled) {
      return;
    }
    if (r?.ok) {
      void vscode.window.showInformationMessage(
        flash
          ? r.booted === false
            ? `Open Nexys: Platform Flash written and verified (${r.device}) with ${r.tool}, but the FPGA did not boot from it: set the mode jumper to ROM and press PROG.`
            : r.booted
              ? `Open Nexys: Platform Flash written (${r.device}) with ${r.tool}; the FPGA booted from it and the design now loads at every power-up.`
              : `Open Nexys: Platform Flash written (${r.device}) with ${r.tool}. With the mode jumper on ROM, the design loads at power-up.`
          : `Open Nexys: FPGA configured (${r.device}) with ${r.tool}.`,
      );
    } else {
      output.show(true);
      const msg = r?.error ?? "programming failed";
      // Windows: the board has no USB driver yet; the CLI can set it up (one UAC prompt).
      const needsDriver = msg.includes("open-nexys driver install");
      const actions = needsDriver ? ["Install driver", "Programming help"] : ["Toolchain status", "Programming help"];
      void vscode.window
        .showErrorMessage(`Open Nexys: ${msg}`, ...actions)
        .then((p) => {
          if (p === "Install driver") {
            void installDriver(cwd).then((ok) => {
              if (ok) {
                void program(uri, flash);
              }
            });
          } else if (p === "Toolchain status") {
            void doctor();
          } else if (p === "Programming help") {
            void vscode.env.openExternal(
              vscode.Uri.parse("https://github.com/Brun0-V/open-nexys/blob/main/docs/PROGRAMMING.md"),
            );
          }
        });
    }
  } finally {
    busy = false;
  }
}

/** Windows: bind WinUSB to the board (`open-nexys driver install`). True when it worked. */
async function installDriver(cwd: string): Promise<boolean> {
  const res = await vscode.window.withProgress(
    {
      location: vscode.ProgressLocation.Notification,
      title: "Open Nexys: installing the board's USB driver (Windows asks for permission)",
    },
    () =>
      cli.run(["driver", "install"], cwd, (e) => {
        if (e.event === "log") {
          output.appendLine(e.line);
        }
      }),
  );
  const r = res.events.find((e): e is ResultEvent => e.event === "result");
  if (!r?.ok) {
    output.show(true);
    void vscode.window.showErrorMessage(`Open Nexys: ${r?.error ?? "installing the USB driver failed"}`);
    return false;
  }
  return true;
}

async function makeMcs(uri?: vscode.Uri): Promise<void> {
  let bit = uri?.fsPath;
  if (!bit) {
    const dir = await findProjectDir();
    const r = dir ? lastCheck.get(dir) : undefined;
    bit = r?.bitstream ?? undefined;
    if (!bit || !fs.existsSync(bit)) {
      const picked = await vscode.window.showOpenDialog({ filters: { Bitstream: ["bit"] }, canSelectMany: false });
      bit = picked?.[0]?.fsPath;
    }
  }
  if (!bit) {
    return;
  }
  const res = await runPlain(["mcs", bit], path.dirname(bit));
  if (res) {
    const mcs = bit.replace(/\.bit$/i, ".mcs");
    void vscode.window.showInformationMessage(`Open Nexys: wrote ${path.basename(mcs)}`, "Reveal").then((p) => {
      if (p) {
        void vscode.commands.executeCommand("revealFileInOS", vscode.Uri.file(mcs));
      }
    });
  }
}

/**
 * Run a command whose output is plain text (mcs, ip, init). Returns true on success.
 * Uses `--json` so a failure still arrives as a result event.
 */
async function runPlain(args: string[], cwd: string): Promise<boolean> {
  const res = await cli.run(args, cwd, () => undefined);
  const r = res.events.find((e): e is ResultEvent => e.event === "result");
  if (res.code === 0) {
    return true;
  }
  output.show(true);
  void vscode.window.showErrorMessage(`Open Nexys: ${r?.error ?? `${args[0]} failed`}`);
  return false;
}

// ---------------------------------------------------------------------------------------
// IP cores

async function targetDirForIp(): Promise<{ dir: string; add: boolean } | undefined> {
  const project = await findProjectDir(true);
  if (project) {
    return { dir: project, add: true };
  }
  const folder = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  return folder ? { dir: folder, add: false } : undefined;
}

async function generateDcm(): Promise<void> {
  const target = await targetDirForIp();
  if (!target) {
    void vscode.window.showErrorMessage("Open Nexys: open a folder first.");
    return;
  }
  const freqText = await vscode.window.showInputBox({
    title: "Clock generator (DCM)",
    prompt: "Output frequency in MHz (from the 50 MHz board oscillator; 5-311 MHz)",
    placeHolder: "e.g. 25, 65, 100",
    validateInput: (v) => {
      const f = Number(v);
      return Number.isFinite(f) && f >= 5 && f <= 311 ? undefined : "Enter a frequency between 5 and 311 MHz";
    },
  });
  if (!freqText) {
    return;
  }
  const freq = Number(freqText);
  const name = await vscode.window.showInputBox({
    title: "Clock generator (DCM)",
    prompt: "Entity name",
    value: clockEntityName(freq),
    validateInput: (v) => (isVhdlIdentifier(v) ? undefined : "Not a valid VHDL identifier"),
  });
  if (!name) {
    return;
  }
  const file = path.join(target.dir, `${name}.vhd`);
  const args = ["ip", "dcm", "--freq", String(freq), "--name", name, "-o", file];
  if (target.add) {
    args.push("--add");
  }
  if (await runPlain(args, target.dir)) {
    await vscode.window.showTextDocument(vscode.Uri.file(file));
    scheduleCheck();
  }
}

async function generateMemory(initUri?: vscode.Uri): Promise<void> {
  const target = await targetDirForIp();
  if (!target) {
    void vscode.window.showErrorMessage("Open Nexys: open a folder first.");
    return;
  }
  const kind = await vscode.window.showQuickPick(
    [
      { label: "ROM", description: "read-only, contents from a file", value: "rom" },
      { label: "RAM", description: "single port (read-first)", value: "ram" },
      { label: "Dual-port RAM", description: "one write port, one read port", value: "dual" },
    ],
    { title: "Block RAM / ROM", placeHolder: "Kind of memory" },
  );
  if (!kind) {
    return;
  }
  const width = await vscode.window.showInputBox({
    title: "Block RAM / ROM",
    prompt: "Word width in bits (1-64)",
    value: "8",
    validateInput: (v) => (parsePositiveInt(v, 64) ? undefined : "1 to 64"),
  });
  if (!width) {
    return;
  }
  const depth = await vscode.window.showInputBox({
    title: "Block RAM / ROM",
    prompt: "Number of words",
    value: "1024",
    validateInput: (v) => (parsePositiveInt(v, 1 << 20) && Number(v) >= 2 ? undefined : "2 to 1048576"),
  });
  if (!depth) {
    return;
  }
  let init = initUri?.fsPath;
  if (!init) {
    const choice = await vscode.window.showQuickPick(
      kind.value === "rom" ? ["Choose an init file…"] : ["No initial contents (zeros)", "Choose an init file…"],
      { title: "Initial contents (.coe, .hex, .mem, .bin)" },
    );
    if (!choice) {
      return;
    }
    if (choice.startsWith("Choose")) {
      const picked = await vscode.window.showOpenDialog({
        canSelectMany: false,
        filters: { "Memory init": ["coe", "hex", "mem", "txt", "bin"], "All files": ["*"] },
      });
      if (!picked?.[0]) {
        return;
      }
      init = picked[0].fsPath;
    }
  }
  const defaultName = init ? path.basename(init).replace(/\.[^.]*$/, "").replace(/[^A-Za-z0-9]+/g, "_") : kind.value;
  const name = await vscode.window.showInputBox({
    title: "Block RAM / ROM",
    prompt: "Entity name",
    value: isVhdlIdentifier(defaultName) ? `${defaultName}_${kind.value}` : kind.value,
    validateInput: (v) => (isVhdlIdentifier(v) ? undefined : "Not a valid VHDL identifier"),
  });
  if (!name) {
    return;
  }
  const file = path.join(target.dir, `${name}.vhd`);
  const args = ["ip", "mem", "--kind", kind.value, "--width", width, "--depth", depth, "--name", name, "-o", file];
  if (init) {
    args.push("--init", init);
  }
  if (target.add) {
    args.push("--add");
  }
  if (await runPlain(args, target.dir)) {
    await vscode.window.showTextDocument(vscode.Uri.file(file));
    scheduleCheck();
  }
}

// ---------------------------------------------------------------------------------------
// Project, toolchain, CLI

async function initProject(): Promise<string | undefined> {
  const active = vscode.window.activeTextEditor?.document.uri;
  let dir = active?.scheme === "file" ? path.dirname(active.fsPath) : vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  if (!dir) {
    const picked = await vscode.window.showOpenDialog({ canSelectFolders: true, canSelectFiles: false });
    dir = picked?.[0]?.fsPath;
  }
  if (!dir) {
    return undefined;
  }
  if (!(await runPlain(["init", dir], dir))) {
    return undefined;
  }
  await vscode.window.showTextDocument(vscode.Uri.file(path.join(dir, PROJECT_FILE)));
  await refreshStatus();
  scheduleCheck();
  return dir;
}

async function selectBackend(): Promise<void> {
  const pick = await vscode.window.showQuickPick(
    [
      { label: "Project setting", description: "use `backend` from nexys.toml", value: "project" },
      { label: "Open source", description: "GHDL + Yosys + Open Nexys place & route (default)", value: "open" },
      { label: "Xilinx ISE 14.7", description: "needs ISE WebPACK installed", value: "ise" },
    ],
    { title: "Open Nexys toolchain" },
  );
  if (pick) {
    await vscode.workspace.getConfiguration("openNexys").update("backend", pick.value, vscode.ConfigurationTarget.Workspace);
  }
}

async function doctor(): Promise<void> {
  const cwd = (await findProjectDir(true)) ?? vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? process.cwd();
  const res = await cli.run(["doctor"], cwd, () => undefined);
  output.appendLine("\nToolchain status");
  const lines: string[] = [];
  for (const e of res.events) {
    if (e.event === "toolchain") {
      output.appendLine(`  [${e.ok ? "ok" : "--"}] ${e.label}: ${e.summary}`);
      e.details.forEach((d) => output.appendLine(`        ${d}`));
      lines.push(`${e.ok ? "✔" : "✖"} ${e.label}`);
    } else if (e.event === "programmer") {
      output.appendLine(`  [${e.path ? "ok" : "--"}] programmer ${e.tool}: ${e.path ?? "not found"}`);
      lines.push(`${e.path ? "✔" : "✖"} ${e.tool}`);
    }
  }
  output.show(true);
  if (lines.length) {
    void vscode.window.showInformationMessage(`Open Nexys: ${lines.join("   ")}`);
  }
}

async function download(): Promise<void> {
  try {
    const tag = await downloadCli(cli.downloadedPath());
    const pathSetting = vscode.workspace.getConfiguration("openNexys").get<string>("cliPath", "");
    const note = pathSetting ? " (note: the openNexys.cliPath setting still takes precedence)" : "";
    void vscode.window.showInformationMessage(`Open Nexys: installed open-nexys ${tag}${note}.`);
  } catch (e) {
    void vscode.window.showErrorMessage(`Open Nexys: download failed: ${(e as Error).message}`);
  }
}

// ---------------------------------------------------------------------------------------
// Tasks (Ctrl+Shift+B)

class TaskProvider implements vscode.TaskProvider {
  async provideTasks(): Promise<vscode.Task[]> {
    const dir = await findProjectDir(true);
    if (!dir) {
      return [];
    }
    return (["build", "check", "program", "program-flash"] as const).map((c) => this.make({ type: "open-nexys", command: c }, dir));
  }

  resolveTask(task: vscode.Task): vscode.Task | undefined {
    const def = task.definition as { type: string; command?: string; backend?: string };
    if (!def.command) {
      return undefined;
    }
    const folder = task.scope && typeof task.scope === "object" ? (task.scope as vscode.WorkspaceFolder).uri.fsPath : undefined;
    return this.make(def, folder ?? vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? process.cwd(), task);
  }

  private make(def: { type: string; command?: string; backend?: string }, cwd: string, base?: vscode.Task): vscode.Task {
    const exe = cli.find() ?? (process.platform === "win32" ? "open-nexys.exe" : "open-nexys");
    let args: string[];
    switch (def.command) {
      case "program":
        args = ["program", ...programmerArgs()];
        break;
      case "program-flash":
        args = ["program", "--flash", ...programmerArgs()];
        break;
      case "check":
        args = ["check"];
        break;
      default:
        args = ["build", ...(def.backend ? ["--backend", def.backend] : backendArgs())];
    }
    const task = new vscode.Task(
      def,
      base?.scope ?? vscode.TaskScope.Workspace,
      def.command ?? "build",
      "open-nexys",
      new vscode.ProcessExecution(exe, args, { cwd }),
      ["$open-nexys", "$open-nexys-ise", "$open-nexys-ghdl"],
    );
    if (def.command === "build") {
      task.group = vscode.TaskGroup.Build;
    }
    return task;
  }
}
