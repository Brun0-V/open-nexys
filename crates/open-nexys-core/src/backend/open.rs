//! Open-source backend: no Xilinx tools involved.
//!
//! 1. **Synthesis**: GHDL (through Yosys' `ghdl` plugin) reads the VHDL, and Yosys
//!    maps it to Spartan-3E primitives (`synth_xilinx -family xc3se`).
//! 2. **Place & route + bitstream**: `open-nexys-fabric`, built on the Project Combine
//!    device database. Packs LUTs and flip-flops into slices, places them by simulated
//!    annealing, routes with a negotiated-congestion router and writes the `.bit` file.
//! 3. **Self-check**: the bitstream is rebuilt from its own configuration bits and
//!    simulated against the netlist before it is written.
//!
//! Supported: logic, carry chains, LUT RAM and shift registers, block RAM, multipliers,
//! DCMs, global clock buffers, tristate and bidirectional pins, single-ended IO standards
//! (`IOSTANDARD`/`DRIVE`/`SLEW` from the UCF). Timing is *estimated* from the data sheet
//! (Project Combine has no Spartan-3E speed data). Clocks must enter on a global clock
//! pin or come from a DCM.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::synth_cache::SynthCache;
use super::{
    Backend, BackendKind, BuildError, BuildEvent, BuildOutcome, BuildRequest, BuildSummary, LineKind,
    ToolPaths, ToolchainStatus,
};
use crate::project::StartupClk;
use crate::runner::{run_streaming, CancelToken, RunError};
use crate::ucf;
use crate::util::{find_tool_exe, tool_command};
use crate::vhdl::is_vhdl;

/// Cycles of self-check simulation run on every open build.
const SELF_CHECK_CYCLES: usize = 2000;

pub struct OpenBackend {
    tools: ToolPaths,
}

impl OpenBackend {
    pub fn new(tools: ToolPaths) -> Self {
        Self { tools }
    }

    fn yosys(&self) -> Option<PathBuf> {
        self.tools
            .yosys
            .clone()
            .or_else(|| std::env::var_os("OPEN_NEXYS_YOSYS").map(PathBuf::from))
            .or_else(|| find_tool_exe("yosys"))
    }

    /// Whether Yosys can run the `ghdl` command, and whether it needs `-m ghdl` for it.
    /// Elaborates a one-line entity: option-only invocations do not tell the cases apart.
    fn ghdl_plugin(&self, yosys: &Path) -> Option<bool> {
        let dir = std::env::temp_dir().join(format!("open-nexys-probe-{}", std::process::id()));
        fs::create_dir_all(&dir).ok()?;
        let file = dir.join("probe.vhd");
        fs::write(&file, "entity probe is end; architecture a of probe is begin end;\n").ok()?;
        let _ = file;
        // Relative name: Yosys hands quotes to GHDL verbatim, so paths cannot be quoted.
        let script = "ghdl probe.vhd -e probe".to_string();
        let mut found = None;
        for with_module in [true, false] {
            let mut cmd = tool_command(yosys);
            if with_module {
                cmd.args(["-m", "ghdl"]);
            }
            cmd.args(["-q", "-p", &script]).current_dir(&dir);
            let ok =
                run_streaming(cmd, &CancelToken::new(), &mut |_| {}).map(|s| s.success()).unwrap_or(false);
            if ok {
                found = Some(with_module);
                // Prefer the plain invocation when the plugin is compiled in.
                if !with_module {
                    break;
                }
            } else if found.is_some() {
                break;
            }
        }
        let _ = fs::remove_dir_all(&dir);
        found
    }
}

/// How VHDL gets into Yosys.
#[derive(Debug, Clone)]
enum VhdlFrontend {
    /// Yosys' `ghdl` command; `true` when it needs `-m ghdl`.
    Plugin(bool),
    /// No plugin (e.g. the Windows OSS CAD Suite): a standalone GHDL writes Verilog
    /// (`ghdl --synth --out=verilog`) that Yosys then reads.
    Standalone(PathBuf),
}

