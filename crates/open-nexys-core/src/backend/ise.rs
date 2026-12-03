//! Backend driving the Xilinx ISE 14.7 command-line flow:
//! `xst -> ngdbuild -> map -> par -> trce -> bitgen`.
//!
//! The flags mirror what ISE Project Navigator runs for a Spartan-3E project, so
//! results match what students get from the ISE GUI.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    Backend, BackendKind, BuildError, BuildEvent, BuildOutcome, BuildRequest, BuildSummary, LineJoiner,
    LineKind, ToolchainStatus,
};
use crate::runner::{run_streaming_watched, RunError};
use crate::util::{exe_name, slash_path};
use crate::vhdl::is_vhdl;

const TOOLS: [&str; 6] = ["xst", "ngdbuild", "map", "par", "trce", "bitgen"];

/// Every ISE tool prints a banner as soon as it starts (about a second after launch on a
/// healthy start); silence this long means it hung. The first attempts use a short limit so
/// that a hang costs little; later ones wait longer in case the machine is just slow.
fn startup_silence(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_secs(if attempt <= 5 { 4 } else { 15 })
}

/// How often a tool that hangs while starting is retried. On recent Windows builds every
/// ISE 14.7 tool (xst, ngdbuild, map, par, trce, bitgen) sometimes spins forever in the
/// SmartHeap allocator's start-up heap walk (one start in four to one in two on some
/// machines); a fresh process usually gets through.
const STARTUP_ATTEMPTS: u32 = 10;

/// What ISE prints when the Visual C++ 2008 runtime is missing (once per tool). The tools
/// work without it, so the banner is replaced by a single note.
fn is_vcredist_banner(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("vc++ 2008") || l.contains("vcredist") || l.contains("redistributable")
}

/// What the Microsoft C runtime prints when ISE 14.7's bitgen (and sometimes other tools)
/// crashes while exiting. The tool's work is already done by then.
fn is_exit_crash(line: &str) -> bool {
    line.contains("requested the Runtime to terminate it in an unusual way")
        || line.contains("contact the application's support team for more information")
}

/// Why ISE cannot use `path`, when it has non-ASCII characters and no ASCII (8.3) form.
pub(crate) fn non_ascii_path_problem(path: &Path) -> Option<String> {
    if crate::util::ascii_path(path).is_some() {
        return None;
    }
    Some(format!(
        "ISE 14.7 cannot open files whose path has non-ASCII characters (accents, ñ, ...): {}. {}Move the project to a folder with a plain ASCII name, or build with the open backend (--backend open).",
        path.display(),
        if cfg!(windows) { "Windows has no 8.3 short name for it either (8.3 names are turned off on this drive). " } else { "" }
    ))
}

/// Paths in a form ISE can open; see [`crate::util::ascii_path`].
fn ise_path(path: &Path) -> Result<PathBuf, BuildError> {
    crate::util::ascii_path(path)
        .ok_or_else(|| BuildError::NotImplemented(non_ascii_path_problem(path).unwrap_or_default()))
}

const LICENSE_HELP: &str = "No ISE license file found. XST runs without one, but map stops with `ERROR:Security:9c`. Get the free ISE WebPACK license from AMD's licensing site (https://www.xilinx.com/getlicense) and save Xilinx.lic in C:\\.Xilinx (Windows) or ~/.Xilinx (Linux), or point XILINXD_LICENSE_FILE at it. See docs/INSTALL_ISE.md, License.";

/// Folders searched for a `.lic` file. ISE itself only looks in `C:\.Xilinx` on Windows (it
/// ignores `HOME` and the user profile) and in `~/.Xilinx` on Linux; a file in the user
/// profile is handed to ISE through `XILINXD_LICENSE_FILE` (see [`IseInstall::command`]).
fn license_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(windows) {
        let drive = std::env::var("HOMEDRIVE").unwrap_or_else(|_| "C:".into());
        dirs.push(PathBuf::from(format!(r"{drive}\.Xilinx")));
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Some(home) = std::env::var_os(var) {
            dirs.push(PathBuf::from(home).join(".Xilinx"));
        }
    }
    dirs
}

