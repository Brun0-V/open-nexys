// Pure helpers (no `vscode` import) so they can be unit-tested with plain Node.

/** Minimum CLI version: `--json` output appeared in 0.3.0. */
export const MIN_CLI_VERSION = "0.3.0";

export type Severity = "error" | "warning" | "info";

export interface DiagnosticEvent {
  event: "diagnostic";
  severity: Severity;
  file: string | null;
  line: number | null;
  message: string;
  source: string;
}

export interface StageEvent {
  event: "stage";
  name: string;
  index: number;
  total: number;
}

export interface LogEvent {
  event: "log";
  level: Severity;
  line: string;
  /** Shown to the user even in quiet output, e.g. a hung ISE tool being restarted. */
  notice?: boolean;
}

export interface ResultEvent {
  event: "result";
  ok: boolean;
  error?: string;
  hint?: string | null;
  stage?: string;
  seconds?: number;
  bitstream?: string | null;
  top?: string | null;
  device?: string;
  backend?: string;
  warnings?: number;
  utilization?: { label: string; value: string }[];
  timing_met?: boolean | null;
  max_frequency?: string | null;
  tool?: string;
  file?: string;
  target?: string;
  booted?: boolean | null;
  /** `sim` results. */
  testbench?: string;
  wave?: string;
  viewer?: string | null;
  errors?: number;
  /** `rtl` results. */
  svg?: string;
  module?: string;
  netlist?: string;
}

/** `rtl --list`: one per module of the design. */
export interface ModuleEvent {
  event: "module";
  name: string;
  /** The netlist's own module name (for `--module`); `name` is the readable one. */
  id?: string;
  top: boolean;
  cells: number;
}

/** The first entity declared in VHDL source text, for simulating the testbench in that file. */
export function firstEntity(text: string): string | undefined {
  const noComments = text.replace(/--.*$/gm, "");
  return /\bentity\s+([a-z][a-z0-9_]*)\s+is\b/i.exec(noComments)?.[1];
}

export interface ToolchainEvent {
  event: "toolchain";
  backend: string;
  label: string;
  ok: boolean;
  summary: string;
  details: string[];
}

export interface ProgrammerEvent {
  event: "programmer";
  tool: string;
  path: string | null;
}

export type CliEvent =
  | DiagnosticEvent
  | StageEvent
  | LogEvent
  | ResultEvent
  | ToolchainEvent
  | ProgrammerEvent
  | ModuleEvent
  | { event: "stage_done"; name: string; ok: boolean };

/** Parse one line of `--json` output; non-JSON lines (e.g. a panic message) give `undefined`. */
export function parseEvent(line: string): CliEvent | undefined {
  const t = line.trim();
  if (!t.startsWith("{")) {
    return undefined;
  }
  try {
    const v = JSON.parse(t);
    return typeof v === "object" && v !== null && typeof v.event === "string" ? (v as CliEvent) : undefined;
  } catch {
    return undefined;
  }
}

/** Splits a byte stream into lines, keeping the unfinished tail between chunks. */
export class LineSplitter {
  private buf = "";
  push(chunk: string): string[] {
    this.buf += chunk;
    const parts = this.buf.split(/\r?\n/);
    this.buf = parts.pop() ?? "";
    return parts;
  }
  flush(): string[] {
    const rest = this.buf;
    this.buf = "";
    return rest ? [rest] : [];
  }
}

/** `open-nexys 0.3.0` -> [0, 3, 0] */
export function parseVersion(text: string): number[] | undefined {
  const m = /(\d+)\.(\d+)\.(\d+)/.exec(text);
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : undefined;
}

export function versionAtLeast(have: number[], want: number[]): boolean {
  for (let i = 0; i < 3; i++) {
    if ((have[i] ?? 0) !== (want[i] ?? 0)) {
      return (have[i] ?? 0) > (want[i] ?? 0);
    }
  }
  return true;
}

/** Name of the raw CLI binary attached to GitHub releases for this platform. */
export function releaseAssetName(platform: string, arch: string): string | undefined {
  if (arch !== "x64") {
    return undefined;
  }
  if (platform === "win32") {
    return "open-nexys-windows-x86_64.exe";
  }
  if (platform === "linux") {
    return "open-nexys-linux-x86_64";
  }
  return undefined;
}

/** A default entity name for a generated clock: 25 -> clk_25mhz, 33.333 -> clk_33_333mhz. */
export function clockEntityName(mhz: number): string {
  const s = String(Number(mhz.toFixed(3))).replace(".", "_");
  return `clk_${s}mhz`;
}

/** VHDL identifier check (same rules the CLI enforces). */
export function isVhdlIdentifier(name: string): boolean {
  return /^[A-Za-z](?:[A-Za-z0-9]|_(?=[A-Za-z0-9]))*$/.test(name);
}

/** Positive integer from user input, or undefined. */
export function parsePositiveInt(text: string, max: number): number | undefined {
  if (!/^\d+$/.test(text.trim())) {
    return undefined;
  }
  const n = Number(text.trim());
  return n >= 1 && n <= max ? n : undefined;
}
