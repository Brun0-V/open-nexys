import * as cp from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";

import { CliEvent, LineSplitter, MIN_CLI_VERSION, parseEvent, parseVersion, versionAtLeast } from "./parse";

const EXE = process.platform === "win32" ? "open-nexys.exe" : "open-nexys";

export interface RunResult {
  code: number | null;
  events: CliEvent[];
  cancelled: boolean;
}

function onPath(name: string): string | undefined {
  const dirs = (process.env.PATH ?? "").split(path.delimiter).filter(Boolean);
  for (const d of dirs) {
    const p = path.join(d, name);
    try {
      if (fs.statSync(p).isFile()) {
        return p;
      }
    } catch {
      // not here
    }
  }
  return undefined;
}

/** Locates and runs the `open-nexys` command-line tool. */
export class Cli {
  private checkedVersion: string | undefined;

  constructor(
    private readonly storage: vscode.Uri,
    private readonly output: vscode.OutputChannel,
  ) {}

  /** Where a downloaded copy lives. */
  downloadedPath(): string {
    return path.join(this.storage.fsPath, "bin", EXE);
  }

  /** The executable to use, or undefined if none is installed. */
  find(): string | undefined {
    const configured = vscode.workspace.getConfiguration("openNexys").get<string>("cliPath", "").trim();
    if (configured) {
      return configured;
    }
    const fromPath = onPath(EXE);
    if (fromPath) {
      return fromPath;
    }
    const dl = this.downloadedPath();
    return fs.existsSync(dl) ? dl : undefined;
  }

  /** Returns the executable after making sure it exists and is recent enough. */
  async ensure(): Promise<string | undefined> {
    const exe = this.find();
    if (!exe) {
      const pick = await vscode.window.showWarningMessage(
        "Open Nexys: the `open-nexys` command-line tool was not found.",
        "Download it",
        "Set path…",
      );
      if (pick === "Download it") {
        await vscode.commands.executeCommand("openNexys.downloadCli");
        return this.find();
      }
      if (pick === "Set path…") {
        await vscode.commands.executeCommand("workbench.action.openSettings", "openNexys.cliPath");
      }
      return undefined;
    }
    if (this.checkedVersion !== exe) {
      const text = await this.captureText(exe, ["--version"]).catch(() => "");
      const v = parseVersion(text);
      if (!v || !versionAtLeast(v, parseVersion(MIN_CLI_VERSION)!)) {
        const pick = await vscode.window.showWarningMessage(
          `Open Nexys needs open-nexys ${MIN_CLI_VERSION} or newer (found ${text.trim() || "an unknown version"} at ${exe}).`,
          "Download update",
        );
        if (pick === "Download update") {
          await vscode.commands.executeCommand("openNexys.downloadCli");
          return this.find();
        }
        return undefined;
      }
      this.checkedVersion = exe;
    }
    return exe;
  }

  private captureText(exe: string, args: string[]): Promise<string> {
    return new Promise((resolve, reject) => {
      cp.execFile(exe, args, { timeout: 15000 }, (err, stdout) => (err ? reject(err) : resolve(stdout)));
    });
  }

  /**
   * Run `open-nexys <args> --json` in `cwd`, calling `onEvent` for every event as it
   * arrives. Cancelling kills the whole process tree (ISE spawns several tools).
   */
  run(
    args: string[],
    cwd: string,
    onEvent: (e: CliEvent) => void,
    token?: vscode.CancellationToken,
  ): Promise<RunResult> {
    return this.ensure().then((exe) => {
      if (!exe) {
        return { code: null, events: [], cancelled: true };
      }
      return new Promise<RunResult>((resolve) => {
        const full = [...args, "--json"];
        this.output.appendLine(`$ ${path.basename(exe)} ${full.join(" ")}   (in ${cwd})`);
        const child = cp.spawn(exe, full, { cwd, detached: process.platform !== "win32", windowsHide: true });
        const events: CliEvent[] = [];
        let cancelled = false;
        const out = new LineSplitter();
        const err = new LineSplitter();
        const handle = (line: string) => {
          const e = parseEvent(line);
          if (e) {
            events.push(e);
            onEvent(e);
          } else if (line.trim()) {
            this.output.appendLine(line);
          }
        };
        child.stdout.setEncoding("utf8");
        child.stderr.setEncoding("utf8");
        child.stdout.on("data", (d: string) => out.push(d).forEach(handle));
        child.stderr.on("data", (d: string) => err.push(d).forEach((l) => this.output.appendLine(l)));
        const sub = token?.onCancellationRequested(() => {
          cancelled = true;
          killTree(child);
        });
        child.on("error", (e) => {
          this.output.appendLine(`could not start ${exe}: ${e.message}`);
        });
        child.on("close", (code) => {
          out.flush().forEach(handle);
          err.flush().forEach((l) => this.output.appendLine(l));
          sub?.dispose();
          resolve({ code, events, cancelled });
        });
      });
    });
  }
}

function killTree(child: cp.ChildProcess): void {
  if (child.pid === undefined) {
    return;
  }
  if (process.platform === "win32") {
    cp.spawn("taskkill", ["/pid", String(child.pid), "/T", "/F"], { windowsHide: true });
  } else {
    try {
      process.kill(-child.pid, "SIGTERM"); // the whole process group
    } catch {
      child.kill("SIGTERM");
    }
  }
}