/// A license variable that is already set, if any.
fn license_variable() -> Option<(&'static str, String)> {
    ["XILINXD_LICENSE_FILE", "LM_LICENSE_FILE"].into_iter().find_map(|var| {
        std::env::var_os(var).filter(|v| !v.is_empty()).map(|v| (var, v.to_string_lossy().into_owned()))
    })
}

/// The first `.lic` file in [`license_dirs`].
fn license_file() -> Option<PathBuf> {
    license_dirs().iter().find_map(|dir| {
        fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lic")))
    })
}

/// Where the ISE tools will get their license from, or `None` when they would find nothing.
fn find_license() -> Option<String> {
    match license_variable() {
        Some((var, value)) => Some(format!("{var}={value}")),
        None => license_file().map(|p| p.display().to_string()),
    }
}

/// What to do about the WSL network provider (see [`wsl_network_provider`]).
pub const P9NP_FIX: &str = r#"WSL's network provider (P9NP) is registered, and it makes every ISE 14.7 tool hang at start-up (ISE's libPortability.dll lists network drives while loading and deadlocks in p9np.dll). Fix, in an administrator PowerShell: $k='HKLM:\SYSTEM\CurrentControlSet\Control\NetworkProvider'; foreach ($s in 'Order','HwOrder') { $o=(Get-ItemProperty "$k\$s").ProviderOrder; Set-ItemProperty "$k\$s" ProviderOrder (($o -split ',' | Where-Object { $_ -ne 'P9NP' }) -join ',') }   See docs/INSTALL_ISE.md, Troubleshooting."#;

/// Whether WSL's Plan 9 network provider is registered. ISE's `libPortability.dll` calls
/// `WNetEnumResource` from a static initializer; `p9np.dll` then waits for a thread that
/// cannot start until the loader finishes, so every ISE tool hangs before printing anything.
pub fn wsl_network_provider() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let mut cmd = Command::new("reg");
    cmd.args([
        "query",
        r"HKLM\SYSTEM\CurrentControlSet\Control\NetworkProvider\Order",
        "/v",
        "ProviderOrder",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split([',', ' ', '\t', '\r', '\n'])
                .any(|p| p.eq_ignore_ascii_case("P9NP"))
        })
        .unwrap_or(false)
}

/// A located ISE installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IseInstall {
    /// The `ISE_DS/ISE` directory (what `$XILINX` points to).
    pub root: PathBuf,
    /// `<root>/bin/lin64` or `<root>\bin\nt64`.
    pub bin: PathBuf,
    /// Platform directory name (`lin64`, `nt64`, ...).
    pub platform: String,
    pub version: Option<String>,
}

fn platform_dirs() -> &'static [&'static str] {
    if cfg!(windows) {
        &["nt64", "nt"]
    } else {
        &["lin64", "lin"]
    }
}

fn default_bases() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if cfg!(windows) {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        v.push(PathBuf::from(format!("{drive}\\Xilinx")));
        for d in ["C:", "D:", "E:"] {
            let p = PathBuf::from(format!("{d}\\Xilinx"));
            if !v.contains(&p) {
                v.push(p);
            }
        }
    } else {
        v.push(PathBuf::from("/opt/Xilinx"));
        v.push(PathBuf::from("/tools/Xilinx"));
        v.push(PathBuf::from("/usr/local/Xilinx"));
        if let Some(home) = std::env::var_os("HOME") {
            v.push(PathBuf::from(home).join("Xilinx"));
        }
    }
    v
}