impl OpenBackend {
    /// Copy the sources into `work/src` and write the Yosys commands that read them (VHDL
    /// through the GHDL plugin, or through a standalone GHDL that writes Verilog first), for
    /// `top`. Shared by the build and the RTL schematic export.
    fn read_design(
        &self,
        yosys: &Path,
        project: &crate::project::Project,
        top: &str,
        work: &Path,
        stage: &'static str,
        events: &mut dyn FnMut(BuildEvent),
    ) -> Result<DesignInput, BuildError> {
        // Yosys passes quotes through to GHDL, so file names cannot be quoted. Copy the
        // sources next to the script under names without spaces or special characters.
        let src_dir = work.join("src");
        let _ = fs::remove_dir_all(&src_dir);
        fs::create_dir_all(&src_dir)
            .map_err(|e| BuildError::io(format!("creating {}", src_dir.display()), e))?;
        // (copy name, original path): error messages are mapped back to the user's files.
        let mut copies: Vec<(String, String)> = Vec::new();
        let mut vhdl = Vec::new();
        let mut verilog = Vec::new();
        for (i, p) in project.sources.iter().enumerate() {
            let stem: String = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' { c } else { '_' })
                .collect();
            let name = format!("src/{i:02}_{stem}");
            fs::copy(p, work.join(&name))
                .map_err(|e| BuildError::io(format!("copying {}", p.display()), e))?;
            copies.push((name.clone(), p.display().to_string()));
            if is_vhdl(p) {
                vhdl.push(name)
            } else {
                verilog.push(name)
            }
        }
        let frontend = if vhdl.is_empty() {
            None
        } else {
            Some(self.vhdl_frontend(yosys).ok_or_else(|| {
                BuildError::ToolchainMissing(
                    "no way to read VHDL: Yosys has no `ghdl` plugin and no `ghdl` was found. Install \
                     GHDL (https://github.com/ghdl/ghdl/releases) and put it on PATH or set OPEN_NEXYS_GHDL"
                        .into(),
                )
            })?)
        };

        let mut errors = Vec::new();
        let mut warnings = 0usize;

        let mut inputs: Vec<String> = copies.iter().map(|(copy, _)| copy.clone()).collect();
        let mut script = String::new();
        for v in &verilog {
            script.push_str(&format!("read_verilog {v}\n"));
        }
        match &frontend {
            Some(VhdlFrontend::Plugin(_)) => {
                script.push_str(&format!("ghdl --std=08 -fsynopsys {} -e {top}\n", vhdl.join(" ")));
            }
            Some(VhdlFrontend::Standalone(ghdl)) => {
                let out_v = format!("{top}_ghdl.v");
                let mut cmd = tool_command(ghdl);
                cmd.args(["--synth", "--std=08", "-fsynopsys", "--out=verilog"])
                    .args(&vhdl)
                    .args(["-e", top])
                    .current_dir(work)
                    .stdin(std::process::Stdio::null());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                }
                let out =
                    cmd.output().map_err(|e| BuildError::io(format!("running {}", ghdl.display()), e))?;
                for line in String::from_utf8_lossy(&out.stderr).lines() {
                    let line = map_paths(&copies, line.to_string());
                    let kind = if line.contains(":error:") || line.contains("error:") {
                        LineKind::Error
                    } else {
                        LineKind::classify(&line)
                    };
                    match kind {
                        LineKind::Error => errors.push(line.clone()),
                        LineKind::Warning => warnings += 1,
                        LineKind::Normal => {}
                    }
                    events(BuildEvent::Output { line, kind });
                }
                if !out.status.success() {
                    events(BuildEvent::StageFinished { name: stage, ok: false });
                    return Err(BuildError::StageFailed {
                        stage,
                        code: out.status.code(),
                        errors,
                        hint: Some("GHDL could not synthesize the VHDL; see the first error above.".into()),
                    });
                }
                fs::write(work.join(&out_v), &out.stdout)
                    .map_err(|e| BuildError::io(format!("writing {out_v}"), e))?;
                script.push_str(&format!("read_verilog {out_v}\n"));
                // Yosys does not see the VHDL then.
                inputs = verilog.iter().cloned().chain([out_v]).collect();
            }
            None => {}
        }
        Ok(DesignInput {
            script,
            inputs,
            ghdl_module: matches!(frontend, Some(VhdlFrontend::Plugin(true))),
            copies,
            errors,
            warnings,
        })
    }

    /// Read the design the way the build does, stop before technology mapping (`prep`: the
    /// adders, muxes, registers and submodules as written, hierarchy kept) and write it as
    /// Yosys JSON to `<out_dir>/rtl/<top>.rtl.json`. Used for the RTL schematic.
    pub fn export_rtl(
        &self,
        project: &crate::project::Project,
        top: &str,
        cancel: &CancelToken,
        events: &mut dyn FnMut(BuildEvent),
    ) -> Result<PathBuf, BuildError> {
        let how = Export {
            dir: "rtl",
            suffix: "rtl",
            stage: "RTL netlist (Yosys)",
            commands: format!("prep -top {top}"),
            purpose: "the RTL schematic",
        };
        self.export_json(project, top, &how, cancel, events)
    }

    /// Read the design the way the build does and write the flat word-level netlist the
    /// board emulator compiles ([`open_nexys_wordsim::yosys_commands`]) to
    /// `<out_dir>/emulate/<top>.emu.json`.
    pub fn export_emulation(
        &self,
        project: &crate::project::Project,
        top: &str,
        cancel: &CancelToken,
        events: &mut dyn FnMut(BuildEvent),
    ) -> Result<PathBuf, BuildError> {
        let how = Export {
            dir: "emulate",
            suffix: "emu",
            stage: "Emulation netlist (Yosys)",
            commands: open_nexys_wordsim::yosys_commands(top),
            purpose: "emulating the sources",
        };
        self.export_json(project, top, &how, cancel, events)
    }

    fn export_json(
        &self,
        project: &crate::project::Project,
        top: &str,
        how: &Export,
        cancel: &CancelToken,
        events: &mut dyn FnMut(BuildEvent),
    ) -> Result<PathBuf, BuildError> {
        let yosys = self.yosys().ok_or_else(|| {
            BuildError::ToolchainMissing(format!(
                "{} needs Yosys (included in the Open Nexys downloads, or OSS CAD Suite)",
                how.purpose
            ))
        })?;
        let work = project.work_dir().join(how.dir);
        fs::create_dir_all(&work).map_err(|e| BuildError::io(format!("creating {}", work.display()), e))?;
        let stage = how.stage;
        events(BuildEvent::StageStarted { name: stage, index: 0, total: 1 });
        let DesignInput { mut script, ghdl_module, copies, mut errors, .. } =
            self.read_design(&yosys, project, top, &work, stage, events)?;
        let out = format!("{top}.{}.json", how.suffix);
        let ys = format!("{}.ys", how.suffix);
        script.push_str(&format!("{}\nwrite_json {out}\n", how.commands));
        fs::write(work.join(&ys), &script).map_err(|e| BuildError::io(format!("writing {ys}"), e))?;
        let mut cmd = tool_command(&yosys);
        if ghdl_module {
            cmd.args(["-m", "ghdl"]);
        }
        cmd.args(["-q", "-l", "yosys.log", "-s", &ys]).current_dir(&work);
        let status = run_streaming(cmd, cancel, &mut |line| {
            let line = map_paths(&copies, line);
            let kind = LineKind::classify(&line);
            if kind == LineKind::Error {
                errors.push(line.clone());
            }
            events(BuildEvent::Output { line, kind });
        })
        .map_err(|e| match e {
            RunError::Cancelled => BuildError::Cancelled,
            e => BuildError::io("running yosys", std::io::Error::other(e.to_string())),
        })?;
        events(BuildEvent::StageFinished { name: stage, ok: status.success() });
        if !status.success() {
            return Err(BuildError::StageFailed { stage, code: status.code(), errors, hint: None });
        }
        let path = work.join(out);
        let json = fs::read_to_string(&path)
            .map_err(|e| BuildError::io(format!("reading {}", path.display()), e))?;
        if let Some(fixed) = restore_vhdl_ranges(&json, project, top) {
            fs::write(&path, fixed).map_err(|e| BuildError::io(format!("writing {}", path.display()), e))?;
        }
        Ok(path)
    }

    fn ghdl(&self) -> Option<PathBuf> {
        crate::sim::find_ghdl(&self.tools)
    }

    fn vhdl_frontend(&self, yosys: &Path) -> Option<VhdlFrontend> {
        self.ghdl_plugin(yosys)
            .map(VhdlFrontend::Plugin)
            .or_else(|| self.ghdl().map(VhdlFrontend::Standalone))
    }
}

