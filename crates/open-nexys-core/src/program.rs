//! Program the Nexys 2 over its on-board USB port.
//!
//! Two tools are supported:
//!
//! * **openFPGALoader** (open source, Linux/Windows/macOS) with its `digilent_adept`
//!   cable driver, which talks to the board's Digilent USB programmer directly.
//! * **Digilent Adept** command-line utilities (`djtgcfg`, Windows/Linux).
//!
//! Both see the board's JTAG chain: the FPGA (XC3S500E or XC3S1200E) and the XCF04S
//! Platform Flash. The chain is detected first, then the right device is programmed.
//! Bitstreams are adjusted automatically: JTAG loads get a JTAG start-up clock, flash
//! images a CCLK start-up clock (needed to boot from the flash).

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::flash::{self, StartupClock};
use crate::runner::{run_streaming, CancelToken, RunError};
use crate::util::{find_in_path, tool_command};

/// Digilent's USB vendor ID.
pub const DIGILENT_VID: u16 = 0x1443;
/// Product IDs of Digilent's FX2-based programmers (Nexys 2, Basys 2, ...), most likely first.
pub const DIGILENT_PIDS: &[u16] = &[0x0005, 0x0007, 0x0001];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    OpenFpgaLoader,
    Adept,
}

impl std::fmt::Display for ToolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ToolKind::OpenFpgaLoader => "openFPGALoader",
            ToolKind::Adept => "Digilent Adept (djtgcfg)",
        })
    }
}

impl ToolKind {
    /// The executable that is missing when this tool was asked for, for error messages.
    pub fn missing_name(&self) -> &'static str {
        match self {
            ToolKind::OpenFpgaLoader => "openFPGALoader",
            ToolKind::Adept => "djtgcfg (Digilent Adept 2 Utilities)",
        }
    }

    pub fn install_hint(&self) -> &'static str {
        match self {
            ToolKind::OpenFpgaLoader => "Install it (https://github.com/trabucayre/openFPGALoader, also in OSS CAD Suite), put it on PATH, or pass its location.",
            ToolKind::Adept => "Install the Adept 2 Runtime and Utilities from Digilent (https://digilent.com/reference/software/adept/start), put djtgcfg on PATH, or pass its location.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Load the FPGA directly (lost at power-off).
    Fpga,
    /// Write the Platform Flash (the FPGA boots from it at power-up).
    Flash,
}