impl IseInstall {
    /// Find ISE. Order: explicit path, `$OPEN_NEXYS_ISE`, `$XILINX`, then the usual install
    /// locations (newest version first). On failure, returns every path that was tried.
    pub fn locate(explicit: Option<&Path>) -> Result<Self, Vec<PathBuf>> {
        let mut tried = Vec::new();
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(p) = explicit {
            candidates.push(p.to_path_buf());
        } else {
            for var in ["OPEN_NEXYS_ISE", "XILINX"] {
                if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
                    candidates.push(PathBuf::from(v));
                }
            }
            for base in default_bases() {
                let versions = version_dirs(&base);
                if versions.is_empty() {
                    tried.push(base.join("14.7"));
                }
                candidates.extend(versions);
            }
        }
        for c in candidates {
            if let Some(found) = Self::from_dir(&c) {
                return Ok(found);
            }
            tried.push(c);
        }
        Err(tried)
    }

    /// Accept any reasonable directory inside an ISE install and normalise it.
    pub fn from_dir(p: &Path) -> Option<Self> {
        let mut roots = vec![p.to_path_buf(), p.join("ISE"), p.join("ISE_DS").join("ISE")];
        // .../ISE/bin/lin64 or .../ISE/bin
        if let Some(parent) = p.parent() {
            if p.file_name().is_some_and(|n| platform_dirs().iter().any(|d| n == *d)) {
                if let Some(gp) = parent.parent() {
                    roots.push(gp.to_path_buf());
                }
            } else if p.file_name().is_some_and(|n| n == "bin") {
                roots.push(parent.to_path_buf());
            }
        }
        for root in &roots {
            for plat in platform_dirs() {
                let bin = root.join("bin").join(plat);
                if bin.join(exe_name("xst")).is_file() {
                    let root = root.clone();
                    let version = root
                        .components()
                        .filter_map(|c| c.as_os_str().to_str())
                        .find(|s| {
                            s.split('.').count() == 2
                                && s.split('.')
                                    .all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                        })
                        .map(str::to_string);
                    return Some(Self { root, bin, platform: plat.to_string(), version });
                }
            }
        }
        // The `Xilinx` folder itself (C:\Xilinx, /opt/Xilinx): try its versions, newest first.
        version_dirs(p).iter().find_map(|v| Self::from_dir(v))
    }

    pub fn tool(&self, name: &str) -> PathBuf {
        self.bin.join(exe_name(name))
    }

    /// Equivalent of sourcing `settings64.sh` / `settings64.bat`.
    pub fn command(&self, tool: &str) -> Command {
        let mut cmd = Command::new(self.tool(tool));
        let common = self.root.parent().map(|p| p.join("common"));
        let mut path_dirs = vec![self.bin.clone()];
        let mut lib_dirs = vec![self.root.join("lib").join(&self.platform)];
        if let Some(common) = &common {
            path_dirs.push(common.join("bin").join(&self.platform));
            lib_dirs.push(common.join("lib").join(&self.platform));
        }
        if cfg!(windows) {
            path_dirs.extend(lib_dirs.iter().cloned());
        }
        cmd.env("XILINX", &self.root).env("XILINX_DSP", &self.root);
        if let Some(common) = &common {
            cmd.env("XILINX_COMMON", common);
        }
        cmd.env("PATH", join_env(path_dirs, "PATH"));
        if license_variable().is_none() {
            if let Some(lic) = license_file() {
                cmd.env("XILINXD_LICENSE_FILE", lic);
            }
        }
        if cfg!(unix) {
            cmd.env("LD_LIBRARY_PATH", join_env(lib_dirs, "LD_LIBRARY_PATH"));
            // ISE predates UTF-8 locales; some tools misbehave with them.
            cmd.env("LC_ALL", "C");
        }
        cmd
    }
}

/// Sub-directories named like versions (`14.7`, `13.4`), newest first.
fn version_dirs(base: &Path) -> Vec<PathBuf> {
    let mut versions: Vec<(Vec<u32>, PathBuf)> = fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let key: Option<Vec<u32>> = name.split('.').map(|n| n.parse().ok()).collect();
            key.map(|k| (k, e.path()))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().map(|(_, p)| p).collect()
}