/// What [`OpenBackend::export_json`] writes.
struct Export {
    /// Folder in the work directory.
    dir: &'static str,
    /// `<top>.<suffix>.json`.
    suffix: &'static str,
    stage: &'static str,
    /// Yosys commands after reading the design.
    commands: String,
    /// What it is for (messages).
    purpose: &'static str,
}

/// Port name (`led<0>`) → value.
type PortMap = HashMap<String, String>;

/// What the open flow takes from the UCF.
struct UcfSettings {
    /// Port name (`led<0>`) → pin.
    pins: PortMap,
    /// Port → `PULLUP` / `PULLDOWN` / `KEEPER`.
    pulls: PortMap,
    /// Port → IO standard, drive, slew.
    iostd: HashMap<String, open_nexys_fabric::pnr::io::IoStd>,
    /// Shortest `PERIOD` constraint, in ns.
    period_ns: Option<f64>,
}

/// `PERIOD = 20 ns`, `20ns`, `50 MHz`, `TS_x = PERIOD "clk" 20 ns HIGH 50%` → ns.
fn parse_period(text: &str) -> Option<f64> {
    let up = text.to_ascii_uppercase();
    let after = &up[up.find("PERIOD")? + 6..];
    let toks: Vec<String> =
        after.replace(['=', '"', ';'], " ").split_whitespace().map(str::to_string).collect();
    for (i, t) in toks.iter().enumerate() {
        let num: String = t.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        if num.is_empty() {
            continue;
        }
        let v: f64 = num.parse().ok()?;
        let unit = if t.len() > num.len() {
            t[num.len()..].to_string()
        } else {
            toks.get(i + 1).cloned().unwrap_or_default()
        };
        return Some(match unit.as_str() {
            "MHZ" => 1000.0 / v,
            "KHZ" => 1.0e6 / v,
            "PS" => v / 1000.0,
            "US" => v * 1000.0,
            _ => v,
        });
    }
    None
}