#[derive(Debug, Clone, Default)]
pub struct ProgramOptions {
    /// Force a tool; otherwise openFPGALoader is preferred, then Adept.
    pub tool: Option<ToolKind>,
    pub openfpgaloader: Option<PathBuf>,
    pub djtgcfg: Option<PathBuf>,
    /// openFPGALoader cable (default `digilent_adept`, e.g. `digilent_hs2` for an external cable).
    pub cable: Option<String>,
    /// USB product ID of the board's programmer (default: detected / tried in turn).
    pub pid: Option<u16>,
    /// Adept device name (default: the first device, preferring one called Nexys2).
    pub adept_device: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainDevice {
    pub index: usize,
    pub idcode: Option<u32>,
    /// e.g. `xc3s500e`, `xcf04s`.
    pub name: String,
}

impl ChainDevice {
    pub fn is_fpga(&self) -> bool {
        self.name.to_ascii_lowercase().starts_with("xc3s")
    }
    pub fn is_flash(&self) -> bool {
        self.name.to_ascii_lowercase().starts_with("xcf")
    }
}

#[derive(Debug, Clone)]
pub struct ProgramReport {
    pub tool: ToolKind,
    pub device: ChainDevice,
    /// The file actually sent to the tool (may be an adjusted copy).
    pub file: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum ProgramError {
    #[error("no programming tool found. Install openFPGALoader (https://github.com/trabucayre/openFPGALoader, also in OSS CAD Suite) or Digilent Adept, or pass its location")]
    NoTool,
    #[error("{} not found. {}", .0.missing_name(), .0.install_hint())]
    RequestedToolMissing(ToolKind),
    #[error("{tool} is not installed or could not be started: {detail}")]
    ToolFailed { tool: ToolKind, detail: String },
    #[error("board not found: {0}")]
    NoBoard(String),
    #[error("the JTAG chain has no {0}; found: {1}")]
    NotInChain(&'static str, String),
    #[error("programming failed{}: {last}", .code.map(|c| format!(" (exit code {c})")).unwrap_or_default())]
    Failed { code: Option<i32>, last: String },
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    File(String),
}

fn known_adept_paths() -> Vec<PathBuf> {
    if cfg!(windows) {
        ["C:\\Program Files\\Digilent\\AdeptUtilities", "C:\\Program Files (x86)\\Digilent\\AdeptUtilities"]
            .iter()
            .map(|d| Path::new(d).join("djtgcfg.exe"))
            .collect()
    } else {
        vec![PathBuf::from("/usr/bin/djtgcfg"), PathBuf::from("/usr/local/bin/djtgcfg")]
    }
}

pub fn find_tool(kind: ToolKind, opts: &ProgramOptions) -> Option<PathBuf> {
    match kind {
        ToolKind::OpenFpgaLoader => opts
            .openfpgaloader
            .clone()
            .or_else(|| std::env::var_os("OPEN_NEXYS_OPENFPGALOADER").map(PathBuf::from))
            .or_else(|| find_in_path("openFPGALoader")),
        ToolKind::Adept => opts
            .djtgcfg
            .clone()
            .or_else(|| std::env::var_os("OPEN_NEXYS_DJTGCFG").map(PathBuf::from))
            .or_else(|| find_in_path("djtgcfg"))
            .or_else(|| known_adept_paths().into_iter().find(|p| p.is_file())),
    }
}

/// Digilent USB devices currently plugged in (Linux only; elsewhere returns empty).
pub fn usb_digilent_pids() -> Vec<u16> {
    let mut out = Vec::new();
    if cfg!(windows) {
        // `pnputil /enum-devices` (Windows 10 2004+). The labels are localized, but the
        // instance IDs (`USB\VID_1443&PID_0005\...`) are not.
        let mut cmd = Command::new("pnputil");
        cmd.args(["/enum-devices", "/connected"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if let Ok(o) = cmd.output() {
            let text = String::from_utf8_lossy(&o.stdout).to_ascii_uppercase();
            let tag = format!("USB\\VID_{DIGILENT_VID:04X}&PID_");
            for (i, _) in text.match_indices(&tag) {
                let hex = text.get(i + tag.len()..i + tag.len() + 4);
                if let Some(pid) = hex.and_then(|h| u16::from_str_radix(h, 16).ok()) {
                    if !out.contains(&pid) {
                        out.push(pid);
                    }
                }
            }
        }
        return out;
    }
    if let Ok(dir) = std::fs::read_dir("/sys/bus/usb/devices") {
        for e in dir.flatten() {
            let read = |f: &str| std::fs::read_to_string(e.path().join(f)).ok();
            if read("idVendor").and_then(|v| u16::from_str_radix(v.trim(), 16).ok()) == Some(DIGILENT_VID) {
                if let Some(pid) = read("idProduct").and_then(|v| u16::from_str_radix(v.trim(), 16).ok()) {
                    out.push(pid);
                }
            }
        }
    }
    out
}

/// Run a tool and capture its output (also streamed to `log`).
fn run(
    cmd: Command,
    cancel: &CancelToken,
    tool: ToolKind,
    log: &mut dyn FnMut(String),
) -> Result<(bool, Option<i32>, Vec<String>), ProgramError> {
    let mut lines = Vec::new();
    let status = run_streaming(cmd, cancel, &mut |l| {
        log(l.clone());
        lines.push(l);
    })
    .map_err(|e| match e {
        RunError::Cancelled => ProgramError::Cancelled,
        e => ProgramError::ToolFailed { tool, detail: e.to_string() },
    })?;
    Ok((status.success(), status.code(), lines))
}

fn last_meaningful(lines: &[String]) -> String {
    lines
        .iter()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .unwrap_or_else(|| "no output".into())
}

/// Parse `openFPGALoader --detect` output.
pub fn parse_ofl_detect(lines: &[String]) -> Vec<ChainDevice> {
    let mut devs: Vec<ChainDevice> = Vec::new();
    for l in lines {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("index ") {
            if let Ok(i) = rest.trim_end_matches(':').trim().parse() {
                devs.push(ChainDevice { index: i, idcode: None, name: String::new() });
            }
            continue;
        }
        let Some(d) = devs.last_mut() else { continue };
        let (key, val) = match t.split_once(char::is_whitespace) {
            Some((k, v)) => (k, v.trim()),
            None => continue,
        };
        match key {
            "idcode" => d.idcode = u32::from_str_radix(val.trim_start_matches("0x"), 16).ok(),
            "model" | "type" => d.name = val.to_string(),
            _ => {}
        }
    }
    devs
}

/// Parse `djtgcfg init` output (`Device 0: XC3S500E`).
pub fn parse_adept_init(lines: &[String]) -> Vec<ChainDevice> {
    lines
        .iter()
        .filter_map(|l| {
            let t = l.trim();
            let rest = t.strip_prefix("Device ")?;
            let (idx, name) = rest.split_once(':')?;
            Some(ChainDevice {
                index: idx.trim().parse().ok()?,
                idcode: None,
                name: name.trim().to_ascii_lowercase(),
            })
        })
        .collect()
}

/// Parse `djtgcfg enum` output (`Device: Nexys2`).
pub fn parse_adept_enum(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|l| l.trim().strip_prefix("Device:").map(|n| n.trim().to_string()))
        .filter(|n| !n.is_empty())
        .collect()
}

fn describe(chain: &[ChainDevice]) -> String {
    if chain.is_empty() {
        "nothing".into()
    } else {
        chain.iter().map(|d| format!("{}={}", d.index, d.name)).collect::<Vec<_>>().join(", ")
    }
}

fn pick(chain: &[ChainDevice], target: Target) -> Result<ChainDevice, ProgramError> {
    let (what, f): (&'static str, fn(&ChainDevice) -> bool) = match target {
        Target::Fpga => ("Spartan-3E FPGA", ChainDevice::is_fpga),
        Target::Flash => ("XCF Platform Flash", ChainDevice::is_flash),
    };
    chain.iter().find(|d| f(d)).cloned().ok_or_else(|| ProgramError::NotInChain(what, describe(chain)))
}

/// Write a copy of `bit` with the start-up clock `target` needs (if it differs).
fn prepare_bitstream(
    bit: &Path,
    target: Target,
    log: &mut dyn FnMut(String),
) -> Result<PathBuf, ProgramError> {
    let data = std::fs::read(bit).map_err(|e| ProgramError::File(format!("{}: {e}", bit.display())))?;
    let want = match target {
        Target::Fpga => StartupClock::JtagClk,
        Target::Flash => StartupClock::Cclk,
    };
    let have =
        flash::startup_clock(&data).map_err(|e| ProgramError::File(format!("{}: {e}", bit.display())))?;
    if have == want {
        return Ok(bit.to_path_buf());
    }
    log(format!("Bitstream starts up on {have}; making a copy that uses {want} (required for this target)"));
    let fixed = flash::with_startup_clock(&data, want).map_err(|e| ProgramError::File(e.to_string()))?;
    let suffix = if target == Target::Flash { "flash" } else { "jtag" };
    let stem = bit.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "design".into());
    let out = bit.with_file_name(format!("{stem}_{suffix}.bit"));
    std::fs::write(&out, fixed).map_err(|e| ProgramError::File(format!("{}: {e}", out.display())))?;
    Ok(out)
}

/// Detect the board and program `bit` into the FPGA or the Platform Flash.
pub fn program(
    bit: &Path,
    target: Target,
    opts: &ProgramOptions,
    cancel: &CancelToken,
    log: &mut dyn FnMut(String),
) -> Result<ProgramReport, ProgramError> {
    let tool = match opts.tool {
        Some(t) => t,
        None if find_tool(ToolKind::OpenFpgaLoader, opts).is_some() => ToolKind::OpenFpgaLoader,
        None if find_tool(ToolKind::Adept, opts).is_some() => ToolKind::Adept,
        None => return Err(ProgramError::NoTool),
    };
    let exe = find_tool(tool, opts).ok_or(ProgramError::RequestedToolMissing(tool))?;
    let file = prepare_bitstream(bit, target, log)?;
    match tool {
        ToolKind::OpenFpgaLoader => program_ofl(&exe, &file, target, opts, cancel, log),
        ToolKind::Adept => program_adept(&exe, &file, target, opts, cancel, log),
    }
}

fn program_ofl(
    exe: &Path,
    file: &Path,
    target: Target,
    opts: &ProgramOptions,
    cancel: &CancelToken,
    log: &mut dyn FnMut(String),
) -> Result<ProgramReport, ProgramError> {
    let tool = ToolKind::OpenFpgaLoader;
    let cable = opts.cable.clone().unwrap_or_else(|| "digilent_adept".into());
    // Candidate USB IDs for the board's programmer.
    let pids: Vec<Option<u16>> = if let Some(p) = opts.pid {
        vec![Some(p)]
    } else if cable == "digilent_adept" {
        let plugged = usb_digilent_pids();
        if plugged.is_empty() {
            DIGILENT_PIDS.iter().map(|&p| Some(p)).collect()
        } else {
            plugged.into_iter().map(Some).collect()
        }
    } else {
        vec![None]
    };
    let base = |pid: Option<u16>| {
        let mut c = tool_command(exe);
        c.args(["-c", &cable]);
        if let Some(pid) = pid {
            c.args(["--vid", &format!("0x{DIGILENT_VID:04x}"), "--pid", &format!("0x{pid:04x}")]);
        }
        c
    };

    let mut chain = Vec::new();
    let mut used_pid = None;
    let mut last = String::new();
    for pid in &pids {
        log(format!(
            "Detecting the JTAG chain (cable {cable}{})",
            pid.map(|p| format!(", USB {DIGILENT_VID:04x}:{p:04x}")).unwrap_or_default()
        ));
        let mut cmd = base(*pid);
        cmd.arg("--detect");
        let (_, _, lines) = run(cmd, cancel, tool, log)?;
        chain = parse_ofl_detect(&lines);
        if !chain.is_empty() {
            used_pid = *pid;
            break;
        }
        last = last_meaningful(&lines);
    }
    if chain.is_empty() {
        let hint = if cfg!(target_os = "linux") {
            " Is the board plugged in and switched on? On Linux the USB device also needs permissions (see docs/PROGRAMMING.md for the udev rule)."
        } else if cfg!(windows) && !usb_digilent_pids().is_empty() {
            " The board is connected, but openFPGALoader cannot open it: it is probably bound to Digilent's Adept driver (ISE installs it), not WinUSB. Install the Digilent Adept 2 Utilities so Open Nexys can use djtgcfg, or switch the device to WinUSB with Zadig (see docs/PROGRAMMING.md)."
        } else {
            " Is the board plugged in and switched on?"
        };
        return Err(ProgramError::NoBoard(format!("{last}.{hint}")));
    }
    let dev = pick(&chain, target)?;
    log(format!("Programming {} (chain position {}) with {}", dev.name, dev.index, file.display()));
    let mut cmd = base(used_pid);
    cmd.args(["--index-chain", &dev.index.to_string()]).arg(file);
    let (ok, code, lines) = run(cmd, cancel, tool, log)?;
    let failed = lines.iter().any(|l| l.contains("Error") || l.contains("error:"));
    if !ok || failed {
        return Err(ProgramError::Failed { code, last: last_meaningful(&lines) });
    }
    Ok(ProgramReport { tool, device: dev, file: file.to_path_buf() })
}

fn program_adept(
    exe: &Path,
    file: &Path,
    target: Target,
    opts: &ProgramOptions,
    cancel: &CancelToken,
    log: &mut dyn FnMut(String),
) -> Result<ProgramReport, ProgramError> {
    let tool = ToolKind::Adept;
    let device = match &opts.adept_device {
        Some(d) => d.clone(),
        None => {
            let mut cmd = tool_command(exe);
            cmd.arg("enum");
            let (_, _, lines) = run(cmd, cancel, tool, log)?;
            let devs = parse_adept_enum(&lines);
            devs.iter()
                .find(|d| d.to_ascii_lowercase().contains("nexys2"))
                .or(devs.first())
                .cloned()
                .ok_or_else(|| {
                    ProgramError::NoBoard(format!("Adept lists no devices ({})", last_meaningful(&lines)))
                })?
        }
    };
    let mut cmd = tool_command(exe);
    cmd.args(["init", "-d", &device]);
    let (_, _, lines) = run(cmd, cancel, tool, log)?;
    let chain = parse_adept_init(&lines);
    if chain.is_empty() {
        return Err(ProgramError::NoBoard(format!("{device}: {}", last_meaningful(&lines))));
    }
    let dev = pick(&chain, target)?;
    // Adept programs the Platform Flash from an .mcs image.
    let send = if target == Target::Flash {
        let data = std::fs::read(file).map_err(|e| ProgramError::File(e.to_string()))?;
        let mcs =
            flash::bit_to_mcs(&data, flash::XCF04S_BYTES).map_err(|e| ProgramError::File(e.to_string()))?;
        let path = file.with_extension("mcs");
        std::fs::write(&path, mcs).map_err(|e| ProgramError::File(format!("{}: {e}", path.display())))?;
        path
    } else {
        file.to_path_buf()
    };
    log(format!("Programming {} (chain position {}) with {}", dev.name, dev.index, send.display()));
    let mut cmd = tool_command(exe);
    cmd.args(["prog", "-d", &device, "-i", &dev.index.to_string(), "-f"]).arg(&send);
    let (ok, code, lines) = run(cmd, cancel, tool, log)?;
    let succeeded = lines.iter().any(|l| l.contains("succeeded"));
    if !ok || !succeeded {
        return Err(ProgramError::Failed { code, last: last_meaningful(&lines) });
    }
    Ok(ProgramReport { tool, device: dev, file: send })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(str::to_string).collect()
    }

    #[test]
    fn requested_tool_missing_names_it() {
        let msg = ProgramError::RequestedToolMissing(ToolKind::Adept).to_string();
        assert!(msg.starts_with("djtgcfg (Digilent Adept 2 Utilities) not found."), "{msg}");
        assert!(!msg.contains("openFPGALoader"), "{msg}");
    }

    #[test]
    fn parses_openfpgaloader_detect() {
        let out = "index 0:\n\tidcode 0x1c22093\n\tmanufacturer xilinx\n\tfamily spartan3e\n\tmodel  xc3s500e\n\tirlength 6\nindex 1:\n\tidcode 0x5046093\n\tmanufacturer xilinx\n\tfamily xcf\n\tmodel  xcf04s\n\tirlength 8\n";
        let chain = parse_ofl_detect(&lines(out));
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0], ChainDevice { index: 0, idcode: Some(0x01c22093), name: "xc3s500e".into() });
        assert!(chain[1].is_flash());
        assert_eq!(pick(&chain, Target::Flash).unwrap().index, 1);
    }

    #[test]
    fn parses_adept() {
        let e = "Found 1 device(s)\n\nDevice: Nexys2\n    Product Name:   Nexys2 - 500\n";
        assert_eq!(parse_adept_enum(&lines(e)), ["Nexys2"]);
        let i =
            "Initializing scan chain...\nFound 2 device(s):\n    Device 0: XC3S500E\n    Device 1: XCF04S\n";
        let chain = parse_adept_init(&lines(i));
        assert_eq!(pick(&chain, Target::Fpga).unwrap().name, "xc3s500e");
        assert_eq!(pick(&chain, Target::Flash).unwrap().index, 1);
    }

    #[test]
    fn missing_device_is_explained() {
        let chain = vec![ChainDevice { index: 0, idcode: None, name: "xc3s500e".into() }];
        let e = pick(&chain, Target::Flash).unwrap_err().to_string();
        assert!(e.contains("XCF") && e.contains("0=xc3s500e"), "{e}");
    }
}