fn join_env(mut dirs: Vec<PathBuf>, var: &str) -> std::ffi::OsString {
    dirs.retain(|d| d.is_dir());
    if let Some(existing) = std::env::var_os(var) {
        dirs.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

pub struct IseBackend {
    explicit: Option<PathBuf>,
}

impl IseBackend {
    pub fn new(explicit: Option<PathBuf>) -> Self {
        Self { explicit }
    }

    fn locate(&self) -> Result<IseInstall, BuildError> {
        IseInstall::locate(self.explicit.as_deref()).map_err(|tried| {
            BuildError::ToolchainMissing(format!(
                "Xilinx ISE 14.7 not found (looked in: {}). Install ISE WebPACK or set its location with --ise-path / OPEN_NEXYS_ISE. See docs/INSTALL_ISE.md.",
                tried.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
            ))
        })
    }
}

/// A step of the flow: tool, arguments, whether failure aborts the build.
pub(crate) struct Step {
    name: &'static str,
    tool: &'static str,
    args: Vec<String>,
    fatal: bool,
}

pub(crate) fn flow_steps(req: &BuildRequest, ucf: &Path) -> Vec<Step> {
    let top = &req.top;
    let part = req.project.device.ise_part();
    let ucf = slash_path(ucf);
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();

    let mut ngd = s(&["-intstyle", "xflow", "-dd", "_ngo", "-nt", "timestamp", "-uc", &ucf, "-p", &part]);
    if req.project.build.allow_unmatched_constraints {
        ngd.push("-aul".into());
    }
    ngd.extend([format!("{top}.ngc"), format!("{top}.ngd")]);

    vec![
        Step {
            name: "Synthesize (XST)",
            tool: "xst",
            args: s(&["-intstyle", "xflow", "-ifn", &format!("{top}.xst"), "-ofn", &format!("{top}.syr")]),
            fatal: true,
        },
        Step { name: "Translate (NGDBuild)", tool: "ngdbuild", args: ngd, fatal: true },
        Step {
            name: "Map",
            tool: "map",
            args: s(&[
                "-intstyle",
                "xflow",
                "-p",
                &part,
                "-cm",
                "area",
                "-pr",
                "b",
                "-c",
                "100",
                "-o",
                &format!("{top}_map.ncd"),
                &format!("{top}.ngd"),
                &format!("{top}.pcf"),
            ]),
            fatal: true,
        },
        Step {
            name: "Place & Route (PAR)",
            tool: "par",
            args: s(&[
                "-w",
                "-intstyle",
                "xflow",
                "-ol",
                "std",
                "-t",
                "1",
                &format!("{top}_map.ncd"),
                &format!("{top}.ncd"),
                &format!("{top}.pcf"),
            ]),
            fatal: true,
        },
        Step {
            name: "Timing analysis (TRCE)",
            tool: "trce",
            args: s(&[
                "-intstyle",
                "xflow",
                "-e",
                "3",
                "-l",
                "3",
                "-s",
                &req.project.device.speed,
                "-xml",
                top,
                &format!("{top}.ncd"),
                "-o",
                &format!("{top}.twr"),
                &format!("{top}.pcf"),
                "-ucf",
                &ucf,
            ]),
            fatal: false,
        },
        Step {
            name: "Generate bitstream (BitGen)",
            tool: "bitgen",
            args: s(&["-intstyle", "xflow", "-f", &format!("{top}.ut"), &format!("{top}.ncd")]),
            fatal: true,
        },
    ]
}

pub(crate) fn prj_file(sources: &[PathBuf]) -> String {
    sources
        .iter()
        .map(|p| {
            let lang = if is_vhdl(p) { "vhdl" } else { "verilog" };
            format!("{lang} work \"{}\"\n", slash_path(p))
        })
        .collect()
}

pub(crate) fn xst_script(top: &str, xst_part: &str) -> String {
    format!(
        r#"set -tmpdir "./xst/projnav.tmp"
set -xsthdpdir "./xst"
run
-ifn {top}.prj
-ifmt mixed
-ofn {top}
-ofmt NGC
-p {xst_part}
-top {top}
-opt_mode Speed
-opt_level 1
-iuc NO
-keep_hierarchy NO
-rtlview No
-glob_opt AllClockNets
-read_cores YES
-write_timing_constraints NO
-cross_clock_analysis NO
-hierarchy_separator /
-bus_delimiter <>
-case maintain
-slice_utilization_ratio 100
-verilog2001 YES
-fsm_extract YES -fsm_encoding Auto
-safe_implementation No
-fsm_style lut
-ram_extract Yes
-ram_style Auto
-rom_extract Yes
-mux_style Auto
-decoder_extract YES
-priority_extract YES
-shreg_extract YES
-shift_extract YES
-xor_collapse YES
-rom_style Auto
-mux_extract YES
-resource_sharing YES
-mult_style auto
-iobuf YES
-max_fanout 500
-bufg 8
-register_duplication YES
-register_balancing No
-slice_packing YES
-optimize_primitives NO
-use_clock_enable Yes
-use_sync_set Yes
-use_sync_reset Yes
-iob auto
-equivalent_register_removal YES
-slice_utilization_ratio_maxmargin 5
"#
    )
}

pub(crate) fn bitgen_options(startup_clk: &str) -> String {
    format!(
        "-w
-g DebugBitstream:No
-g Binary:no
-g CRC:Enable
-g ConfigRate:1
-g ProgPin:PullUp
-g DonePin:PullUp
-g TckPin:PullUp
-g TdiPin:PullUp
-g TdoPin:PullUp
-g TmsPin:PullUp
-g UnusedPin:PullDown
-g UserID:0xFFFFFFFF
-g DCMShutdown:Disable
-g StartUpClk:{startup_clk}
-g DONE_cycle:4
-g GTS_cycle:5
-g GWE_cycle:6
-g LCK_cycle:NoWait
-g Security:None
-g DonePipe:No
-g DriveDone:No
"
    )
}

/// Turn a cryptic ISE message into an actionable suggestion.
pub(crate) fn hint_for(errors: &[String]) -> Option<String> {
    let all = errors.join("\n");
    let has = |s: &str| all.contains(s);
    if has("ConstraintSystem:59") || has("ConstraintSystem:58") || (has("NgdBuild") && has("not found")) {
        Some("A NET in the UCF does not exist in the design. Check the spelling against the top entity's ports, comment out unused lines, or enable \"allow unmatched constraints\".".into())
    } else if has("NgdBuild:604") {
        Some(
            "An instantiated component has no matching entity. Make sure every .vhd file is in the project."
                .into(),
        )
    } else if has("HDLParsers:3264") || has("Can't read file") {
        Some("XST could not open a source file. Check that it still exists; ISE 14.7 also cannot open paths with non-ASCII characters (accents, ñ, ...), so move the project to a folder with a plain ASCII name if that is the case.".into())
    } else if has("HDLCompiler") || has("HDLParsers") || has("Xst:") {
        Some("The VHDL did not compile; the first ERROR line above names the file and line.".into())
    } else if has("Pack:1107") {
        Some("An IO does not fit the pin it is LOC'd to; most often an output placed on an input-only pin (e.g. a switch pin, or a 500K board UCF used on the 1200K board). `open-nexys check` names the port and pin.".into())
    } else if has("Pack:2309") || has("Map:") && has("too many") || has("over-mapped") {
        Some("The design does not fit in the device.".into())
    } else if has("Place:1018") || has("CLOCK_DEDICATED_ROUTE") {
        Some("A clock enters on a non-clock pin. Use the board clock pin (B8 on the Nexys 2) or add `CLOCK_DEDICATED_ROUTE = FALSE` for that net.".into())
    } else if has("Security:9c") || has("Map:258") || has("license") && has("ERROR") {
        Some(LICENSE_HELP.into())
    } else if has("error while loading shared libraries") || has("libPortability") {
        Some(
            "ISE could not load its libraries. See the troubleshooting section of docs/INSTALL_ISE.md."
                .into(),
        )
    } else {
        None
    }
}

/// Pull the "Design Summary" utilization lines out of a MAP report (`*_map.mrp`).
pub(crate) fn parse_map_report(text: &str) -> Vec<(String, String)> {
    let wanted = [
        "Number of Slice Flip Flops",
        "Number of 4 input LUTs",
        "Number of occupied Slices",
        "Number of bonded IOBs",
        "Number of RAMB16s",
        "Number of MULT18X18SIOs",
        "Number of BUFGMUXs",
        "Number of GCLKs",
        "Number of DCMs",
    ];
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some((label, value)) = t.split_once(':') {
            if wanted.contains(&label.trim())
                && value.contains("out of")
                && !out.iter().any(|(l, _): &(String, String)| l == label.trim())
            {
                out.push((label.trim().to_string(), value.split_whitespace().collect::<Vec<_>>().join(" ")));
            }
        }
    }
    out
}

/// (timing met?, max frequency) from the TRCE report, falling back to the PAR report.
pub(crate) fn parse_timing(twr: Option<&str>, par: Option<&str>) -> (Option<bool>, Option<String>) {
    let mut met = None;
    let mut fmax = None;
    if let Some(twr) = twr {
        for line in twr.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("Timing errors:") {
                met = rest.split_whitespace().next().and_then(|n| n.parse::<u64>().ok()).map(|n| n == 0);
            }
            if let Some(i) = t.find("(Maximum frequency:") {
                fmax = Some(t[i + 19..].trim_end_matches(')').trim().to_string());
            }
        }
    }
    if met.is_none() {
        if let Some(par) = par {
            if par.contains("All constraints were met") {
                met = Some(true);
            } else if par.contains("constraints not met") || par.contains("were not met") {
                met = Some(false);
            }
        }
    }
    (met, fmax)
}

