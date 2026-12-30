//! Program the Nexys 2 over its on-board USB port.
//!
//! Four ways are supported:
//!
//! * The **built-in USB programmer** (see [`crate::usbjtag`]): loads a small JTAG firmware into
//!   the board's USB chip and drives it directly. Needs nothing installed on Linux.
//! * The **Digilent Adept runtime** (`dmgr`/`djtg`), driven directly with built-in JTAG code
//!   (see [`crate::adept`]). ISE 14.7 installs it with the board's USB driver.
//! * **openFPGALoader** (open source, Linux/Windows/macOS) with its `digilent_adept`
//!   cable driver, which talks to the board's Digilent USB programmer directly.
//! * **Digilent Adept** command-line utilities (`djtgcfg`), when the runtime cannot be loaded.
//!
//! All see the board's JTAG chain: the FPGA (XC3S500E or XC3S1200E) and the XCF04S
//! Platform Flash. The chain is detected first, then the right device is programmed.
//! Bitstreams are adjusted automatically: JTAG loads get a JTAG start-up clock, flash
//! images a CCLK start-up clock (needed to boot from the flash).

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::adept;
use crate::flash::{self, StartupClock};
use crate::runner::{run_streaming, CancelToken, RunError};
use crate::util::{find_in_path, find_tool_exe, tool_command};

/// Digilent's USB vendor ID.
pub const DIGILENT_VID: u16 = 0x1443;
/// Product IDs of Digilent's FX2-based programmers (Nexys 2, Basys 2, ...), most likely first.
pub const DIGILENT_PIDS: &[u16] = &[0x0005, 0x0007, 0x0001];
/// The Nexys 2's programmer, which only the built-in programmer and Adept can drive.
pub const NEXYS2_PID: u16 = 0x0005;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    OpenFpgaLoader,
    Adept,
    /// Built in: the Nexys 2's own USB chip running the usb_jtag firmware.
    Usb,
}

impl std::fmt::Display for ToolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ToolKind::OpenFpgaLoader => "openFPGALoader",
            ToolKind::Adept => "Digilent Adept",
            ToolKind::Usb => "built-in USB",
        })
    }
}

