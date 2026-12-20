//! `open-nexys`: build Nexys 2 bitstreams from the command line.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anstream::{eprintln, println};
use anstyle::{AnsiColor, Style};
use clap::{Args, Parser, Subcommand, ValueEnum};
use open_nexys_core::backend::{self, BackendKind, BuildError, BuildEvent, LineKind, ToolPaths};
use open_nexys_core::project::{Project, StartupClk, PROJECT_FILE_NAME};
use open_nexys_core::{bitfile, vhdl, CancelToken, Device, Severity};

const RED: Style = AnsiColor::Red.on_default().bold();
const YELLOW: Style = AnsiColor::Yellow.on_default();
const GREEN: Style = AnsiColor::Green.on_default().bold();
const CYAN: Style = AnsiColor::Cyan.on_default().bold();
const DIM: Style = Style::new().dimmed();

#[derive(Parser)]
#[command(name = "open-nexys", version, about = "Build .bit files for the Digilent Nexys 2 from VHDL + UCF")]
struct Cli {
    /// Machine-readable output: one JSON event per line (for editor integrations)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Cmd,
}

static JSON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn json_mode() -> bool {
    JSON.load(std::sync::atomic::Ordering::Relaxed)
}

/// Print one JSON event line.
fn emit(v: serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn severity_str(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
    }
}

/// Find the file a tool message refers to: absolute paths as is, otherwise a project
/// file with the same name, otherwise relative to the project root.
fn resolve_file(project: &Project, f: &Path) -> PathBuf {
    if f.is_absolute() {
        return f.to_path_buf();
    }
    let name = f.file_name();
    project
        .sources
        .iter()
        .chain(project.constraints.iter())
        .find(|p| p.file_name() == name)
        .cloned()
        .unwrap_or_else(|| project.root.join(f))
}

fn emit_diagnostic(project: Option<&Project>, d: &open_nexys_core::Diagnostic, source: &str) {
    let file = d.file.as_ref().map(|f| match project {
        Some(p) => resolve_file(p, f),
        None => f.clone(),
    });
    emit(serde_json::json!({
        "event": "diagnostic",
        "severity": severity_str(d.severity),
        "file": file.map(|f| f.display().to_string()),
        "line": d.line,
        "message": d.message,
        "source": source,
    }));
}

#[derive(Subcommand)]
enum Cmd {
    /// Check the design, then synthesize, place, route and generate the bitstream
    Build(BuildArgs),
    /// Only run the fast checks (sources, top entity, UCF vs. ports and pins)
    Check(InputArgs),
    /// Run a VHDL testbench with GHDL and open the waveform
    Sim(SimArgs),
    /// Draw the RTL schematic (adders, muxes, registers, submodules wired up) as an SVG
    Rtl(RtlArgs),
    /// Show which toolchains were found
    Doctor(ToolArgs),
    /// Create a nexys.toml from the .vhd/.ucf files in a directory
    Init {
        /// Directory to scan (default: current directory)
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Top-level entity (default: detected)
        #[arg(short, long)]
        top: Option<String>,
        /// Overwrite an existing nexys.toml
        #[arg(long)]
        force: bool,
    },
    /// Print the header of a .bit file
    Info { bitfile: PathBuf },
    /// Load a bitstream into the board over USB (FPGA, or Platform Flash with --flash)
    Program(ProgramArgs),
    /// Run a bitstream on a simulated Nexys 2 and show its LEDs and display
    Emulate(EmulateArgs),
    /// Make a Platform Flash image (.mcs) from a .bit file
    Mcs {
        bitfile: PathBuf,
        /// Output file (default: next to the .bit, with a .mcs extension)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Keep the bitstream's start-up clock even if it is not CCLK
        #[arg(long)]
        keep_startup_clock: bool,
    },
    /// Generate IP cores (clock generators, block RAM/ROM)
    #[command(subcommand)]
    Ip(IpCmd),
    /// Windows: set up the board's USB driver for the built-in programmer (no Adept needed)
    #[command(subcommand)]
    Driver(DriverCmd),
    /// List the bundled example projects, or copy one into a folder to build or emulate
    Example {
        /// The example to copy (default: list them)
        name: Option<String>,
        /// Folder to copy it into, as <dir>/<name> (default: the current directory)
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Update to the latest release in place (the AppImage, the .exe, the release folder)
    Update {
        /// Only say whether there is a newer release
        #[arg(long)]
        check: bool,
    },
    /// Write a .ucf for the top entity: pins kept from the project's .ucf, the rest matched
    /// to board resources by port name (led -> LD0..7, sw -> switches, clk -> oscillator, ...)
    Ucf(UcfArgs),
}

#[derive(Args)]
struct UcfArgs {
    #[command(flatten)]
    input: InputArgs,
    /// Where to write the .ucf (default: print it)
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Overwrite the output file if it exists
    #[arg(long)]
    force: bool,
    /// Ignore the existing .ucf and assign every pin by name
    #[arg(long)]
    fresh: bool,
}

#[derive(Subcommand, Clone, Copy)]
enum DriverCmd {
    /// Bind Windows' WinUSB driver to the connected board (asks for administrator permission)
    Install,
    /// Undo `install`: give the board back the driver it had before (none, or Digilent's)
    Remove,
    /// Show which driver the connected board uses
    Status,
}

#[derive(Args)]
struct ProgramArgs {
    /// Bitstream (default: the project's build output)
    bitfile: Option<PathBuf>,
    /// Write the Platform Flash, so the design loads at every power-up
    #[arg(long)]
    flash: bool,
    /// Programming tool (default: the Digilent Adept runtime if it sees a board, else the built-in USB programmer, else openFPGALoader)
    #[arg(long, value_enum)]
    tool: Option<ToolArg>,
    /// openFPGALoader cable (default digilent_adept: the board's own USB port)
    #[arg(long)]
    cable: Option<String>,
    /// USB product ID of the board's programmer, e.g. 0x0005
    #[arg(long, value_parser = parse_hex_u16)]
    pid: Option<u16>,
    /// Digilent Adept device name (default: auto)
    #[arg(long)]
    device: Option<String>,
    /// Project file used to find the bitstream when none is given
    #[arg(long)]
    project: Option<PathBuf>,
}

#[derive(Args)]
struct EmulateArgs {
    /// Bitstream (default: the project's sources, compiled; else its build output)
    bitfile: Option<PathBuf>,
    /// Run the project's bitstream gate by gate, not its sources
    #[arg(long)]
    bitstream: bool,
    /// Simulated time to run, e.g. 20ms, 1s, 500us
    #[arg(short, long, default_value = "100ms", value_parser = parse_duration)]
    time: f64,
    /// Switches SW7..SW0 as a number, e.g. 0xA5 or 0b1010_0101
    #[arg(long, default_value = "0", value_parser = parse_u8)]
    sw: u8,
    /// Buttons held down the whole time (0-3; repeat or separate with commas)
    #[arg(long, value_delimiter = ',', value_parser = clap::value_parser!(u8).range(0..4))]
    btn: Vec<u8>,
    /// Project file used to find the bitstream when none is given
    #[arg(long)]
    project: Option<PathBuf>,
}

/// `20ms` -> 0.02 (seconds); `ns`, `us`, `ms`, `s`.
fn parse_duration(s: &str) -> Result<f64, String> {
    let t = s.trim();
    let split = t.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let v: f64 = num.trim().parse().map_err(|_| format!("not a time: {s} (e.g. 20ms, 1s)"))?;
    let scale = match unit.trim() {
        "ns" => 1e-9,
        "us" | "µs" => 1e-6,
        "ms" => 1e-3,
        "s" | "" => 1.0,
        u => return Err(format!("unknown time unit {u} (ns, us, ms, s)")),
    };
    Ok(v * scale)
}

fn parse_u8(s: &str) -> Result<u8, String> {
    let t = s.replace('_', "");
    let r = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u8::from_str_radix(h, 16)
    } else if let Some(b) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        u8::from_str_radix(b, 2)
    } else {
        t.parse()
    };
    r.map_err(|e| format!("{s}: {e}"))
}