fn read_ucf(path: &std::path::Path) -> Result<UcfSettings, BuildError> {
    let text = fs::read(path).map_err(|e| BuildError::io(format!("reading {}", path.display()), e))?;
    let (file, _) = ucf::parse(&String::from_utf8_lossy(&text));
    let mut out =
        UcfSettings { pins: HashMap::new(), pulls: HashMap::new(), iostd: HashMap::new(), period_ns: None };
    let shortest = |p: Option<f64>, out: &mut UcfSettings| {
        if let Some(p) = p.filter(|p| *p > 0.0) {
            out.period_ns = Some(out.period_ns.map_or(p, |q: f64| q.min(p)));
        }
    };
    for st in &file.statements {
        if let ucf::Statement::Other { text, .. } = st {
            if text.to_ascii_uppercase().starts_with("TIMESPEC") {
                shortest(parse_period(text), &mut out);
            }
        }
    }
    for net in file.nets() {
        let name = net.name.replace(['(', '['], "<").replace([')', ']'], ">");
        if let Some(loc) = net.loc() {
            out.pins.insert(name.clone(), loc.to_string());
        }
        let mut std = open_nexys_fabric::pnr::io::IoStd::default();
        let mut has_std = false;
        for a in &net.attrs {
            let v = a.value.as_deref().unwrap_or("").trim().to_ascii_uppercase();
            match a.key.as_str() {
                "PULLUP" | "PULLDOWN" | "KEEPER" => {
                    out.pulls.insert(name.clone(), a.key.clone());
                }
                "IOSTANDARD" => {
                    std.standard = v;
                    has_std = true;
                }
                "DRIVE" => {
                    std.drive = v.parse().ok();
                    has_std = true;
                }
                "SLEW" => {
                    std.fast = v == "FAST";
                    has_std = true;
                }
                "PERIOD" => shortest(parse_period(&format!("PERIOD {v}")), &mut out),
                _ => {}
            }
        }
        if has_std {
            out.iostd.insert(name, std);
        }
    }
    Ok(out)
}