impl ToolKind {
    /// The executable that is missing when this tool was asked for, for error messages.
    pub fn missing_name(&self) -> &'static str {
        match self {
            ToolKind::OpenFpgaLoader => "openFPGALoader",
            ToolKind::Adept => "Digilent Adept runtime (djtg)",
            ToolKind::Usb => "Nexys 2 USB programmer",
        }
    }

    pub fn install_hint(&self) -> &'static str {
        match self {
            ToolKind::OpenFpgaLoader => "Install it (https://github.com/trabucayre/openFPGALoader, also in OSS CAD Suite), put it on PATH, or pass its location.",
            ToolKind::Adept => "ISE 14.7 installs it; otherwise install the free Adept 2 Runtime from Digilent (https://digilent.com/reference/software/adept/start).",
            ToolKind::Usb => "Is the board plugged in and switched on?",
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
    /// Force a tool; otherwise the Adept runtime is used when it sees a board, else the built-in
    /// USB programmer when a Nexys 2 is connected, else openFPGALoader.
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
    /// After writing the Platform Flash: whether the FPGA was seen booting from it
    /// (`None` when the tool cannot tell).
    pub booted: Option<bool>,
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
    /// Linux: the board needs a udev rule and no password prompt could be shown; a GUI can ask
    /// for the password and call [`crate::usbjtag::install_udev_rule_with_password`].
    #[error("{0}")]
    UsbPermission(String),
    /// Windows: the board has no driver the built-in programmer can use; a GUI can offer
    /// [`crate::windriver::install_elevated`].
    #[error("{0}")]
    NeedsDriver(String),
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

/// The tool's location: the openFPGALoader executable, or for Adept the runtime library
/// (used directly; see [`crate::adept`]) or, failing that, `djtgcfg`.
pub fn find_tool(kind: ToolKind, opts: &ProgramOptions) -> Option<PathBuf> {
    match kind {
        ToolKind::OpenFpgaLoader => opts
            .openfpgaloader
            .clone()
            .or_else(|| std::env::var_os("OPEN_NEXYS_OPENFPGALOADER").map(PathBuf::from))
            .or_else(|| find_tool_exe("openFPGALoader")),
        ToolKind::Adept => opts
            .djtgcfg
            .clone()
            .or_else(|| adept::Runtime::load().ok().map(|r| r.location.clone()))
            .or_else(|| find_djtgcfg(opts)),
        // Built in: there is nothing to look for.
        ToolKind::Usb => None,
    }
}

fn find_djtgcfg(opts: &ProgramOptions) -> Option<PathBuf> {
    opts.djtgcfg
        .clone()
        .or_else(|| std::env::var_os("OPEN_NEXYS_DJTGCFG").map(PathBuf::from))
        .or_else(|| find_in_path("djtgcfg"))
        .or_else(|| known_adept_paths().into_iter().find(|p| p.is_file()))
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
    // The Adept runtime (installed with ISE 14.7, or on its own) owns the board whenever its
    // driver is bound to it, so prefer it when it sees a board; openFPGALoader otherwise.
    let runtime = if opts.djtgcfg.is_none() && opts.tool != Some(ToolKind::OpenFpgaLoader) {
        adept::Runtime::load().ok()
    } else {
        None
    };
    let tool = match opts.tool {
        Some(t) => t,
        None if runtime.as_ref().is_some_and(|r| !r.devices().is_empty()) => ToolKind::Adept,
        // An explicit openFPGALoader cable means an external programmer. On Windows the board
        // needs the WinUSB driver for the built-in programmer (see `windriver`).
        None if opts.cable.is_none() && crate::usbjtag::detect().is_some() && crate::windriver::usable() => {
            ToolKind::Usb
        }
        // A board with no driver at all: openFPGALoader would need Adept's too, so say what fixes it.
        None if opts.cable.is_none() && crate::windriver::needs_install() => {
            return Err(ProgramError::NeedsDriver(crate::windriver::needs_install_message()))
        }
        None if find_tool(ToolKind::OpenFpgaLoader, opts).is_some() => ToolKind::OpenFpgaLoader,
        None if runtime.is_some() || find_djtgcfg(opts).is_some() => ToolKind::Adept,
        None => return Err(ProgramError::NoTool),
    };
    let file = prepare_bitstream(bit, target, log)?;
    match tool {
        ToolKind::OpenFpgaLoader => {
            let exe = find_tool(tool, opts).ok_or(ProgramError::RequestedToolMissing(tool))?;
            program_ofl(&exe, &file, target, opts, cancel, log)
        }
        ToolKind::Usb => {
            log("Using the built-in USB programmer".into());
            let cable = crate::usbjtag::open(log).map_err(|e| match e {
                crate::usbjtag::OpenError::Permission(m) => ProgramError::UsbPermission(m),
                // On Windows the JTAG firmware's ID may still lack the driver (new USB port).
                _ if crate::windriver::needs_install() => {
                    ProgramError::NeedsDriver(crate::windriver::needs_install_message())
                }
                crate::usbjtag::OpenError::Other(m) => ProgramError::NoBoard(m),
            })?;
            program_chain(cable, "Nexys 2", ToolKind::Usb, &file, target, cancel, log)
        }
        ToolKind::Adept => match runtime {
            Some(rt) => program_runtime(&rt, &file, target, opts, cancel, log),
            None => {
                let exe = find_djtgcfg(opts).ok_or(ProgramError::RequestedToolMissing(tool))?;
                program_adept(&exe, &file, target, opts, cancel, log)
            }
        },
    }
}

/// Program through the Adept runtime library directly (no `djtgcfg` needed).
fn program_runtime(
    rt: &adept::Runtime,
    file: &Path,
    target: Target,
    opts: &ProgramOptions,
    cancel: &CancelToken,
    log: &mut dyn FnMut(String),
) -> Result<ProgramReport, ProgramError> {
    let tool = ToolKind::Adept;
    log(format!("Using the Digilent Adept runtime ({})", rt.location.display()));
    let devices = rt.devices();
    let device = match &opts.adept_device {
        Some(d) => d.clone(),
        None => devices
            .iter()
            .map(|(name, _)| name)
            .find(|n| n.to_ascii_lowercase().contains("nexys2"))
            .or(devices.first().map(|(n, _)| n))
            .cloned()
            .ok_or_else(|| {
                let hint = if !usb_digilent_pids().is_empty() {
                    " A Digilent USB device is connected but the Adept runtime cannot see it: it is probably bound to another driver (e.g. WinUSB from Zadig). Use --tool openfpgaloader, or reinstall the Digilent driver."
                } else {
                    " Is the board plugged in and switched on?"
                };
                ProgramError::NoBoard(format!("the Adept runtime sees no Digilent device.{hint}"))
            })?,
    };
    let cable = rt.open_jtag(&device).map_err(|e| ProgramError::NoBoard(format!("{device}: {e}")))?;
    program_chain(cable, &device, tool, file, target, cancel, log)
}

/// Detect the JTAG chain behind `cable` and program `file` with the built-in JTAG code.
fn program_chain<C: adept::Cable>(
    cable: C,
    device: &str,
    tool: ToolKind,
    file: &Path,
    target: Target,
    cancel: &CancelToken,
    log: &mut dyn FnMut(String),
) -> Result<ProgramReport, ProgramError> {
    let fail = |e: String| {
        if e == adept::CANCELLED {
            ProgramError::Cancelled
        } else {
            ProgramError::Failed { code: None, last: e }
        }
    };
    let mut chain =
        adept::Chain::detect(cable).map_err(|e| ProgramError::NoBoard(format!("{device}: {e}")))?;
    let list: Vec<ChainDevice> = chain
        .devices
        .iter()
        .enumerate()
        .map(|(index, d)| ChainDevice { index, idcode: Some(d.idcode), name: d.name.to_string() })
        .collect();
    log(format!("{device}: JTAG chain {}", describe(&list)));
    let dev = pick(&list, target)?;
    let data = std::fs::read(file).map_err(|e| ProgramError::File(format!("{}: {e}", file.display())))?;
    let (part, payload) = open_nexys_fabric::bit_payload(&data)
        .map_err(|e| ProgramError::File(format!("{}: {e}", file.display())))?;
    if target == Target::Fpga || list.iter().any(|d| d.is_fpga()) {
        let fpga = list.iter().find(|d| d.is_fpga()).map(|d| d.name.as_str()).unwrap_or("");
        let part = part.to_ascii_lowercase();
        let bare = |s: &str| s.trim_start_matches("xc").to_string();
        if !part.is_empty() && !fpga.is_empty() && !bare(&part).starts_with(&bare(fpga)) {
            return Err(ProgramError::File(format!(
                "{} is for {part}, but the board has a {fpga}; build for the right board (--board)",
                file.display()
            )));
        }
    }
    log(format!("Programming {} (chain position {}) with {}", dev.name, dev.index, file.display()));
    match target {
        Target::Fpga => adept::load_fpga(&mut chain, dev.index, payload, cancel, log).map_err(fail)?,
        Target::Flash => adept::program_flash(&mut chain, dev.index, payload, cancel, log).map_err(fail)?,
    }
    let mut booted = None;
    match target {
        Target::Fpga => log("FPGA configured (DONE is high)".into()),
        Target::Flash => {
            log("Platform Flash written and verified".into());
            if let Some(fpga) = list.iter().find(|d| d.is_fpga()) {
                let ok = adept::wait_fpga_done(&mut chain, fpga.index, std::time::Duration::from_secs(3))
                    .unwrap_or(false);
                booted = Some(ok);
                if ok {
                    log("The FPGA booted from the Platform Flash".into());
                }
            }
        }
    }
    Ok(ProgramReport { tool, device: dev, file: file.to_path_buf(), booted })
}

/// openFPGALoader's message when there is no device with the ID it was asked for.
const OFL_NOT_OPENED: &str = "failed to open Digilent Adept USB device";

/// That message always says `1443:0007`, whatever ID was tried: put the right one.
fn name_tried_id(line: &str, pid: u16) -> String {
    line.replace(
        &format!("{OFL_NOT_OPENED} (1443:0007)"),
        &format!("{OFL_NOT_OPENED} ({DIGILENT_VID:04x}:{pid:04x})"),
    )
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
        // openFPGALoader's driver speaks the protocol of newer Digilent firmware (1443:0007):
        // the Nexys 2's (1443:0005) does not answer it and stops responding on USB until
        // the board is switched off. The built-in programmer handles that board.
        let plugged = usb_digilent_pids();
        if plugged == [NEXYS2_PID] {
            return Err(ProgramError::NoBoard(
                "openFPGALoader cannot program the Nexys 2's USB port (1443:0005). Use the built-in programmer (the default, or --tool usb)".into(),
            ));
        }
        let pids = if plugged.is_empty() { DIGILENT_PIDS.to_vec() } else { plugged };
        pids.into_iter().filter(|&p| p != NEXYS2_PID).map(Some).collect()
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
        let named = |l: &str| pid.map_or(l.to_string(), |p| name_tried_id(l, p));
        let (_, _, lines) = run(cmd, cancel, tool, &mut |l| log(named(&l)))?;
        chain = parse_ofl_detect(&lines);
        if !chain.is_empty() {
            used_pid = *pid;
            break;
        }
        last = named(&last_meaningful(&lines));
    }
    if chain.is_empty() {
        // Nothing there under any of the IDs: name them all, not just the last one.
        if pids.len() > 1 && last.contains(OFL_NOT_OPENED) {
            let ids: Vec<_> = pids.iter().flatten().map(|p| format!("{DIGILENT_VID:04x}:{p:04x}")).collect();
            last = format!("openFPGALoader could not open a Digilent USB device ({})", ids.join(", "));
        }
        let hint = if cfg!(target_os = "linux") {
            " Is the board plugged in and switched on? On Linux the USB device also needs permissions (see docs/PROGRAMMING.md for the udev rule)."
        } else if cfg!(windows) && !usb_digilent_pids().is_empty() {
            " The board is connected, but openFPGALoader cannot open it: it is probably bound to Digilent's Adept driver (ISE installs it), not WinUSB. Use --tool adept (the Digilent runtime that ISE installs), or switch the device to WinUSB with Zadig (see docs/PROGRAMMING.md)."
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
    Ok(ProgramReport { tool, device: dev, file: file.to_path_buf(), booted: None })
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
    Ok(ProgramReport { tool, device: dev, file: send, booted: None })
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
        assert!(msg.starts_with("Digilent Adept runtime (djtg) not found."), "{msg}");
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
    fn names_the_usb_id_that_was_tried() {
        let l = "JTAG init failed with: DigilentAdept: failed to open Digilent Adept USB device (1443:0007)";
        assert!(name_tried_id(l, 1).ends_with("(1443:0001)"));
        assert_eq!(name_tried_id(l, 7), l);
        assert_eq!(name_tried_id("Cable PID overridden", 1), "Cable PID overridden");
    }

    #[test]
    fn missing_device_is_explained() {
        let chain = vec![ChainDevice { index: 0, idcode: None, name: "xc3s500e".into() }];
        let e = pick(&chain, Target::Flash).unwrap_err().to_string();
        assert!(e.contains("XCF") && e.contains("0=xc3s500e"), "{e}");
    }
}