#[derive(Clone, Copy, ValueEnum)]
enum ToolArg {
    /// Built in: loads a JTAG firmware into the Nexys 2's USB chip (no driver or tool needed on Linux)
    Usb,
    Openfpgaloader,
    Adept,
}

fn parse_hex_u16(s: &str) -> Result<u16, String> {
    let t = s.trim_start_matches("0x").trim_start_matches("0X");
    u16::from_str_radix(t, 16).map_err(|e| e.to_string())
}

#[derive(Subcommand)]
enum IpCmd {
    /// Clock generator from the 50 MHz oscillator (DCM frequency synthesizer)
    Dcm {
        /// Output frequency in MHz
        #[arg(long)]
        freq: f64,
        /// Input clock in MHz
        #[arg(long, default_value_t = 50.0)]
        clkin: f64,
        /// Entity name
        #[arg(long, default_value = "clk_gen")]
        name: String,
        #[command(flatten)]
        out: IpOut,
    },
    /// Block RAM or ROM, optionally initialised from a .coe/.hex/.mem/.bin file
    Mem {
        #[arg(long, value_enum, default_value = "ram")]
        kind: MemKindArg,
        /// Word width in bits
        #[arg(long)]
        width: u32,
        /// Number of words
        #[arg(long)]
        depth: u32,
        /// Initial contents
        #[arg(long, value_name = "FILE")]
        init: Option<PathBuf>,
        /// Entity name
        #[arg(long, default_value = "mem")]
        name: String,
        #[command(flatten)]
        out: IpOut,
    },
}