/// The sources read into Yosys: see [`OpenBackend::read_design`].
struct DesignInput {
    script: String,
    /// The files the script reads, relative to `work`.
    inputs: Vec<String>,
    /// Yosys needs `-m ghdl`.
    ghdl_module: bool,
    /// (copy under `work`, the user's file), to put the user's file names back into messages.
    copies: Vec<(String, String)>,
    errors: Vec<String>,
    warnings: usize,
}

/// GHDL numbers a VHDL port's bits from 0 whatever its range: `v(2 downto 1)` comes out
/// of Yosys as bits 1..0, `v(0 to 7)` as 7..0. Put the ranges the top entity declares back
/// in the netlist (`offset`, `upto` of its ports and their nets), so that the UCF's `v<2>`
/// finds its bit. A Verilog top, or one the scan cannot read, is left as it is.
fn restore_vhdl_ranges(json: &str, project: &crate::project::Project, top: &str) -> Option<String> {
    let vhdl: Vec<&PathBuf> = project.sources.iter().filter(|p| is_vhdl(p)).collect();
    let entity = crate::vhdl::scan_files(&vhdl).ok().and_then(|s| s.entity(top).cloned())?;
    let ranges: Vec<(String, i64, bool, usize)> = entity
        .ports
        .iter()
        .filter_map(|p| {
            let (l, r) = p.range?;
            let (lo, upto) = (l.min(r), l < r);
            (lo != 0 || upto)
                .then(|| (p.name.to_ascii_lowercase(), lo, upto, (l - r).unsigned_abs() as usize + 1))
        })
        .collect();
    if ranges.is_empty() {
        return None;
    }
    let mut root = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let modules = root.get_mut("modules")?.as_object_mut()?;
    let (_, module) = modules.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(top))?;
    let mut changed = false;
    for section in ["ports", "netnames"] {
        let Some(items) = module.get_mut(section).and_then(|s| s.as_object_mut()) else { continue };
        for (name, item) in items.iter_mut() {
            let Some(&(_, lo, upto, w)) = ranges.iter().find(|r| r.0 == name.to_ascii_lowercase()) else {
                continue;
            };
            let Some(obj) = item.as_object_mut() else { continue };
            let bits = obj.get("bits").and_then(|b| b.as_array()).map_or(0, Vec::len);
            if bits != w || obj.contains_key("offset") || obj.contains_key("upto") {
                continue;
            }
            changed = true;
            obj.insert("offset".into(), lo.into());
            if upto {
                obj.insert("upto".into(), 1.into());
            }
        }
    }
    changed.then(|| serde_json::to_string(&root).ok()).flatten()
}

/// Tells one installed Yosys (and GHDL plugin) from another, or from its next version.
fn tool_id(yosys: &Path) -> String {
    let real = yosys.canonicalize().unwrap_or_else(|_| yosys.to_path_buf());
    let mut id = real.display().to_string();
    // In the OSS CAD Suite layout `bin/yosys` is a script that runs `libexec/yosys`.
    for file in ["bin/yosys", "libexec/yosys", "share/yosys/plugins/ghdl.so"] {
        let file = match (file, real.parent().and_then(Path::parent)) {
            ("bin/yosys", _) => real.clone(),
            (_, Some(prefix)) => prefix.join(file),
            _ => continue,
        };
        if let Ok(m) = fs::metadata(file) {
            id.push_str(&format!(" {} {:?}", m.len(), m.modified().ok()));
        }
    }
    id
}

