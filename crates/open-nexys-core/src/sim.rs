//! Simulation: run a VHDL testbench with GHDL and write a waveform (`.ghw`).
//!
//! The design's sources plus the testbench are imported into a GHDL library under
//! `<out_dir>/sim` (`ghdl -i`), compiled in dependency order (`ghdl -m`) and run (`ghdl -r`)
//! with a stop time, so a testbench whose clock never stops still ends. The run passes when
//! GHDL exits cleanly and no `assert`/`report` of severity error or failure fired.

use std::fs;
use std::path::{Path, PathBuf};

use crate::backend::{BuildError, BuildEvent, LineKind, ToolPaths};
use crate::diagnostics::{parse_tool_line, Diagnostic, Severity};
use crate::project::Project;
use crate::runner::{run_streaming, CancelToken, RunError};
use crate::util::{find_in_path, find_tool_exe, tool_command};
use crate::vhdl::{self, is_vhdl};

/// Simulated time when neither the command line nor `nexys.toml` sets one.
pub const DEFAULT_STOP_TIME: &str = "1ms";

#[derive(Debug, Clone, Default)]
pub struct SimOptions {
    /// Testbench entity; defaults to `[sim] top`, then the only testbench in the sources.
    pub testbench: Option<String>,
    /// GHDL time, e.g. `500us`; defaults to `[sim] stop_time`, then [`DEFAULT_STOP_TIME`].
    pub stop_time: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SimOutcome {
    pub testbench: String,
    pub wave: PathBuf,
    pub passed: bool,
    /// Assertions or reports of severity error/failure.
    pub errors: usize,
    pub warnings: usize,
}

/// GHDL as a standalone program (simulation cannot use the Yosys plugin).
pub fn find_ghdl(tools: &ToolPaths) -> Option<PathBuf> {
    tools
        .ghdl
        .clone()
        .or_else(|| std::env::var_os("OPEN_NEXYS_GHDL").map(PathBuf::from))
        .or_else(|| find_tool_exe("ghdl"))
}

/// A waveform viewer on `PATH`: Surfer, then GTKWave.
pub fn find_viewer() -> Option<PathBuf> {
    ["surfer", "gtkwave"].into_iter().find_map(find_in_path)
}

/// Open `wave` in `viewer` without waiting for it.
pub fn open_viewer(viewer: &Path, wave: &Path) -> std::io::Result<()> {
    std::process::Command::new(viewer).arg(wave).spawn().map(|_| ())
}

/// Testbench entities of `project`, as written in the sources.
pub fn testbenches(project: &Project) -> Vec<String> {
    let files: Vec<&PathBuf> = project.sources.iter().filter(|p| p.is_file()).collect();
    vhdl::scan_files(&files)
        .map(|s| s.testbenches().iter().map(|e| e.name.clone()).collect())
        .unwrap_or_default()
}

fn pick_testbench(project: &Project, opts: &SimOptions) -> Result<String, BuildError> {
    let found = testbenches(project);
    let wanted = opts.testbench.clone().or_else(|| project.sim.top.clone());
    match wanted {
        // Any entity may be simulated on request; use the source's spelling when known.
        Some(t) => Ok(found.into_iter().find(|f| f.eq_ignore_ascii_case(&t)).unwrap_or(t)),
        None => match found.len() {
            1 => Ok(found[0].clone()),
            0 => Err(BuildError::Precheck(vec![Diagnostic::error(
                "no testbench in the sources (an entity without ports that nothing instantiates); add one to the project",
            )])),
            _ => Err(BuildError::Precheck(vec![Diagnostic::error(format!(
                "several testbenches ({}); choose one with --testbench or `[sim] top = \"...\"`",
                found.join(", ")
            ))])),
        },
    }
}

/// Run the testbench. GHDL's output arrives through `events`, like a build's.
pub fn simulate(
    project: &Project,
    tools: &ToolPaths,
    opts: &SimOptions,
    cancel: &CancelToken,
    events: &mut dyn FnMut(BuildEvent),
) -> Result<SimOutcome, BuildError> {
    let missing: Vec<Diagnostic> = project
        .sources
        .iter()
        .filter(|p| !p.is_file())
        .map(|p| Diagnostic::error("source file not found").in_file(p))
        .collect();
    if !missing.is_empty() {
        return Err(BuildError::Precheck(missing));
    }
    let tb = pick_testbench(project, opts)?;
    let ghdl = find_ghdl(tools).ok_or_else(|| {
        BuildError::ToolchainMissing(
            "simulation needs GHDL, which was not found. Release downloads include it; otherwise install \
             GHDL (https://github.com/ghdl/ghdl/releases) and put it on PATH or set OPEN_NEXYS_GHDL"
                .into(),
        )
    })?;
    let stop =
        opts.stop_time.clone().or_else(|| project.sim.stop_time.clone()).unwrap_or(DEFAULT_STOP_TIME.into());
    let stop: String = stop.chars().filter(|c| !c.is_whitespace()).collect();

    let vhdl: Vec<&PathBuf> = project.sources.iter().filter(|p| is_vhdl(p)).collect();
    for p in project.sources.iter().filter(|p| !is_vhdl(p)) {
        events(BuildEvent::Output {
            line: format!("warning: {}: Verilog files are not simulated (GHDL reads VHDL only)", p.display()),
            kind: LineKind::Warning,
        });
    }
    let work = project.work_dir().join("sim");
    fs::create_dir_all(&work).map_err(|e| BuildError::io(format!("creating {}", work.display()), e))?;
    // Start from an empty library so files removed from the project are forgotten.
    if let Ok(entries) = fs::read_dir(&work) {
        for e in entries.flatten() {
            if e.path().extension().is_some_and(|x| x == "cf") {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let wave = work.join(format!("{tb}.ghw"));
    let flags = ["--std=08", "-fsynopsys", "--workdir=."];

    let mut errors = 0;
    let mut warnings = 0;
    // A stage may take several GHDL runs: `index` announces it (first run), `last` ends it.
    let stage = |name: &'static str,
                 index: Option<usize>,
                 last: bool,
                 args: Vec<String>,
                 events: &mut dyn FnMut(BuildEvent),
                 errors: &mut usize,
                 warnings: &mut usize|
     -> Result<bool, BuildError> {
        if let Some(index) = index {
            events(BuildEvent::StageStarted { name, index, total: 2 });
        }
        let mut cmd = tool_command(&ghdl);
        cmd.args(&args).current_dir(&work);
        let mut on_line = |line: String| {
            let kind = match parse_tool_line(&line).map(|d| d.severity) {
                Some(Severity::Error) => LineKind::Error,
                Some(Severity::Warning) => LineKind::Warning,
                // e.g. `./tb:error: NULL access dereferenced`
                _ if line.contains(":error:") => LineKind::Error,
                _ => LineKind::classify(&line),
            };
            match kind {
                LineKind::Error => *errors += 1,
                LineKind::Warning => *warnings += 1,
                LineKind::Normal => {}
            }
            events(BuildEvent::Output { line, kind });
        };
        let status = run_streaming(cmd, cancel, &mut on_line).map_err(|e| match e {
            RunError::Cancelled => BuildError::Cancelled,
            e => BuildError::ToolchainMissing(e.to_string()),
        })?;
        if last || !status.success() {
            events(BuildEvent::StageFinished { name, ok: status.success() });
        }
        Ok(status.success())
    };

    let mut analyze: Vec<String> = vec!["-i".into()];
    analyze.extend(flags.iter().map(|s| s.to_string()));
    analyze.extend(vhdl.iter().map(|p| p.display().to_string()));
    let mut make: Vec<String> = vec!["-m".into()];
    make.extend(flags.iter().map(|s| s.to_string()));
    make.push(tb.clone());
    // `-i` only records the files; `-m` compiles them in dependency order and reports errors.
    let ok = stage("Analyze", Some(0), false, analyze, events, &mut errors, &mut warnings)?
        && stage("Analyze", None, true, make, events, &mut errors, &mut warnings)?;
    if !ok {
        return Err(BuildError::StageFailed {
            stage: "Analyze",
            code: None,
            errors: Vec::new(),
            hint: Some(format!(
                "GHDL could not compile the design or testbench `{tb}`; see the errors above"
            )),
        });
    }

    let mut run: Vec<String> = vec!["-r".into()];
    run.extend(flags.iter().map(|s| s.to_string()));
    run.push(tb.clone());
    run.push(format!("--wave={tb}.ghw"));
    run.push(format!("--stop-time={stop}"));
    errors = 0;
    warnings = 0;
    let clean = stage("Simulate", Some(1), true, run, events, &mut errors, &mut warnings)?;
    Ok(SimOutcome { testbench: tb, wave, passed: clean && errors == 0, errors, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(dir: &Path, files: &[(&str, &str)]) -> Project {
        let mut p = Project::new(dir);
        for (name, text) in files {
            fs::write(dir.join(name), text).unwrap();
            p.sources.push(dir.join(name));
        }
        p
    }

    const DUT: &str = "library ieee; use ieee.std_logic_1164.all;
        entity inv is port(a : in std_logic; y : out std_logic); end;
        architecture rtl of inv is begin y <= not a; end;";

    #[test]
    fn picks_the_only_testbench() {
        let dir = tempfile::tempdir().unwrap();
        let tb = "entity tb is end; architecture a of tb is begin
                  u : entity work.inv port map (a => '0', y => open); end;";
        let p = project(dir.path(), &[("inv.vhd", DUT), ("tb.vhd", tb)]);
        assert_eq!(pick_testbench(&p, &SimOptions::default()).unwrap(), "tb");
        let none = project(dir.path(), &[]);
        assert!(pick_testbench(&none, &SimOptions::default()).is_err());
    }

    /// Runs GHDL when it is installed; skipped otherwise.
    #[test]
    fn runs_a_testbench() {
        if find_ghdl(&ToolPaths::default()).is_none() {
            eprintln!("skipped: no ghdl");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let tb = |expect: &str| {
            format!(
                "library ieee; use ieee.std_logic_1164.all;
                 entity tb is end;
                 architecture a of tb is signal clk, y : std_logic := '0'; begin
                   clk <= not clk after 10 ns;
                   u : entity work.inv port map (a => clk, y => y);
                   process begin wait for 15 ns;
                     assert y = '{expect}' report \"y wrong\" severity error; wait; end process;
                 end;"
            )
        };
        // The testbench comes first: `ghdl -m` must sort out the order.
        let good = project(dir.path(), &[("tb.vhd", &tb("0")), ("inv.vhd", DUT)]);
        let mut lines = Vec::new();
        let out =
            simulate(&good, &ToolPaths::default(), &SimOptions::default(), &CancelToken::new(), &mut |e| {
                if let BuildEvent::Output { line, .. } = e {
                    lines.push(line)
                }
            })
            .unwrap();
        assert!(out.passed, "{lines:?}");
        assert!(out.wave.is_file());

        let bad = project(dir.path(), &[("tb.vhd", &tb("1")), ("inv.vhd", DUT)]);
        let out =
            simulate(&bad, &ToolPaths::default(), &SimOptions::default(), &CancelToken::new(), &mut |_| {})
                .unwrap();
        assert!(!out.passed);
        assert_eq!(out.errors, 1);
    }
}