#[derive(Args)]
struct IpOut {
    /// Output .vhd file (default: <name>.vhd in the current directory)
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Also add the file to ./nexys.toml
    #[arg(long)]
    add: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum MemKindArg {
    Rom,
    Ram,
    Dual,
}

#[derive(Args, Clone)]
struct InputArgs {
    /// Project file (default: ./nexys.toml when no --source is given)
    project: Option<PathBuf>,
    /// HDL source file (repeatable). Overrides the project's sources
    #[arg(short, long = "source", value_name = "FILE")]
    sources: Vec<PathBuf>,
    /// Constraints file
    #[arg(short, long, value_name = "FILE")]
    ucf: Option<PathBuf>,
    /// Top-level entity (default: detected)
    #[arg(short, long)]
    top: Option<String>,
    /// Board variant
    #[arg(long, value_enum)]
    board: Option<Board>,
    /// Speed grade (the Nexys 2 ships with -4)
    #[arg(long, value_name = "GRADE")]
    speed: Option<String>,
    /// Do not fail on UCF nets missing from the design
    #[arg(long)]
    allow_unmatched_constraints: bool,
}

#[derive(Args)]
struct BuildArgs {
    #[command(flatten)]
    input: InputArgs,
    #[command(flatten)]
    tools: ToolArgs,
    /// Where to write the .bit file
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Directory for intermediate files
    #[arg(long, value_name = "DIR")]
    out_dir: Option<PathBuf>,
    /// Start-up clock: jtag for loading over USB, cclk to boot from Platform Flash
    #[arg(long, value_enum)]
    startup_clk: Option<StartupArg>,
    /// Only print warnings, errors and the result
    #[arg(short, long)]
    quiet: bool,
}

#[derive(Args)]
struct SimArgs {
    #[command(flatten)]
    input: InputArgs,
    /// Testbench entity (default: `[sim] top`, else the only testbench in the sources)
    #[arg(short = 'b', long, value_name = "ENTITY")]
    testbench: Option<String>,
    /// How long to simulate, e.g. 500us or 2ms (default: `[sim] stop_time`, else 1ms)
    #[arg(long, value_name = "TIME")]
    stop_time: Option<String>,
    /// Do not open a waveform viewer
    #[arg(long)]
    no_view: bool,
    /// Only print warnings, errors and the result
    #[arg(short, long)]
    quiet: bool,
}

#[derive(Args)]
struct RtlArgs {
    #[command(flatten)]
    input: InputArgs,
    /// Module to draw (default: the top entity). `--list` shows them.
    #[arg(short, long)]
    module: Option<String>,
    /// Output file (default: `<out_dir>/rtl/<module>.svg`)
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// List the design's modules instead of drawing one
    #[arg(long)]
    list: bool,
}

#[derive(Args, Clone, Default)]
struct ToolArgs {
    /// Toolchain backend
    #[arg(long, value_enum)]
    backend: Option<BackendArg>,
    /// ISE install directory (e.g. C:\Xilinx\14.7 or /opt/Xilinx/14.7)
    #[arg(long, value_name = "DIR", env = "OPEN_NEXYS_ISE")]
    ise_path: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Board {
    #[value(name = "500k")]
    N500k,
    #[value(name = "1200k")]
    N1200k,
}

#[derive(Clone, Copy, ValueEnum)]
enum StartupArg {
    Jtag,
    Cclk,
}

#[derive(Clone, Copy, ValueEnum)]
enum BackendArg {
    Ise,
    Open,
}

impl From<BackendArg> for BackendKind {
    fn from(b: BackendArg) -> Self {
        match b {
            BackendArg::Ise => BackendKind::Ise,
            BackendArg::Open => BackendKind::Open,
        }
    }
}

fn main() -> ExitCode {
    // Started again with administrator rights to set up the USB driver (Windows).
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = open_nexys_core::windriver::run_elevated_child(&args) {
        return ExitCode::from(code as u8);
    }
    let cli = Cli::parse();
    JSON.store(cli.json, std::sync::atomic::Ordering::Relaxed);
    let result = match cli.command {
        Cmd::Build(args) => cmd_build(args),
        Cmd::Check(input) => cmd_check(input),
        Cmd::Sim(args) => cmd_sim(args),
        Cmd::Rtl(args) => cmd_rtl(args),
        Cmd::Doctor(tools) => cmd_doctor(tools),
        Cmd::Init { dir, top, force } => cmd_init(&dir, top, force),
        Cmd::Info { bitfile } => cmd_info(&bitfile),
        Cmd::Program(args) => cmd_program(args),
        Cmd::Emulate(args) => cmd_emulate(args),
        Cmd::Mcs { bitfile, output, keep_startup_clock } => cmd_mcs(&bitfile, output, keep_startup_clock),
        Cmd::Ip(ip) => cmd_ip(ip),
        Cmd::Driver(d) => cmd_driver(d),
        Cmd::Update { check } => cmd_update(check),
        Cmd::Example { name, dir } => cmd_example(name.as_deref(), &dir),
        Cmd::Ucf(args) => cmd_ucf(args),
    };
    match result {
        Ok(code) => code,
        Err(msg) => {
            if json_mode() {
                emit(serde_json::json!({"event": "result", "ok": false, "error": msg}));
            } else {
                eprintln!("{RED}error:{RED:#} {msg}");
            }
            ExitCode::FAILURE
        }
    }
}

fn load_project(input: &InputArgs) -> Result<Project, String> {
    let mut project = match (&input.project, input.sources.is_empty()) {
        (Some(path), _) => {
            let path = if path.is_dir() { path.join(PROJECT_FILE_NAME) } else { path.clone() };
            Project::load(&path).map_err(|e| e.to_string())?
        }
        (None, true) => {
            let path = PathBuf::from(PROJECT_FILE_NAME);
            if !path.is_file() {
                return Err(format!(
                    "no {PROJECT_FILE_NAME} here. Pass sources with -s FILE.vhd -u FILE.ucf, or run `open-nexys init`."
                ));
            }
            Project::load(&path).map_err(|e| e.to_string())?
        }
        (None, false) => Project::new(std::env::current_dir().map_err(|e| e.to_string())?),
    };
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    if !input.sources.is_empty() {
        project.sources = input.sources.iter().map(|p| cwd.join(p)).collect();
    }
    if let Some(ucf) = &input.ucf {
        project.constraints = Some(cwd.join(ucf));
    }
    if let Some(top) = &input.top {
        project.top = Some(top.clone());
    }
    match input.board {
        Some(Board::N500k) => project.device = Device::nexys2_500k(),
        Some(Board::N1200k) => project.device = Device::nexys2_1200k(),
        None => {}
    }
    if let Some(speed) = &input.speed {
        project.device.speed = speed.trim_start_matches('-').to_string();
    }
    if input.allow_unmatched_constraints {
        project.build.allow_unmatched_constraints = true;
    }
    Ok(project)
}

fn print_diagnostics(diags: &[open_nexys_core::Diagnostic]) -> (usize, usize) {
    let mut errors = 0;
    let mut warnings = 0;
    let cwd = std::env::current_dir().unwrap_or_default();
    for d in diags {
        // Paths relative to where the user ran the command are much easier to read.
        let mut d = d.clone();
        if let Some(rel) = d.file.as_deref().and_then(|f| f.strip_prefix(&cwd).ok()) {
            d.file = Some(rel.to_path_buf());
        }
        match d.severity {
            Severity::Error => {
                errors += 1;
                eprintln!("{RED}{d}{RED:#}");
            }
            Severity::Warning => {
                warnings += 1;
                eprintln!("{YELLOW}{d}{YELLOW:#}");
            }
            Severity::Info => eprintln!("{d}"),
        }
    }
    (errors, warnings)
}

fn cmd_check(input: InputArgs) -> Result<ExitCode, String> {
    let project = load_project(&input)?;
    let analysis = project.analyze();
    if json_mode() {
        for d in &analysis.diagnostics {
            emit_diagnostic(Some(&project), d, "check");
        }
        let entity = analysis.top.as_deref().and_then(|t| analysis.scan.entity(t));
        let errors = analysis.diagnostics.iter().filter(|d| d.severity == Severity::Error).count();
        emit(serde_json::json!({
            "event": "result",
            "ok": errors == 0,
            "top": analysis.top,
            "device": project.device.ise_part(),
            "backend": project.build.backend.to_string(),
            "bitstream": analysis.top.as_deref().map(|t| project.output_bit(t).display().to_string()),
            "entities": analysis.scan.entities.iter().map(|e| e.name.clone()).collect::<Vec<_>>(),
            "ports": entity.map(|e| e.ports.iter().map(|p| serde_json::json!({
                "name": p.name,
                "dir": format!("{:?}", p.dir).to_ascii_lowercase(),
                "range": p.range,
            })).collect::<Vec<_>>()),
        }));
        return Ok(if errors == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }
    let (errors, warnings) = print_diagnostics(&analysis.diagnostics);
    if let Some(top) = &analysis.top {
        let ports = analysis.scan.entity(top).map(|e| e.ports.len()).unwrap_or(0);
        println!("top entity: {CYAN}{top}{CYAN:#} ({ports} ports), device {}", project.device.ise_part());
    }
    if errors == 0 {
        println!("{GREEN}check passed{GREEN:#} ({warnings} warning{})", plural(warnings));
        Ok(ExitCode::SUCCESS)
    } else {
        println!("{RED}{errors} error{}{RED:#}, {warnings} warning{}", plural(errors), plural(warnings));
        Ok(ExitCode::FAILURE)
    }
}

fn cmd_build(args: BuildArgs) -> Result<ExitCode, String> {
    let mut project = load_project(&args.input)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    if let Some(b) = args.tools.backend {
        project.build.backend = b.into();
    }
    if let Some(o) = &args.output {
        project.build.output = Some(cwd.join(o));
    }
    if let Some(d) = &args.out_dir {
        project.build.out_dir = cwd.join(d);
    }
    match args.startup_clk {
        Some(StartupArg::Jtag) => project.build.startup_clk = StartupClk::Jtag,
        Some(StartupArg::Cclk) => project.build.startup_clk = StartupClk::Cclk,
        None => {}
    }
    let tools = ToolPaths { ise: args.tools.ise_path.clone(), ..Default::default() };

    let cancel = CancelToken::new();
    let quiet = args.quiet;
    let started = std::time::Instant::now();
    if json_mode() {
        return build_json(&project, &tools, cancel, started);
    }
    let mut on_event = |ev| print_event(quiet, ev);
    match backend::check_and_build(&project, &tools, cancel, &mut on_event) {
        Ok(outcome) => {
            let _ = std::io::stdout().flush();
            println!();
            for (label, value) in &outcome.summary.utilization {
                println!("  {label:<30} {value}");
            }
            match (outcome.summary.timing_met, &outcome.summary.max_frequency) {
                (Some(true), f) => println!(
                    "  {GREEN}timing met{GREEN:#}{}",
                    f.as_ref().map(|f| format!(" (max {f})")).unwrap_or_default()
                ),
                (Some(false), Some(f)) if f.contains("estimated") => {
                    println!(
                        "  {RED}timing NOT met{RED:#} (max {f}): the design may not run at its clock speed"
                    )
                }
                (Some(false), _) => println!("  {RED}timing NOT met{RED:#}: see the .twr report"),
                (None, _) => {}
            }
            println!(
                "{GREEN}bitstream ready:{GREEN:#} {} ({:.0}s, {} warning{})",
                outcome.bitstream.display(),
                started.elapsed().as_secs_f64(),
                outcome.summary.warnings,
                plural(outcome.summary.warnings)
            );
            Ok(ExitCode::SUCCESS)
        }
        Err(BuildError::Precheck(_)) => Err("the design has errors (listed above); nothing was built".into()),
        Err(BuildError::StageFailed { stage, code, errors, hint }) => {
            eprintln!();
            eprintln!(
                "{RED}{stage} failed{}{RED:#}",
                code.map(|c| format!(" (exit code {c})")).unwrap_or_default()
            );
            if let Some(first) = errors.first() {
                eprintln!("  first error: {first}");
            }
            if let Some(h) = hint {
                eprintln!("  {CYAN}hint:{CYAN:#} {h}");
            }
            Ok(ExitCode::FAILURE)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn print_event(quiet: bool, ev: BuildEvent) {
    match ev {
        BuildEvent::StageStarted { name, index, total } => {
            println!("{CYAN}[{}/{}] {name}{CYAN:#}", index + 1, total);
        }
        BuildEvent::Output { line, kind } => match kind {
            LineKind::Error => eprintln!("{RED}{line}{RED:#}"),
            LineKind::Warning => eprintln!("{YELLOW}{line}{YELLOW:#}"),
            LineKind::Normal if !quiet => println!("{DIM}{line}{DIM:#}"),
            LineKind::Normal => {}
        },
        BuildEvent::StageFinished { .. } => {}
        BuildEvent::Info(msg) => {
            if !quiet {
                println!("{msg}");
            }
        }
        BuildEvent::Notice(msg) => eprintln!("{YELLOW}note:{YELLOW:#} {msg}"),
    }
}

fn cmd_rtl(args: RtlArgs) -> Result<ExitCode, String> {
    use open_nexys_core::rtl;
    let project = load_project(&args.input)?;
    let analysis = project.analyze();
    let top = analysis.top.clone().ok_or("no top entity found; set `top` in nexys.toml")?;
    let cancel = CancelToken::new();
    let tools = ToolPaths::default();
    let result = rtl::export(&project, &tools, &top, &cancel, &mut |ev| {
        if json_mode() {
            json_event(&project, "rtl", ev)
        } else {
            print_event(true, ev)
        }
    });
    let path = match result {
        Ok(p) => p,
        Err(BuildError::StageFailed { errors, .. }) => {
            return Err(errors.first().cloned().unwrap_or_else(|| "Yosys could not read the design".into()))
        }
        Err(e) => return Err(e.to_string()),
    };
    let mut nl = rtl::Netlist::load(&path)?;
    let entities: Vec<rtl::EntityNames> =
        analysis.scan.entities.iter().map(|e| (e.name.clone(), e.generics.clone())).collect();
    nl.name_modules(&entities);
    if args.list {
        for (name, m) in &nl.modules {
            let mark = if *name == nl.top { " (top)" } else { "" };
            if json_mode() {
                emit(serde_json::json!({"event": "module", "name": nl.name_of(name), "id": name,
                    "top": *name == nl.top, "cells": m.cells.len()}));
            } else {
                println!("{}{mark}: {} cells", nl.name_of(name), m.cells.len());
            }
        }
        if json_mode() {
            emit(serde_json::json!({"event": "result", "ok": true, "netlist": path.display().to_string()}));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let module = match &args.module {
        Some(m) => {
            nl.find(m).ok_or_else(|| format!("no module {m} in the design; `--list` shows them"))?.to_string()
        }
        None => nl.top.clone(),
    };
    let sch = rtl::Schematic::layout(&nl, &module)?;
    let shown = nl.name_of(&module).to_string();
    let file: String =
        shown.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    let out = args.output.unwrap_or_else(|| path.with_file_name(format!("{}.svg", file.trim_matches('_'))));
    let module = shown;
    std::fs::write(&out, sch.to_svg()).map_err(|e| format!("writing {}: {e}", out.display()))?;
    if json_mode() {
        emit(serde_json::json!({"event": "result", "ok": true, "svg": out.display().to_string(),
            "netlist": path.display().to_string(), "module": module}));
    } else {
        println!(
            "{GREEN}RTL schematic of {module}{GREEN:#}: {} ({} cells, {} wires)",
            out.display(),
            sch.nodes
                .iter()
                .filter(|n| matches!(n.kind, rtl::NodeKind::Cell | rtl::NodeKind::Instance))
                .count(),
            sch.wires.len()
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_sim(args: SimArgs) -> Result<ExitCode, String> {
    use open_nexys_core::sim;
    let project = load_project(&args.input)?;
    let opts = sim::SimOptions { testbench: args.testbench, stop_time: args.stop_time };
    let tools = ToolPaths::default();
    let cancel = CancelToken::new();
    let quiet = args.quiet;
    let result = if json_mode() {
        sim::simulate(&project, &tools, &opts, &cancel, &mut |ev| json_event(&project, "sim", ev))
    } else {
        sim::simulate(&project, &tools, &opts, &cancel, &mut |ev| print_event(quiet, ev))
    };
    let out = match result {
        Ok(out) => out,
        Err(BuildError::Precheck(diags)) if !json_mode() => {
            print_diagnostics(&diags);
            return Err("nothing was simulated".into());
        }
        Err(BuildError::Precheck(diags)) => {
            for d in &diags {
                emit_diagnostic(Some(&project), d, "sim");
            }
            let msg = diags.first().map(|d| d.message.clone()).unwrap_or_default();
            return Err(msg);
        }
        Err(BuildError::StageFailed { hint, .. }) => {
            return Err(hint.unwrap_or_else(|| "simulation failed".into()));
        }
        Err(e) => return Err(e.to_string()),
    };
    let viewer = if args.no_view || json_mode() { None } else { sim::find_viewer() };
    if json_mode() {
        emit(serde_json::json!({"event": "result", "ok": out.passed, "testbench": out.testbench,
            "wave": out.wave.display().to_string(), "errors": out.errors, "warnings": out.warnings,
            "stop_time_fs": out.stop_time, "hit_stop_time": out.hit_stop_time,
            "viewer": sim::find_viewer().map(|v| v.display().to_string())}));
    } else {
        if out.passed {
            println!(
                "{GREEN}simulation passed{GREEN:#}: {} ({} warning{})",
                out.testbench,
                out.warnings,
                plural(out.warnings)
            );
        } else {
            println!(
                "{RED}simulation failed{RED:#}: {} ({} error{}, {} warning{})",
                out.testbench,
                out.errors,
                plural(out.errors),
                out.warnings,
                plural(out.warnings)
            );
        }
        if out.hit_stop_time {
            let at = out.stop_time.map(open_nexys_core::wave::format_time).unwrap_or_default();
            println!(
                "{DIM}ran for {at}, the stop time; checks after that never ran (raise it with --stop-time or [sim] stop_time){DIM:#}"
            );
        }
        println!("waveform: {}", out.wave.display());
        match &viewer {
            Some(v) => {
                if let Err(e) = sim::open_viewer(v, &out.wave) {
                    eprintln!("{YELLOW}note:{YELLOW:#} could not start {}: {e}", v.display());
                }
            }
            None if !args.no_view => println!(
                "{DIM}no waveform viewer found; install Surfer (https://surfer-project.org) or GTKWave to look at it{DIM:#}"
            ),
            None => {}
        }
    }
    Ok(if out.passed { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn cmd_doctor(tools: ToolArgs) -> Result<ExitCode, String> {
    use open_nexys_core::program::{find_tool, ProgramOptions, ToolKind};
    let paths = ToolPaths { ise: tools.ise_path, ..Default::default() };
    let kinds: Vec<BackendKind> = match tools.backend {
        Some(b) => vec![b.into()],
        None => BackendKind::ALL.to_vec(),
    };
    let mut any_ok = false;
    for kind in kinds {
        let status = backend::make_backend(kind, &paths).probe();
        any_ok |= status.ok;
        if json_mode() {
            emit(
                serde_json::json!({"event": "toolchain", "backend": kind.to_string(), "label": kind.label(),
                "ok": status.ok, "summary": status.summary, "details": status.details}),
            );
            continue;
        }
        let mark = if status.ok { format!("{GREEN}ok{GREEN:#}") } else { format!("{RED}--{RED:#}") };
        println!("[{mark}] {} ({kind}): {}", kind.label(), status.summary);
        for d in status.details {
            println!("       {d}");
        }
    }
    let popts = ProgramOptions::default();
    for t in [ToolKind::OpenFpgaLoader, ToolKind::Adept] {
        let found = find_tool(t, &popts);
        if json_mode() {
            emit(serde_json::json!({"event": "programmer", "tool": t.to_string(),
                "path": found.as_ref().map(|p| p.display().to_string())}));
        } else {
            match &found {
                Some(p) => println!("[{GREEN}ok{GREEN:#}] programmer {t}: {}", p.display()),
                None => println!("[{RED}--{RED:#}] programmer {t}: not found"),
            }
        }
    }
    // The built-in programmer needs no install; report whether it sees a board.
    let usb = if open_nexys_core::usbjtag::detect().is_none() {
        "built in (no Nexys 2 connected right now)".to_string()
    } else if cfg!(windows) {
        let state = open_nexys_core::windriver::describe().join("; ");
        if open_nexys_core::windriver::usable() {
            format!("built in, Nexys 2 connected ({state})")
        } else {
            format!("built in, Nexys 2 connected ({state}); run `open-nexys driver install` to use it")
        }
    } else {
        "built in, Nexys 2 connected".to_string()
    };
    if json_mode() {
        emit(serde_json::json!({"event": "programmer", "tool": ToolKind::Usb.to_string(), "path": usb}));
    } else {
        println!("[{GREEN}ok{GREEN:#}] programmer {}: {usb}", ToolKind::Usb);
    }
    if json_mode() {
        emit(serde_json::json!({"event": "result", "ok": any_ok}));
    } else if !any_ok {
        println!("\nNo working toolchain. Fix a \"problem:\" listed above, or install ISE 14.7 WebPACK (docs/INSTALL_ISE.md) or OSS CAD Suite (docs/OPEN_FLOW.md).");
    }
    Ok(if any_ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn cmd_driver(cmd: DriverCmd) -> Result<ExitCode, String> {
    use open_nexys_core::windriver;
    if !cfg!(windows) {
        return Err("only Windows needs a USB driver for the board; on Linux `open-nexys program` sets up access by itself".into());
    }
    let mut log = |line: String| {
        if json_mode() {
            emit(serde_json::json!({"event": "log", "level": "info", "line": line}));
        } else {
            println!("{line}");
        }
    };
    let result = match cmd {
        DriverCmd::Status => {
            let lines = windriver::describe();
            if lines.is_empty() {
                log("No Nexys 2 connected".into());
            }
            for l in lines {
                log(l);
            }
            Ok(())
        }
        DriverCmd::Install => {
            if !windriver::is_elevated() {
                log("Asking for administrator permission to install the driver…".into());
            }
            windriver::install_elevated(&mut log)
        }
        DriverCmd::Remove => windriver::remove_elevated(&mut log),
    };
    result?;
    if json_mode() {
        emit(serde_json::json!({"event": "result", "ok": true}));
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_init(dir: &Path, top: Option<String>, force: bool) -> Result<ExitCode, String> {
    let dir = std::path::absolute(dir).map_err(|e| e.to_string())?;
    let target = dir.join(PROJECT_FILE_NAME);
    if target.exists() && !force {
        return Err(format!("{} already exists (use --force to overwrite)", target.display()));
    }
    let mut sources = Vec::new();
    let mut ucfs = Vec::new();
    collect_files(&dir, 0, &mut sources, &mut ucfs);
    sources.sort();
    ucfs.sort();
    if sources.is_empty() {
        return Err(format!("no .vhd/.vhdl/.v files found in {}", dir.display()));
    }
    let mut project = Project::new(&dir);
    project.name = dir.file_name().map(|n| n.to_string_lossy().into_owned());
    project.sources = sources;
    let scan = vhdl::scan_files(&project.sources).map_err(|e| e.to_string())?;
    project.top = top.or_else(|| scan.guess_top().map(|e| e.name.clone()));
    project.constraints = ucfs.first().cloned();
    let top_entity = project.top.as_deref().and_then(|t| scan.entity(t));
    if let (false, Some(entity)) = (ucfs.is_empty(), top_entity) {
        // Several UCFs are often a design's own plus the board's master UCF: take the one
        // whose nets best match the top entity's ports.
        let fits: Vec<(PathBuf, usize, usize)> = ucfs
            .iter()
            .map(|p| {
                let text =
                    std::fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                let (m, t) = open_nexys_core::check::ucf_match(&open_nexys_core::ucf::parse(&text).0, entity);
                (p.clone(), m, t)
            })
            .collect();
        // Most matching nets first, then the fewest extra nets.
        let best = fits.iter().max_by_key(|(_, m, t)| (*m, std::cmp::Reverse(t - m))).cloned();
        if let Some((path, matched, total)) = best {
            if ucfs.len() > 1 {
                eprintln!(
                    "{YELLOW}warning:{YELLOW:#} several .ucf files found; using {} ({matched} of its {total} pin nets are ports of `{}`)",
                    path.display(),
                    entity.name
                );
            }
            // A board master UCF lists every pin; the design uses only some of them.
            if matched > 0 && matched < total {
                project.build.allow_unmatched_constraints = true;
                eprintln!(
                    "{YELLOW}note:{YELLOW:#} {} assigns pins to {} nets the design does not have (a board master UCF?), so `allow_unmatched_constraints = true` is set",
                    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    total - matched
                );
            }
            project.constraints = Some(path);
        }
    } else if ucfs.len() > 1 {
        eprintln!("{YELLOW}warning:{YELLOW:#} several .ucf files found; using {}", ucfs[0].display());
    }
    if project.top.is_none() {
        let names: Vec<_> = scan.top_candidates().iter().map(|e| e.name.clone()).collect();
        eprintln!(
            "{YELLOW}warning:{YELLOW:#} could not pick a top entity (candidates: {}); edit `top` in the file",
            names.join(", ")
        );
    }
    project.save(&target).map_err(|e| e.to_string())?;
    println!("{GREEN}wrote{GREEN:#} {}", target.display());
    print!("{}", project.to_toml());
    Ok(ExitCode::SUCCESS)
}

fn collect_files(dir: &Path, depth: usize, sources: &mut Vec<PathBuf>, ucfs: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        if p.is_dir() {
            // Skip build output and ISE's scratch directories.
            if depth < 3
                && !name.starts_with('.')
                && !matches!(name.as_str(), "build" | "xst" | "_ngo" | "_xmsgs" | "iseconfig" | "ipcore_dir")
            {
                collect_files(&p, depth + 1, sources, ucfs);
            }
            continue;
        }
        match p.extension().and_then(|x| x.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("vhd" | "vhdl" | "v") => sources.push(p),
            Some("ucf") => ucfs.push(p),
            _ => {}
        }
    }
}

fn cmd_example(name: Option<&str>, dir: &Path) -> Result<ExitCode, String> {
    use open_nexys_core::examples::{find, EXAMPLES};
    let Some(name) = name else {
        if json_mode() {
            for e in EXAMPLES {
                emit(
                    serde_json::json!({ "event": "example", "name": e.name, "title": e.title, "about": e.about }),
                );
            }
        } else {
            for e in EXAMPLES {
                println!("{CYAN}{:<22}{CYAN:#} {}", e.name, e.title);
                println!("{:<22} {}", "", e.about);
            }
            println!("\nCopy one with `open-nexys example <name>`.");
        }
        return Ok(ExitCode::SUCCESS);
    };
    let names = || EXAMPLES.iter().map(|e| e.name).collect::<Vec<_>>().join(", ");
    let e = find(name).ok_or_else(|| format!("no example {name} (there are: {})", names()))?;
    let path = e.install(dir).map_err(|err| format!("copying {} into {}: {err}", e.name, dir.display()))?;
    if json_mode() {
        emit(serde_json::json!({ "event": "example", "name": e.name, "project": path }));
    } else {
        println!("{} copied to {}", e.title, path.parent().unwrap_or(dir).display());
        let p = path.display();
        println!("Build it with `open-nexys build --project {p}`, or run it on the emulated board with");
        println!("`open-nexys emulate --project {p}`.");
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_update(check: bool) -> Result<ExitCode, String> {
    use open_nexys_core::update;
    update::cleanup();
    let install = update::Install::detect();
    let r = update::latest()?;
    let newer = r.is_newer();
    let can = r.asset_for(&install).is_some();
    if json_mode() {
        emit(serde_json::json!({
            "event": "update", "current": update::current(), "latest": r.version,
            "newer": newer, "page": r.page, "install": install.describe(), "can_update": can,
        }));
    }
    if !newer {
        if !json_mode() {
            println!("Open Nexys {} is the latest release.", update::current());
        }
        return Ok(ExitCode::SUCCESS);
    }
    if !json_mode() {
        println!("Open Nexys {} is available (this is {}): {}", r.version, update::current(), r.page);
    }
    if check {
        return Ok(ExitCode::SUCCESS);
    }
    if !can {
        return Err(format!(
            "{} cannot update itself (not a release download, or the release lacks its file): \
             download {} from {}",
            install.describe(),
            r.version,
            r.page
        ));
    }
    let mut last = u64::MAX;
    update::update(&install, &r, &mut |done, total| {
        let pct = (done * 100).checked_div(total).unwrap_or(0);
        if pct != last && !json_mode() {
            last = pct;
            eprint!("\rDownloading: {pct}%");
        }
    })?;
    if !json_mode() {
        eprintln!();
        println!("Updated {} to {}.", install.describe(), r.version);
    } else {
        emit(serde_json::json!({"event": "result", "ok": true, "updated": r.version}));
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_info(path: &Path) -> Result<ExitCode, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let h = bitfile::parse_header(&data).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("design:  {}", h.design);
    println!("part:    {}", h.part);
    println!("built:   {} {}", h.date, h.time);
    println!("config:  {} bytes at offset {}", h.data_len, h.data_offset);
    for (label, d) in [("Nexys 2 500K", Device::nexys2_500k()), ("Nexys 2 1200K", Device::nexys2_1200k())] {
        if h.matches(&d.part, &d.package) {
            println!("board:   {GREEN}{label}{GREEN:#}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_ucf(args: UcfArgs) -> Result<ExitCode, String> {
    use open_nexys_core::pinplan;
    let project = load_project(&args.input)?;
    let analysis = project.analyze();
    let top = analysis.top.as_deref().and_then(|t| analysis.scan.entity(t)).ok_or_else(|| {
        let why: Vec<String> = analysis
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error && d.file.is_none())
            .map(|d| d.message.clone())
            .collect();
        format!(
            "no top entity to plan pins for{}",
            if why.is_empty() { String::new() } else { format!(": {}", why.join("; ")) }
        )
    })?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let output = args.output.as_ref().map(|o| cwd.join(o));
    if let Some(out) = output.as_ref().filter(|o| o.exists() && !args.force) {
        return Err(format!("{} already exists (use --force to overwrite)", out.display()));
    }
    let source = if args.fresh { None } else { project.constraints.as_deref() };
    let (mut plan, report) = pinplan::plan_from_file(top, &project.device, source)?;
    let kept = plan.assigned();
    let matched = plan.auto_assign();
    let text = plan.to_ucf();
    let unassigned: Vec<String> = plan.rows.iter().filter(|r| r.loc.is_empty()).map(|r| r.net()).collect();
    let dropped = report.map(|r| r.dropped).unwrap_or_default();
    let problems: Vec<_> = plan
        .check(top, open_nexys_core::check::CheckOptions::default())
        .into_iter()
        .map(|(_, d)| d)
        .filter(|d| d.severity == Severity::Error)
        .collect();
    if let Some(out) = &output {
        std::fs::write(out, &text).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    }
    if json_mode() {
        emit(serde_json::json!({
            "event": "result",
            "ok": problems.is_empty(),
            "top": plan.top,
            "assigned": plan.assigned(),
            "total": plan.rows.len(),
            "kept": kept,
            "matched": matched,
            "unassigned": unassigned,
            "dropped": dropped,
            "errors": problems.iter().map(|d| d.message.clone()).collect::<Vec<_>>(),
            "output": output.as_ref().map(|o| o.display().to_string()),
            "ucf": output.is_none().then_some(&text),
        }));
    } else {
        if output.is_none() {
            print!("{text}");
            let _ = std::io::stdout().flush();
        }
        print_diagnostics(&problems);
        eprintln!(
            "{}/{} I/Os assigned ({kept} from {}, {matched} matched by name) for `{}`",
            plan.assigned(),
            plan.rows.len(),
            source.map(|p| p.display().to_string()).unwrap_or_else(|| "no .ucf".into()),
            plan.top
        );
        if !unassigned.is_empty() {
            eprintln!("{YELLOW}unassigned:{YELLOW:#} {}", unassigned.join(", "));
        }
        if !plan.unexpanded.is_empty() {
            eprintln!(
                "{YELLOW}note:{YELLOW:#} the width of {} is unknown (a type from a package); add their pins by hand",
                plan.unexpanded.join(", ")
            );
        }
        if !dropped.is_empty() {
            eprintln!(
                "{YELLOW}note:{YELLOW:#} left out nets that are not ports of `{}`: {}",
                plan.top,
                dropped.join(", ")
            );
        }
        if let Some(out) = &output {
            eprintln!("{GREEN}wrote{GREEN:#} {}", out.display());
        }
    }
    Ok(if problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// The bitstream of the project (`--project`, or the one in the current directory): its
/// top entity's build output, or the build folder's only `.bit`.
fn project_bitfile(project: &Option<PathBuf>) -> Result<PathBuf, String> {
    let input = InputArgs {
        project: project.clone(),
        sources: Vec::new(),
        ucf: None,
        top: None,
        board: None,
        speed: None,
        allow_unmatched_constraints: false,
    };
    let project = load_project(&input)?;
    let analysis = project.analyze();
    match analysis.top {
        Some(top) => {
            let bit = project.output_bit(&top);
            if !bit.is_file() {
                return Err(format!("{} does not exist yet; run `open-nexys build` first", bit.display()));
            }
            Ok(bit)
        }
        // No top entity to name the file after: the build folder's only bitstream.
        None => {
            let mut bits: Vec<PathBuf> = std::fs::read_dir(project.work_dir())
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bit")))
                .collect();
            if let Some(out) = project.build.output.as_ref().map(|o| project.root.join(o)) {
                if out.is_file() && !bits.contains(&out) {
                    bits.push(out);
                }
            }
            match bits.len() {
                1 => Ok(bits.remove(0)),
                0 => Err(
                    "cannot tell which bitstream to load and the build folder has none; pass the .bit file"
                        .into(),
                ),
                _ => Err(format!(
                    "cannot tell which bitstream to load ({} found in {}); pass the .bit file",
                    bits.len(),
                    project.work_dir().display()
                )),
            }
        }
    }
}

/// The project's sources, compiled for the emulator (`Err`: why not).
fn source_emulator(project: &Option<PathBuf>) -> Result<open_nexys_core::emulate::Emulator, String> {
    let input = InputArgs {
        project: project.clone(),
        sources: Vec::new(),
        ucf: None,
        top: None,
        board: None,
        speed: None,
        allow_unmatched_constraints: false,
    };
    let project = load_project(&input)?;
    let top = project.analyze().top.ok_or("no top entity found")?;
    open_nexys_core::emulate::from_project(
        &project,
        &ToolPaths::default(),
        &top,
        &CancelToken::new(),
        &mut |_| {},
    )
}

fn cmd_emulate(args: EmulateArgs) -> Result<ExitCode, String> {
    use open_nexys_core::emulate::{digit_char, Emulator, Inputs, CLOCK_HZ};
    let (mut emu, bit) = match args.bitfile {
        Some(b) => (Emulator::load(&b)?, Some(b)),
        None => match (args.bitstream, source_emulator(&args.project)) {
            (false, Ok(e)) => (e, None),
            (gates, why) => {
                let bit = project_bitfile(&args.project).map_err(|e| match (&why, gates) {
                    (Err(why), false) => format!("the sources could not be compiled: {why}"),
                    _ => e,
                })?;
                if let (false, Err(why)) = (gates, why) {
                    if !json_mode() {
                        eprintln!("note: running the bitstream gate by gate: the sources could not be compiled ({why})");
                    }
                }
                (Emulator::load(&bit)?, Some(bit))
            }
        },
    };
    let buttons = args.btn.iter().fold(0u8, |a, &b| a | 1 << b);
    let cycles = (args.time * CLOCK_HZ as f64).round().max(1.0) as u64;
    let started = std::time::Instant::now();
    // The last 20 ms is what the eye would see: earlier windows only advance the design.
    let window = cycles.min(CLOCK_HZ / 50);
    let inputs = Inputs { switches: args.sw, buttons, ..Default::default() };
    emu.run(cycles - window, inputs);
    let f = emu.run(window, inputs);
    let secs = started.elapsed().as_secs_f64();
    let display: String = f.digits.iter().rev().map(|d| d.as_ref().map(digit_char).unwrap_or(' ')).collect();
    if json_mode() {
        emit(serde_json::json!({
            "event": "emulate", "bitfile": bit, "engine": emu.engine(), "board": emu.board.name, "seconds": emu.seconds(),
            "leds": f.leds, "display": display, "unmodeled_pins": emu.unmodeled,
        }));
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "{} ({}): {:.6} s simulated in {secs:.1} s ({:.2} M cycles/s)",
        emu.board.name,
        if bit.is_some() { "bitstream" } else { "sources" },
        emu.seconds(),
        cycles as f64 / secs / 1e6
    );
    let leds: Vec<String> = (0..8)
        .rev()
        .map(|i| match f.leds[i] {
            b if b >= 0.99 => "●".to_string(),
            b if b <= 0.01 => "○".to_string(),
            b => format!("{:.0}%", b * 100.0),
        })
        .collect();
    println!("LD7..LD0  {}", leds.join(" "));
    if f.digits.iter().any(Option::is_some) {
        let dps: String =
            f.digits.iter().rev().map(|d| if d.is_some_and(|d| d.dp >= 0.5) { '.' } else { ' ' }).collect();
        println!(
            "display   [{display}]{}",
            if dps.trim().is_empty() { String::new() } else { format!(" dp [{dps}]") }
        );
    }
    if !emu.unmodeled.is_empty() {
        println!("note: the design also reads {} (held at 0)", emu.unmodeled.join(", "));
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_program(args: ProgramArgs) -> Result<ExitCode, String> {
    use open_nexys_core::program::{self, ProgramOptions, Target, ToolKind};
    let bit = match args.bitfile {
        Some(b) => b,
        None => project_bitfile(&args.project)?,
    };
    let opts = ProgramOptions {
        tool: args.tool.map(|t| match t {
            ToolArg::Openfpgaloader => ToolKind::OpenFpgaLoader,
            ToolArg::Adept => ToolKind::Adept,
            ToolArg::Usb => ToolKind::Usb,
        }),
        cable: args.cable,
        pid: args.pid,
        adept_device: args.device,
        ..Default::default()
    };
    let target = if args.flash { Target::Flash } else { Target::Fpga };
    let cancel = CancelToken::new();
    let report = program::program(&bit, target, &opts, &cancel, &mut |l| {
        if json_mode() {
            emit(serde_json::json!({"event": "log", "level": "info", "line": l}));
        } else {
            println!("{DIM}{l}{DIM:#}");
        }
    })
    .map_err(|e| e.to_string())?;
    if json_mode() {
        emit(serde_json::json!({"event": "result", "ok": true, "tool": report.tool.to_string(),
            "device": report.device.name, "file": report.file.display().to_string(),
            "target": if args.flash { "flash" } else { "fpga" }, "booted": report.booted}));
        return Ok(ExitCode::SUCCESS);
    }
    match target {
        Target::Fpga => println!(
            "{GREEN}FPGA configured{GREEN:#} with {} via {} ({})",
            report.file.display(),
            report.tool,
            report.device.name
        ),
        Target::Flash => match report.booted {
            Some(true) => println!(
                "{GREEN}Platform Flash written{GREEN:#} ({}) via {}; the FPGA booted from it and the design now loads at every power-up.",
                report.device.name, report.tool
            ),
            Some(false) => println!(
                "{GREEN}Platform Flash written and verified{GREEN:#} ({}) via {}, {YELLOW}but the FPGA did not boot from it{YELLOW:#}: set the board's MODE jumper to ROM and press PROG (or power-cycle the board).",
                report.device.name, report.tool
            ),
            None => println!(
                "{GREEN}Platform Flash written{GREEN:#} ({}) via {}. With the board's MODE jumper on ROM, the design loads at power-up (or press PROG).",
                report.device.name, report.tool
            ),
        },
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_mcs(bit: &Path, output: Option<PathBuf>, keep: bool) -> Result<ExitCode, String> {
    use open_nexys_core::flash::{self, StartupClock};
    let mut data = std::fs::read(bit).map_err(|e| format!("{}: {e}", bit.display()))?;
    let clk = flash::startup_clock(&data).map_err(|e| e.to_string())?;
    if clk != StartupClock::Cclk && !keep {
        println!("{YELLOW}note:{YELLOW:#} the bitstream starts up on {clk}; the flash image uses CCLK so the FPGA can boot from it");
        data = flash::with_startup_clock(&data, StartupClock::Cclk).map_err(|e| e.to_string())?;
    }
    let mcs = flash::bit_to_mcs(&data, flash::XCF04S_BYTES).map_err(|e| e.to_string())?;
    let out = output.unwrap_or_else(|| bit.with_extension("mcs"));
    std::fs::write(&out, mcs).map_err(|e| format!("{}: {e}", out.display()))?;
    let h = bitfile::parse_header(&data).map_err(|e| e.to_string())?;
    println!(
        "{GREEN}wrote{GREEN:#} {} ({} of {} bytes of the XCF04S used)",
        out.display(),
        h.data_len,
        flash::XCF04S_BYTES
    );
    Ok(ExitCode::SUCCESS)
}

fn cmd_ip(ip: IpCmd) -> Result<ExitCode, String> {
    use open_nexys_core::ip;
    let (name, vhdl, out, summary) = match ip {
        IpCmd::Dcm { freq, clkin, name, out } => {
            let (v, s) = ip::dcm(&name, clkin, freq).map_err(|e| e.to_string())?;
            let summary = format!(
                "{name}: {clkin} MHz x {} / {} = {:.6} MHz ({:+.0} ppm)",
                s.multiply,
                s.divide,
                s.out_mhz,
                s.error_ppm(freq)
            );
            (name, v, out, summary)
        }
        IpCmd::Mem { kind, width, depth, init, name, out } => {
            let init = match init {
                Some(p) => {
                    let bytes = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                    ip::read_init(&p.to_string_lossy(), &bytes, width).map_err(|e| e.to_string())?
                }
                None => Vec::new(),
            };
            let kind = match kind {
                MemKindArg::Rom => ip::MemKind::Rom,
                MemKindArg::Ram => ip::MemKind::Ram,
                MemKindArg::Dual => ip::MemKind::DualPort,
            };
            let spec = ip::MemSpec { name: name.clone(), kind, width, depth, init };
            let v = ip::memory(&spec).map_err(|e| e.to_string())?;
            let n = spec.brams_needed();
            if n > ip::BRAMS_XC3S500E {
                println!(
                    "{YELLOW}warning:{YELLOW:#} needs about {n} block RAMs; the Nexys 2 500K has {} (1200K: {})",
                    ip::BRAMS_XC3S500E,
                    ip::BRAMS_XC3S1200E
                );
            }
            let summary =
                format!("{name}: {depth} x {width} bits, ~{n} RAMB16, {} initial words", spec.init.len());
            (name, v, out, summary)
        }
    };
    let path = out.output.unwrap_or_else(|| PathBuf::from(format!("{name}.vhd")));
    std::fs::write(&path, vhdl).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("{GREEN}wrote{GREEN:#} {} ({summary})", path.display());
    if out.add {
        let pf = PathBuf::from(PROJECT_FILE_NAME);
        let mut project = Project::load(&pf).map_err(|e| e.to_string())?;
        let abs = std::path::absolute(&path).map_err(|e| e.to_string())?;
        if !project.sources.contains(&abs) {
            project.sources.push(abs);
            project.save(&pf).map_err(|e| e.to_string())?;
            println!("added to {PROJECT_FILE_NAME}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// One build or simulation event as JSON; tool messages with a file and line also become
/// `diagnostic` events.
fn json_event(project: &Project, source: &str, ev: BuildEvent) {
    match ev {
        BuildEvent::StageStarted { name, index, total } => {
            emit(serde_json::json!({"event": "stage", "name": name, "index": index, "total": total}))
        }
        BuildEvent::Output { line, kind } => {
            let level = match kind {
                LineKind::Error => "error",
                LineKind::Warning => "warning",
                LineKind::Normal => "info",
            };
            if let Some(d) = open_nexys_core::diagnostics::parse_tool_line(&line) {
                emit_diagnostic(Some(project), &d, source);
            }
            emit(serde_json::json!({"event": "log", "level": level, "line": line}));
        }
        BuildEvent::StageFinished { name, ok } => {
            emit(serde_json::json!({"event": "stage_done", "name": name, "ok": ok}))
        }
        BuildEvent::Info(line) => emit(serde_json::json!({"event": "log", "level": "info", "line": line})),
        BuildEvent::Notice(line) => {
            emit(serde_json::json!({"event": "log", "level": "warning", "notice": true, "line": line}))
        }
    }
}

fn build_json(
    project: &Project,
    tools: &ToolPaths,
    cancel: CancelToken,
    started: std::time::Instant,
) -> Result<ExitCode, String> {
    let mut on_event = |ev| json_event(project, "build", ev);
    let result = backend::check_and_build(project, tools, cancel, &mut on_event);
    let seconds = started.elapsed().as_secs_f64();
    match result {
        Ok(o) => {
            emit(serde_json::json!({
                "event": "result",
                "ok": true,
                "bitstream": o.bitstream.display().to_string(),
                "layout": o.layout.as_ref().map(|p| p.display().to_string()),
                "seconds": seconds,
                "warnings": o.summary.warnings,
                "utilization": o.summary.utilization.iter().map(|(k, v)| serde_json::json!({"label": k, "value": v})).collect::<Vec<_>>(),
                "timing_met": o.summary.timing_met,
                "max_frequency": o.summary.max_frequency,
            }));
            Ok(ExitCode::SUCCESS)
        }
        Err(BuildError::StageFailed { stage, errors, hint, .. }) => {
            emit(serde_json::json!({
                "event": "result", "ok": false, "seconds": seconds, "stage": stage,
                "error": errors.first().cloned().unwrap_or_else(|| format!("{stage} failed")),
                "hint": hint,
            }));
            Ok(ExitCode::FAILURE)
        }
        Err(BuildError::Precheck(_)) => {
            emit(serde_json::json!({"event": "result", "ok": false, "seconds": seconds, "stage": "check",
                "error": "the design has errors; nothing was built"}));
            Ok(ExitCode::FAILURE)
        }
        Err(e) => {
            emit(
                serde_json::json!({"event": "result", "ok": false, "seconds": seconds, "error": e.to_string()}),
            );
            Ok(ExitCode::FAILURE)
        }
    }
}