fn map_paths(copies: &[(String, String)], mut line: String) -> String {
    for (copy, orig) in copies {
        if line.contains(copy.as_str()) {
            line = line.replace(copy.as_str(), orig);
        }
    }
    line
}

impl Backend for OpenBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Open
    }

    fn probe(&self) -> ToolchainStatus {
        let Some(yosys) = self.yosys() else {
            return ToolchainStatus {
                ok: false,
                summary:
                    "yosys not found (install OSS CAD Suite: https://github.com/YosysHQ/oss-cad-suite-build)"
                        .into(),
                details: Vec::new(),
            };
        };
        let mut details = vec![format!("yosys: {}", yosys.display())];
        // Make sure Yosys starts at all (on Windows a missing DLL folder makes it exit at
        // once), or the plugin probe below just looks like "no plugin".
        let mut version = tool_command(&yosys);
        version.arg("-V");
        let mut first = String::new();
        let started = run_streaming(version, &CancelToken::new(), &mut |l| {
            if first.is_empty() {
                first = l;
            }
        });
        match started {
            Ok(s) if s.success() => {}
            other => {
                let why = match other {
                    Ok(s) => format!("exit code {}", s.code().map_or("?".into(), |c| format!("{c:#x}"))),
                    Err(e) => e.to_string(),
                };
                return ToolchainStatus {
                    ok: false,
                    summary: format!("yosys at {} does not start ({why})", yosys.display()),
                    details: vec![
                        "with OSS CAD Suite on Windows, run its environment.bat or put its lib folder on PATH".into(),
                    ],
                };
            }
        }
        details[0] = format!("yosys: {} ({first})", yosys.display());
        let frontend = self.vhdl_frontend(&yosys);
        match &frontend {
            Some(VhdlFrontend::Plugin(m)) => details
                .push(format!("ghdl plugin: available{}", if *m { " (-m ghdl)" } else { " (built in)" })),
            Some(VhdlFrontend::Standalone(g)) => {
                details.push(format!("ghdl: {} (standalone, via Verilog; no Yosys plugin)", g.display()))
            }
            None => details.push(
                "ghdl: missing (needed for VHDL). Install the Yosys ghdl plugin, or put GHDL \
                 (https://github.com/ghdl/ghdl/releases) on PATH / set OPEN_NEXYS_GHDL"
                    .into(),
            ),
        }
        details.push("place & route + bitstream: built in (timing is estimated from the data sheet)".into());
        ToolchainStatus {
            ok: frontend.is_some(),
            summary: format!("GHDL + Yosys at {}", yosys.display()),
            details,
        }
    }

    fn build(
        &self,
        req: &BuildRequest,
        events: &mut dyn FnMut(BuildEvent),
    ) -> Result<BuildOutcome, BuildError> {
        let yosys = self.yosys().ok_or_else(|| {
            BuildError::ToolchainMissing(
                "yosys not found; install OSS CAD Suite or set OPEN_NEXYS_YOSYS".into(),
            )
        })?;
        let project = &req.project;
        let family = project.device.yosys_family().ok_or_else(|| {
            BuildError::NotImplemented(format!("no Yosys family for part {}", project.device.part))
        })?;
        let ucf_path = project
            .constraints
            .clone()
            .ok_or_else(|| BuildError::Precheck(vec![crate::Diagnostic::error("no UCF file")]))?;
        let work = project.work_dir().join("open");
        fs::create_dir_all(&work).map_err(|e| BuildError::io(format!("creating {}", work.display()), e))?;
        let top = &req.top;
        const STAGES: usize = 2;

        // --- synthesis -------------------------------------------------------------------
        let stage = "Synthesize (GHDL + Yosys)";
        events(BuildEvent::StageStarted { name: stage, index: 0, total: STAGES });

        let DesignInput { mut script, inputs, ghdl_module, copies, mut errors, mut warnings } =
            self.read_design(&yosys, project, top, &work, stage, events)?;
        let map_paths = |line: String| map_paths(&copies, line);
        // Wide-LUT muxes (MUXF5..8) are not placed yet; Yosys builds them from LUTs instead.
        // The library's simulation models are dropped from the netlist (they make it ~100x
        // larger and are not needed).
        script.push_str(&format!(
            "synth_xilinx -family {family} -top {top} -flatten -nowidelut -nosrl\n\
             stat\ndelete =A:blackbox =A:whitebox\nwrite_json {top}.json\n"
        ));
        fs::write(work.join("synth.ys"), &script).map_err(|e| BuildError::io("writing synth.ys", e))?;
        // What Yosys says, live or from the run that is being reused.
        let mut say = |line: String| {
            let line = map_paths(line);
            let kind = LineKind::classify(&line);
            match kind {
                LineKind::Error => errors.push(line.clone()),
                LineKind::Warning => warnings += 1,
                LineKind::Normal => {}
            }
            events(BuildEvent::Output { line, kind });
        };
        let tool = format!("{ghdl_module} {}", tool_id(&yosys));
        let cache = SynthCache::new(&work, top, &script, &inputs, &tool);
        if let Some(output) = cache.reuse() {
            output.into_iter().for_each(&mut say);
            say("Sources unchanged: reused the last build's netlist, with its messages above.".into());
            events(BuildEvent::StageFinished { name: stage, ok: true });
        } else {
            cache.clear();
            let mut cmd = tool_command(&yosys);
            if ghdl_module {
                cmd.args(["-m", "ghdl"]);
            }
            cmd.args(["-l", "yosys.log", "-s", "synth.ys"]).current_dir(&work);
            let mut output = Vec::new();
            let status = run_streaming(cmd, &req.cancel, &mut |line| {
                output.push(line.clone());
                say(line);
            })
            .map_err(|e| match e {
                RunError::Cancelled => BuildError::Cancelled,
                e => BuildError::io("running yosys", std::io::Error::other(e.to_string())),
            })?;
            events(BuildEvent::StageFinished { name: stage, ok: status.success() });
            if !status.success() {
                return Err(BuildError::StageFailed { stage, code: status.code(), errors, hint: None });
            }
            cache.store(output);
        }
        if req.cancel.is_cancelled() {
            return Err(BuildError::Cancelled);
        }

        // --- place & route + bitstream -------------------------------------------------------
        let stage = "Place, route & bitstream (open-nexys-fabric)";
        events(BuildEvent::StageStarted { name: stage, index: 1, total: STAGES });
        let json = fs::read_to_string(work.join(format!("{top}.json")))
            .map_err(|e| BuildError::io("reading the synthesized netlist", e))?;
        let json = restore_vhdl_ranges(&json, project, top).unwrap_or(json);
        let ucf = read_ucf(&ucf_path)?;
        let fabric = open_nexys_fabric::Fabric::load()
            .map_err(|e| BuildError::NotImplemented(format!("device database: {e}")))?;
        let opts = open_nexys_fabric::pnr::Options {
            device: project.device.part.to_ascii_lowercase(),
            package: project.device.package.to_ascii_lowercase(),
            startup_jtag: project.build.startup_clk == StartupClk::Jtag,
            seed: 1,
            design_name: format!("{top}.ncd"),
            sim_cycles: SELF_CHECK_CYCLES,
            pulls: ucf.pulls,
            iostd: ucf.iostd,
            clock_period_ns: ucf.period_ns,
        };
        let mut log = |line: String| events(BuildEvent::Output { line, kind: LineKind::Normal });
        let result = open_nexys_fabric::pnr::run(&fabric, &json, Some(top), &ucf.pins, &opts, &mut log);
        let out = match result {
            Ok(o) => o,
            Err(msg) => {
                events(BuildEvent::Output { line: format!("ERROR: {msg}"), kind: LineKind::Error });
                events(BuildEvent::StageFinished { name: stage, ok: false });
                return Err(BuildError::StageFailed { stage, code: None, errors: vec![msg], hint: None });
            }
        };
        events(BuildEvent::StageFinished { name: stage, ok: true });

        let output = project.output_bit(top);
        if let Some(dir) = output.parent() {
            fs::create_dir_all(dir).map_err(|e| BuildError::io(format!("creating {}", dir.display()), e))?;
        }
        fs::write(&output, &out.bit)
            .map_err(|e| BuildError::io(format!("writing {}", output.display()), e))?;
        // The layout view is a nice-to-have: a failure to write it is not a build failure.
        let layout_path = crate::layout::path_for(&output);
        let layout = match crate::layout::save(&out.layout, &layout_path) {
            Ok(()) => Some(layout_path),
            Err(e) => {
                events(BuildEvent::Output {
                    line: format!("WARNING: could not write {}: {e}", layout_path.display()),
                    kind: LineKind::Warning,
                });
                None
            }
        };
        let s = out.summary;
        let total_slices =
            if project.device.part.eq_ignore_ascii_case("xc3s1200e") { "8,672" } else { "4,656" };
        let mut utilization = vec![
            ("Slices".into(), format!("{} out of {total_slices}", s.slices)),
            ("4-input LUTs".into(), s.luts.to_string()),
            ("Flip-flops".into(), s.ffs.to_string()),
            ("IOs".into(), s.ios.to_string()),
        ];
        for (n, label) in [
            (s.brams, "Block RAMs"),
            (s.mults, "Multipliers"),
            (s.dcms, "DCMs"),
            (s.bufgs, "Global clock buffers"),
        ] {
            if n > 0 {
                utilization.push((label.into(), n.to_string()));
            }
        }
        utilization.push(("Routed nets".into(), s.nets.to_string()));
        let (timing_met, max_frequency) = match &s.timing {
            Some(t) => (Some(t.met()), Some(format!("about {:.0} MHz, estimated", t.fmax_mhz))),
            None => (None, None),
        };
        Ok(BuildOutcome {
            bitstream: output,
            summary: BuildSummary { warnings, utilization, timing_met, max_frequency },
            layout,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_period, restore_vhdl_ranges};

    /// GHDL's netlist of `v(2 downto 1)`, `a(0 to 3)`: the declared ranges put back.
    #[test]
    fn restores_vhdl_port_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let vhd = dir.path().join("t.vhd");
        std::fs::write(
            &vhd,
            "library ieee; use ieee.std_logic_1164.all;\n\
             entity T is port (a : in std_logic_vector(0 to 3); v : out std_logic_vector(2 downto 1);\n\
             w : out std_logic_vector(7 downto 0)); end T;\n\
             architecture r of T is begin end r;\n",
        )
        .unwrap();
        let mut project = crate::project::Project::new(dir.path());
        project.sources = vec![vhd];
        let json = r#"{"modules": {"t": {"ports": {"a": {"bits": [2, 3, 4, 5]}, "v": {"bits": [6, 7]},
            "w": {"bits": [8, 9, 10, 11, 12, 13, 14, 15]}},
            "netnames": {"v": {"bits": [6, 7]}}}}}"#;
        let out: serde_json::Value =
            serde_json::from_str(&restore_vhdl_ranges(json, &project, "t").unwrap()).unwrap();
        let m = &out["modules"]["t"];
        assert_eq!(m["ports"]["v"]["offset"], 1);
        assert_eq!(m["netnames"]["v"]["offset"], 1);
        assert!(m["ports"]["v"].get("upto").is_none());
        assert_eq!(m["ports"]["a"]["offset"], 0);
        assert_eq!(m["ports"]["a"]["upto"], 1);
        assert!(m["ports"]["w"].get("offset").is_none(), "7 downto 0 needs nothing");
    }

    #[test]
    fn periods() {
        assert_eq!(parse_period("TIMESPEC \"TS_clk\" = PERIOD \"clk\" 20 ns HIGH 50%"), Some(20.0));
        assert_eq!(parse_period("PERIOD 20ns"), Some(20.0));
        assert_eq!(parse_period("PERIOD 50 MHz"), Some(20.0));
        assert_eq!(parse_period("TIMESPEC TS_x = PERIOD clk_grp 8000 ps"), Some(8.0));
    }
}
