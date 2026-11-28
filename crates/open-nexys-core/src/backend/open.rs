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
//! Current limits: LUT/flip-flop logic only (carry chains, block RAM, multipliers, DCMs
//! are mapped to plain logic or rejected), clocks must enter on a global clock pin,
//! LVCMOS25-style IO, and no timing analysis.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use super::{
    Backend, BackendKind, BuildError, BuildEvent, BuildOutcome, BuildRequest, BuildSummary, LineKind,
    ToolPaths, ToolchainStatus,
};
use crate::project::StartupClk;
use crate::runner::{run_streaming, CancelToken, RunError};
use crate::ucf;
use crate::util::find_in_path;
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
            .or_else(|| find_in_path("yosys"))
    }

    /// Whether Yosys can run the `ghdl` command, and whether it needs `-m ghdl` for it.
    /// Elaborates a one-line entity: option-only invocations do not tell the cases apart.
    fn ghdl_plugin(&self, yosys: &PathBuf) -> Option<bool> {
        let dir = std::env::temp_dir().join(format!("open-nexys-probe-{}", std::process::id()));
        fs::create_dir_all(&dir).ok()?;
        let file = dir.join("probe.vhd");
        fs::write(&file, "entity probe is end; architecture a of probe is begin end;\n").ok()?;
        let _ = file;
        // Relative name: Yosys hands quotes to GHDL verbatim, so paths cannot be quoted.
        let script = "ghdl probe.vhd -e probe".to_string();
        let mut found = None;
        for with_module in [true, false] {
            let mut cmd = Command::new(yosys);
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

/// Port name (`led<0>`) → value.
type PortMap = HashMap<String, String>;

/// Pin and pull settings from the UCF, keyed by port name (`led<0>`).
fn read_ucf(path: &std::path::Path) -> Result<(PortMap, PortMap), BuildError> {
    let text = fs::read(path).map_err(|e| BuildError::io(format!("reading {}", path.display()), e))?;
    let (file, _) = ucf::parse(&String::from_utf8_lossy(&text));
    let mut pins = HashMap::new();
    let mut pulls = HashMap::new();
    for net in file.nets() {
        let name = net.name.replace(['(', '['], "<").replace([')', ']'], ">");
        if let Some(loc) = net.loc() {
            pins.insert(name.clone(), loc.to_string());
        }
        for a in &net.attrs {
            if matches!(a.key.as_str(), "PULLUP" | "PULLDOWN" | "KEEPER") {
                pulls.insert(name.clone(), a.key.clone());
            }
        }
    }
    Ok((pins, pulls))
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
        let plugin = self.ghdl_plugin(&yosys);
        match plugin {
            Some(m) => details
                .push(format!("ghdl plugin: available{}", if m { " (-m ghdl)" } else { " (built in)" })),
            None => details.push("ghdl plugin: missing (needed for VHDL)".into()),
        }
        details.push("place & route + bitstream: built in (experimental; no timing analysis)".into());
        ToolchainStatus {
            ok: plugin.is_some(),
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
        let mut script = String::new();
        for v in &verilog {
            script.push_str(&format!("read_verilog {v}\n"));
        }
        if !vhdl.is_empty() {
            script.push_str(&format!("ghdl --std=08 -fsynopsys {} -e {top}\n", vhdl.join(" ")));
        }
        // Only primitives the open place & route understands: plain LUTs and flip-flops.
        script.push_str(&format!(
            "synth_xilinx -family {family} -top {top} -flatten -nocarry -nowidelut -nobram -nolutram -nosrl -nodsp\n\
             stat\nwrite_json {top}.json\n"
        ));
        fs::write(work.join("synth.ys"), &script).map_err(|e| BuildError::io("writing synth.ys", e))?;
        let needs_module = if vhdl.is_empty() {
            false
        } else {
            self.ghdl_plugin(&yosys).ok_or_else(|| {
                BuildError::ToolchainMissing(
                    "Yosys has no `ghdl` plugin; install OSS CAD Suite, which bundles it".into(),
                )
            })?
        };

        let stage = "Synthesize (GHDL + Yosys)";
        events(BuildEvent::StageStarted { name: stage, index: 0, total: STAGES });
        let mut cmd = Command::new(&yosys);
        if needs_module {
            cmd.args(["-m", "ghdl"]);
        }
        cmd.args(["-l", "yosys.log", "-s", "synth.ys"]).current_dir(&work);
        let mut errors = Vec::new();
        let mut warnings = 0usize;
        let status = run_streaming(cmd, &req.cancel, &mut |line| {
            let mut line = line;
            for (copy, orig) in &copies {
                if line.contains(copy.as_str()) {
                    line = line.replace(copy.as_str(), orig);
                }
            }
            let kind = LineKind::classify(&line);
            match kind {
                LineKind::Error => errors.push(line.clone()),
                LineKind::Warning => warnings += 1,
                LineKind::Normal => {}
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
        if req.cancel.is_cancelled() {
            return Err(BuildError::Cancelled);
        }

        // --- place & route + bitstream -------------------------------------------------------
        let stage = "Place, route & bitstream (open-nexys-fabric)";
        events(BuildEvent::StageStarted { name: stage, index: 1, total: STAGES });
        let json = fs::read_to_string(work.join(format!("{top}.json")))
            .map_err(|e| BuildError::io("reading the synthesized netlist", e))?;
        let (pins, pulls) = read_ucf(&ucf_path)?;
        let fabric = open_nexys_fabric::Fabric::load()
            .map_err(|e| BuildError::NotImplemented(format!("device database: {e}")))?;
        let opts = open_nexys_fabric::pnr::Options {
            device: project.device.part.to_ascii_lowercase(),
            package: project.device.package.to_ascii_lowercase(),
            startup_jtag: project.build.startup_clk == StartupClk::Jtag,
            seed: 1,
            design_name: format!("{top}.ncd"),
            sim_cycles: SELF_CHECK_CYCLES,
            pulls,
        };
        let mut log = |line: String| events(BuildEvent::Output { line, kind: LineKind::Normal });
        let result = open_nexys_fabric::pnr::run(&fabric, &json, Some(top), &pins, &opts, &mut log);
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
        let s = out.summary;
        Ok(BuildOutcome {
            bitstream: output,
            summary: BuildSummary {
                warnings,
                utilization: vec![
                    ("Slices".into(), format!("{} out of 4,656", s.slices)),
                    ("4-input LUTs".into(), s.luts.to_string()),
                    ("Flip-flops".into(), s.ffs.to_string()),
                    ("IOs".into(), s.ios.to_string()),
                    ("Routed nets".into(), s.nets.to_string()),
                ],
                timing_met: None,
                max_frequency: None,
            },
        })
    }
}