impl Backend for IseBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Ise
    }

    fn probe(&self) -> ToolchainStatus {
        match self.locate() {
            Err(e) => ToolchainStatus { ok: false, summary: e.to_string(), details: Vec::new() },
            Ok(ise) => {
                let missing: Vec<&str> = TOOLS.iter().copied().filter(|t| !ise.tool(t).is_file()).collect();
                let mut details = vec![format!("tools: {}", ise.bin.display())];
                if !missing.is_empty() {
                    details.push(format!("missing: {}", missing.join(", ")));
                }
                let p9np = wsl_network_provider();
                if p9np {
                    details.push(format!("problem: {P9NP_FIX}"));
                }
                let license = find_license();
                match &license {
                    Some(l) => details.push(format!("license: {l}")),
                    None => details.push(format!("problem: {LICENSE_HELP}")),
                }
                ToolchainStatus {
                    ok: missing.is_empty() && !p9np && license.is_some(),
                    summary: format!(
                        "ISE {} at {}",
                        ise.version.as_deref().unwrap_or("(unknown version)"),
                        ise.root.display()
                    ),
                    details,
                }
            }
        }
    }

    fn build(
        &self,
        req: &BuildRequest,
        events: &mut dyn FnMut(BuildEvent),
    ) -> Result<BuildOutcome, BuildError> {
        let ise = self.locate()?;
        let project = &req.project;
        let top = &req.top;
        let ucf = project
            .constraints
            .clone()
            .ok_or_else(|| BuildError::Precheck(vec![crate::Diagnostic::error("no UCF file")]))?;
        let work = project.work_dir().join("ise");
        fs::create_dir_all(work.join("xst").join("projnav.tmp"))
            .map_err(|e| BuildError::io(format!("creating {}", work.display()), e))?;
        // XST cannot open non-ASCII paths; hand ISE their 8.3 short names instead.
        let work = ise_path(&work)?;
        let ucf = ise_path(&ucf)?;

        let write = |name: String, body: String| {
            fs::write(work.join(&name), body).map_err(|e| BuildError::io(format!("writing {name}"), e))
        };
        // XST parses every file in the .prj, so testbenches (which use `wait for` and other
        // simulation-only code) would stop synthesis. Leave them out.
        let sim_only = crate::vhdl::scan_files(&project.sources)
            .map(|s| s.simulation_only_files(top))
            .unwrap_or_default();
        let synth_sources: Vec<PathBuf> = project
            .sources
            .iter()
            .filter(|s| !sim_only.contains(s))
            .map(|s| ise_path(s))
            .collect::<Result<_, _>>()?;
        write(format!("{top}.prj"), prj_file(&synth_sources))?;
        write(format!("{top}.xst"), xst_script(top, &project.device.xst_part()))?;
        write(format!("{top}.ut"), bitgen_options(project.build.startup_clk.bitgen_value()))?;

        events(BuildEvent::Info(format!("Using {}", ise.root.display())));
        events(BuildEvent::Info(format!("Working directory: {}", work.display())));
        for f in &sim_only {
            events(BuildEvent::Info(format!("Leaving testbench {} out of synthesis", f.display())));
        }
        let p9np = wsl_network_provider();
        if p9np {
            events(BuildEvent::Output { line: format!("WARNING: {P9NP_FIX}"), kind: LineKind::Warning });
        }

        let steps = flow_steps(req, &ucf);
        let total = steps.len();
        let mut warnings = 0usize;
        let mut vcredist_noted = false;
        for (index, step) in steps.into_iter().enumerate() {
            events(BuildEvent::StageStarted { name: step.name, index, total });
            let mut errors = Vec::new();
            let mut exit_crash = Vec::new();
            let mut attempt = 1;
            let result = loop {
                let mut cmd = ise.command(step.tool);
                cmd.args(&step.args).current_dir(&work);
                exit_crash.clear();
                let mut joiner = LineJoiner::default();
                let mut emit = |line: String| {
                    if is_vcredist_banner(&line) {
                        if !vcredist_noted {
                            vcredist_noted = true;
                            events(BuildEvent::Info("ISE reports that the Visual C++ 2008 runtime is not installed. This is harmless: the tools work without it (install vcredist_x64.exe from ISE's common\\bin\\nt64 folder to silence the message).".into()));
                        }
                        return;
                    }
                    if is_exit_crash(&line) {
                        exit_crash.push(line);
                        return;
                    }
                    let kind = LineKind::classify(&line);
                    match kind {
                        LineKind::Error if errors.len() < 50 => errors.push(line.clone()),
                        LineKind::Warning => warnings += 1,
                        _ => {}
                    }
                    events(BuildEvent::Output { line, kind });
                };
                let result =
                    run_streaming_watched(cmd, &req.cancel, Some(startup_silence(attempt)), &mut |line| {
                        joiner.push(line, &mut emit)
                    });
                joiner.finish(&mut emit);
                // A hang while starting is usually SmartHeap's start-up race (see
                // STARTUP_ATTEMPTS) and goes away on the next try. P9NP hangs every time.
                if let Err(RunError::Silent { seconds, .. }) = &result {
                    if !p9np && attempt < STARTUP_ATTEMPTS {
                        attempt += 1;
                        events(BuildEvent::Notice(format!(
                            "{} hung while starting (no output for {seconds} s; an intermittent ISE 14.7 problem on recent Windows); restarting it ({attempt}/{STARTUP_ATTEMPTS})",
                            step.tool
                        )));
                        continue;
                    }
                }
                break result;
            };
            let succeeded = matches!(&result, Ok(s) if s.success());
            if !exit_crash.is_empty() {
                if succeeded {
                    events(BuildEvent::Info(format!(
                        "{} printed \"This application has requested the Runtime to terminate it in an unusual way\" while exiting: a known, harmless ISE 14.7 crash at exit. It finished its work first (exit code 0).",
                        step.tool
                    )));
                } else {
                    for line in exit_crash.drain(..) {
                        events(BuildEvent::Output { line, kind: LineKind::Normal });
                    }
                }
            }
            let status = match result {
                Ok(status) => status,
                Err(RunError::Cancelled) => return Err(BuildError::Cancelled),
                Err(e @ RunError::Silent { .. }) => {
                    events(BuildEvent::StageFinished { name: step.name, ok: false });
                    return Err(BuildError::StageFailed {
                        stage: step.name,
                        code: None,
                        errors: vec![e.to_string()],
                        hint: Some(if p9np {
                            P9NP_FIX.to_string()
                        } else {
                            format!("The ISE tool hung while starting, {STARTUP_ATTEMPTS} times in a row. Run it by hand in a console to see why; see docs/INSTALL_ISE.md, Troubleshooting.")
                        }),
                    });
                }
                Err(e) => return Err(BuildError::io(step.name, std::io::Error::other(e.to_string()))),
            };
            events(BuildEvent::StageFinished { name: step.name, ok: status.success() });
            if !status.success() {
                if step.fatal {
                    let hint = hint_for(&errors);
                    return Err(BuildError::StageFailed {
                        stage: step.name,
                        code: status.code(),
                        errors,
                        hint,
                    });
                }
                events(BuildEvent::Info(format!("{} reported problems; continuing", step.name)));
            }
        }

        let produced = work.join(format!("{top}.bit"));
        if !produced.is_file() {
            return Err(BuildError::io(
                "bitgen did not produce a .bit file",
                std::io::ErrorKind::NotFound.into(),
            ));
        }
        let output = project.output_bit(top);
        if output != produced {
            if let Some(dir) = output.parent() {
                fs::create_dir_all(dir)
                    .map_err(|e| BuildError::io(format!("creating {}", dir.display()), e))?;
            }
            fs::copy(&produced, &output)
                .map_err(|e| BuildError::io(format!("copying to {}", output.display()), e))?;
        }

        let read =
            |name: String| fs::read(work.join(name)).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
        let utilization = read(format!("{top}_map.mrp")).map(|t| parse_map_report(&t)).unwrap_or_default();
        let (timing_met, max_frequency) =
            parse_timing(read(format!("{top}.twr")).as_deref(), read(format!("{top}.par")).as_deref());
        // A layout from an earlier open-flow build no longer matches this bitstream.
        let _ = fs::remove_file(crate::layout::path_for(&output));
        Ok(BuildOutcome {
            bitstream: output,
            summary: BuildSummary { warnings, utilization, timing_met, max_frequency },
            layout: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MRP: &str = "Design Summary
--------------
Number of errors:      0
Logic Utilization:
  Number of Slice Flip Flops:         168 out of   9,312    1%
  Number of 4 input LUTs:             507 out of   9,312    5%
Logic Distribution:
  Number of occupied Slices:                          340 out of   4,656    7%
Total Number 4 input LUTs:            544 out of   9,312    5%
  Number of bonded IOBs:               23 out of     232    9%
  Number of GCLKs:                     1 out of      24    4%
";

    #[test]
    fn map_report() {
        let u = parse_map_report(MRP);
        assert_eq!(u.len(), 5);
        assert_eq!(u[2], ("Number of occupied Slices".into(), "340 out of 4,656 7%".into()));
    }

    #[test]
    fn timing_report() {
        let twr =
            "Timing errors: 0  Score: 0\n   Minimum period:  11.881ns   (Maximum frequency:  84.168MHz)\n";
        assert_eq!(parse_timing(Some(twr), None), (Some(true), Some("84.168MHz".into())));
        assert_eq!(parse_timing(None, Some("All constraints were met.")).0, Some(true));
        assert_eq!(parse_timing(Some("Timing errors: 3  Score: 120"), None).0, Some(false));
    }

    #[test]
    fn hints() {
        let e = vec![
            "ERROR:ConstraintSystem:59 - Constraint <NET \"sw<0>\" LOC = \"G18\";>: NET \"sw<0>\" not found."
                .to_string(),
        ];
        assert!(hint_for(&e).unwrap().contains("UCF"));
    }

    #[test]
    fn prj_lists_languages() {
        let prj = prj_file(&[PathBuf::from("/a/top.vhd"), PathBuf::from("/a/x.v")]);
        assert_eq!(prj, "vhdl work \"/a/top.vhd\"\nverilog work \"/a/x.v\"\n");
    }
}
