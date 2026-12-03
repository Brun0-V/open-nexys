//! Built-in USB programmer for the Nexys 2: needs neither the Digilent Adept runtime nor
//! openFPGALoader.
//!
//! The board's USB chip is a Cypress FX2 (an 8051) running Digilent's undocumented firmware
//! (USB ID 1443:0005). The FX2 itself always accepts a new program into its RAM over USB
//! (vendor request 0xA0, handled by the chip, not the firmware), so we load the ixo.de
//! `usb_jtag` firmware ported to the Nexys 2 (GPL-2, see `firmware/README.md`). It
//! re-enumerates as 16c0:06ad and speaks the USB-Blaster byte protocol, on top of which the
//! JTAG code in [`crate::adept`] runs. Switching the board off and on restores Digilent's
//! firmware.

use std::time::{Duration, Instant};

use nusb::transfer::{Buffer, Bulk, ControlOut, ControlType, In, Out, Recipient};
use nusb::MaybeFuture;

use crate::adept::Cable;

/// Digilent's firmware on the Nexys 2's FX2.
pub const DIGILENT_ID: (u16, u16) = (0x1443, 0x0005);
/// The usb_jtag firmware once loaded.
pub const USBJTAG_ID: (u16, u16) = (0x16c0, 0x06ad);

/// usb_jtag firmware for the Nexys 2's FX2 (Intel HEX), from the ixo-usb-jtag project.
const FIRMWARE: &str = include_str!("../firmware/nexys2_usb_jtag.hex");

const TIMEOUT: Duration = Duration::from_secs(5);

// USB-Blaster bit-bang byte: pin states, plus READ to sample TDO. Bit 7 set instead starts a
// byte-shift command for the next (byte & 0x3F) bytes, TMS held at its current level.
const TCK: u8 = 0x01;
const TMS: u8 = 0x02;
const TDI: u8 = 0x10;
const OE: u8 = 0x20;
const READ: u8 = 0x40;
const SHIFT: u8 = 0x80;
const MAX_SHIFT: usize = 63;
/// OUT transfers carrying TDO reads stay at the full-speed packet size: the firmware checks
/// for room in its 256-byte reply buffer once per packet, and the kernel would otherwise send
/// 512-byte high-speed packets.
const READ_CHUNK: usize = 64;

/// What is on the USB bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// The usb_jtag firmware is already running.
    UsbJtag,
    /// A Nexys 2 with Digilent's firmware.
    Digilent,
}

fn list() -> Vec<nusb::DeviceInfo> {
    nusb::list_devices().wait().map(|it| it.collect()).unwrap_or_default()
}

fn find_id(id: (u16, u16)) -> Option<nusb::DeviceInfo> {
    list().into_iter().find(|d| (d.vendor_id(), d.product_id()) == id)
}

/// Which Nexys 2 programmer state is connected, if any.
pub fn detect() -> Option<Found> {
    let ids: Vec<(u16, u16)> = list().iter().map(|d| (d.vendor_id(), d.product_id())).collect();
    if ids.contains(&USBJTAG_ID) {
        Some(Found::UsbJtag)
    } else if ids.contains(&DIGILENT_ID) {
        Some(Found::Digilent)
    } else {
        None
    }
}

/// The udev rule that lets regular users open the board, before and after the firmware load.
pub const UDEV_RULE: &str = "SUBSYSTEM==\"usb\", ATTRS{idVendor}==\"1443\", MODE=\"0666\"\n\
                             SUBSYSTEM==\"usb\", ATTRS{idVendor}==\"16c0\", ATTRS{idProduct}==\"06ad\", MODE=\"0666\"\n";
pub const UDEV_PATH: &str = "/etc/udev/rules.d/52-digilent.rules";

/// Why the board could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// Linux: the user may not access the board, and no password prompt could be shown
    /// (no desktop password agent, no terminal). [`install_udev_rule_with_password`] fixes it.
    Permission(String),
    Other(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Permission(m) | OpenError::Other(m) => f.write_str(m),
        }
    }
}

impl From<String> for OpenError {
    fn from(m: String) -> Self {
        OpenError::Other(m)
    }
}

impl From<&str> for OpenError {
    fn from(m: &str) -> Self {
        OpenError::Other(m.into())
    }
}

/// The root shell script that installs [`UDEV_RULE`] (passed as `$1`) and applies it to
/// devices already plugged in.
fn udev_script() -> String {
    format!(
        "printf '%s' \"$1\" > {UDEV_PATH} && udevadm control --reload-rules && \
         udevadm trigger --subsystem-match=usb --action=change && udevadm settle --timeout=5"
    )
}

enum Prompt {
    Done,
    Declined,
    /// No way to ask for the password here.
    Unavailable,
    Failed(String),
}

/// Ask for the password with `pkexec` (the desktop's prompt, or the terminal's), falling back
/// to `sudo` in a terminal.
fn install_udev_rule_interactive() -> Prompt {
    use std::io::IsTerminal;
    let script = udev_script();
    // pkexec: 126 = the user dismissed the prompt; 127 = no authentication agent / not authorized.
    match std::process::Command::new("pkexec").args(["/bin/sh", "-c", &script, "sh", UDEV_RULE]).status() {
        Ok(s) if s.success() => return Prompt::Done,
        Ok(s) if s.code() == Some(126) => return Prompt::Declined,
        Ok(s) if s.code() != Some(127) => {
            return Prompt::Failed(format!("installing {UDEV_PATH} failed ({s})"))
        }
        _ => {}
    }
    if !std::io::stdin().is_terminal() {
        return Prompt::Unavailable;
    }
    match std::process::Command::new("sudo").args(["/bin/sh", "-c", &script, "sh", UDEV_RULE]).status() {
        Ok(s) if s.success() => Prompt::Done,
        Ok(_) => Prompt::Declined,
        Err(_) => Prompt::Unavailable,
    }
}

/// Install [`UDEV_RULE`] with `sudo`, given the user's password (for graphical programs that
/// ask for it themselves).
pub fn install_udev_rule_with_password(password: &str) -> Result<(), String> {
    use std::io::Write;
    let mut child = std::process::Command::new("sudo")
        .args(["-S", "-p", "", "/bin/sh", "-c", &udev_script(), "sh", UDEV_RULE])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run sudo ({e})"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "{password}");
    }
    let out = child.wait_with_output().map_err(|e| format!("sudo: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("incorrect password") || err.contains("Sorry, try again") {
            Err("wrong password".into())
        } else if err.contains("not in the sudoers") || err.contains("not allowed") {
            Err("your user may not use sudo; ask an administrator to install the USB rule".into())
        } else {
            Err(format!("installing {UDEV_PATH} failed: {}", err.trim()))
        }
    }
}

/// Open the device; on Linux, a permission error asks for the password once to install the
/// udev rule, then retries.
fn open_device(info: &nusb::DeviceInfo, log: &mut dyn FnMut(String)) -> Result<nusb::Device, OpenError> {
    let err = match info.open().wait() {
        Ok(d) => return Ok(d),
        Err(e) => e,
    };
    if !cfg!(target_os = "linux") || err.kind() != nusb::ErrorKind::PermissionDenied {
        return Err(format!("cannot open the board: {}", permission_hint(&err)).into());
    }
    log(format!(
        "Your user may not access the board over USB yet. Asking for your password to install {UDEV_PATH} (needed once)"
    ));
    match install_udev_rule_interactive() {
        Prompt::Done => {}
        Prompt::Declined => {
            return Err("cannot open the board: permission to install the USB rule was not granted".into())
        }
        Prompt::Unavailable => {
            return Err(OpenError::Permission(format!("cannot open the board: {}", permission_hint(&err))));
        }
        Prompt::Failed(m) => return Err(m.into()),
    }
    log("USB permission rule installed".into());
    reopen((info.vendor_id(), info.product_id()))
}

/// Open the device with this USB ID again, after the udev rule was just installed.
fn reopen(id: (u16, u16)) -> Result<nusb::Device, OpenError> {
    let start = Instant::now();
    loop {
        if let Some(i) = find_id(id) {
            if let Ok(d) = i.open().wait() {
                return Ok(d);
            }
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err("the USB permission rule is installed, but the board is still not accessible: unplug it and plug it back in".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn permission_hint(e: &nusb::Error) -> String {
    if cfg!(target_os = "linux") && e.kind() == nusb::ErrorKind::PermissionDenied {
        format!(
            "{e}. Allow access to the board with a udev rule (see docs/PROGRAMMING.md): put these lines in {UDEV_PATH}, \
             run `sudo udevadm control --reload-rules`, then unplug and replug the board:\n{UDEV_RULE}"
        )
    } else if cfg!(windows) {
        format!(
            "{e}. On Windows the board needs the WinUSB driver for the built-in programmer: run `open-nexys driver install` \
             (or click Program FPGA in the graphical interface, which offers it), or install Digilent's Adept 2 Runtime"
        )
    } else {
        e.to_string()
    }
}

/// Parse Intel HEX into (address, bytes) data records.
fn parse_hex(text: &str) -> Result<Vec<(u16, Vec<u8>)>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        let Some(hex) = line.strip_prefix(':') else { continue };
        let bytes = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16))
            .collect::<Result<Vec<u8>, _>>()
            .map_err(|_| format!("firmware line {}: bad hex", n + 1))?;
        if bytes.len() < 5 || bytes.len() != bytes[0] as usize + 5 {
            return Err(format!("firmware line {}: bad length", n + 1));
        }
        if bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b)) != 0 {
            return Err(format!("firmware line {}: bad checksum", n + 1));
        }
        match bytes[3] {
            0 => out.push((u16::from_be_bytes([bytes[1], bytes[2]]), bytes[4..bytes.len() - 1].to_vec())),
            1 => break,
            t => return Err(format!("firmware line {}: unsupported record type {t}", n + 1)),
        }
    }
    Ok(out)
}

/// Load the usb_jtag firmware into the FX2 of a Nexys 2 running Digilent's firmware.
fn load_firmware(info: &nusb::DeviceInfo, log: &mut dyn FnMut(String)) -> Result<(), OpenError> {
    let records = parse_hex(FIRMWARE)?;
    let dev = open_device(info, log)?;
    let intf = dev
        .claim_interface(0)
        .wait()
        .map_err(|e| format!("cannot claim the board's USB interface: {}", permission_hint(&e)))?;
    let poke = |addr: u16, data: &[u8]| {
        intf.control_out(
            ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: 0xA0,
                value: addr,
                index: 0,
                data,
            },
            TIMEOUT,
        )
        .wait()
        .map_err(|e| format!("firmware load at 0x{addr:04x}: {e}"))
    };
    poke(0xE600, &[1])?; // CPUCS: hold the 8051 in reset
    for (addr, data) in &records {
        poke(*addr, data)?;
    }
    // Releasing reset starts the new firmware, which disconnects and re-enumerates; the
    // request may not get its status stage through.
    let _ = poke(0xE600, &[0]);
    Ok(())
}

/// Load the usb_jtag firmware into a connected Nexys 2 that runs Digilent's firmware. The
/// board then comes back as [`USBJTAG_ID`] (used by the Windows driver setup, which needs
/// that ID present to bind it).
pub fn load_jtag_firmware(log: &mut dyn FnMut(String)) -> Result<(), OpenError> {
    let dig = find_id(DIGILENT_ID).ok_or("no Nexys 2 with Digilent's firmware on the USB bus")?;
    log("Loading the JTAG firmware into the board's USB chip".into());
    load_firmware(&dig, log)
}

pub struct UsbJtagCable {
    out: nusb::Endpoint<Bulk, Out>,
    inp: nusb::Endpoint<Bulk, In>,
    _intf: nusb::Interface,
}

/// Open the Nexys 2's JTAG port, loading the usb_jtag firmware first if needed.
pub fn open(log: &mut dyn FnMut(String)) -> Result<UsbJtagCable, OpenError> {
    let info = match find_id(USBJTAG_ID) {
        Some(i) => i,
        None => {
            let dig = find_id(DIGILENT_ID)
                .ok_or("no Nexys 2 on the USB bus. Is the board plugged in and switched on?")?;
            log("Loading the JTAG firmware into the board's USB chip".into());
            load_firmware(&dig, log)?;
            let start = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(200));
                if let Some(i) = find_id(USBJTAG_ID) {
                    break i;
                }
                if start.elapsed() > Duration::from_secs(10) {
                    return Err("the board did not come back after loading the JTAG firmware; switch it off and on and try again".into());
                }
            }
        }
    };
    // Right after re-enumeration the device node may not be accessible yet (udev).
    let start = Instant::now();
    let dev = loop {
        match info.open().wait() {
            Ok(d) => break d,
            Err(_) if start.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(200))
            }
            Err(_) => break open_device(&info, log)?,
        }
    };
    let intf = dev
        .claim_interface(0)
        .wait()
        .map_err(|e| format!("cannot claim the board's USB interface: {}", permission_hint(&e)))?;
    // The firmware only starts serving JTAG after this request (an FTDI reset for USB-Blaster drivers).
    intf.control_out(
        ControlOut {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request: 0,
            value: 0,
            index: 0,
            data: &[],
        },
        TIMEOUT,
    )
    .wait()
    .map_err(|e| format!("JTAG firmware start: {e}"))?;
    let out = intf.endpoint::<Bulk, Out>(0x02).map_err(|e| format!("JTAG OUT endpoint: {e}"))?;
    let inp = intf.endpoint::<Bulk, In>(0x81).map_err(|e| format!("JTAG IN endpoint: {e}"))?;
    let mut cable = UsbJtagCable { out, inp, _intf: intf };
    cable.drain();
    Ok(cable)
}

impl UsbJtagCable {
    /// Throw away replies left over from an earlier session.
    fn drain(&mut self) {
        for _ in 0..8 {
            let c = self.inp.transfer_blocking(Buffer::new(512), Duration::from_millis(50));
            if c.status.is_err() || c.actual_len <= 2 {
                break;
            }
        }
    }

    /// Send `cmds` and collect the `nread` TDO bytes they produce.
    fn xfer(&mut self, cmds: &[u8], nread: usize) -> Result<Vec<u8>, String> {
        let chunk = if nread > 0 { READ_CHUNK } else { 4096 };
        let chunks: Vec<&[u8]> = cmds.chunks(chunk).collect();
        let mut next = 0;
        let mut got = Vec::with_capacity(nread);
        let deadline = |t: Instant| Instant::now().duration_since(t) > TIMEOUT;
        let mut last_progress = Instant::now();
        // Keep a few OUT transfers in flight; the firmware NAKs them while its reply buffer is full.
        while next < chunks.len() || self.out.pending() > 0 || got.len() < nread {
            while next < chunks.len() && self.out.pending() < 8 {
                self.out.submit(Buffer::from(chunks[next].to_vec()));
                next += 1;
            }
            if got.len() < nread {
                while self.inp.pending() < 4 {
                    self.inp.submit(Buffer::new(512));
                }
                if let Some(c) = self.inp.wait_next_complete(Duration::from_millis(20)) {
                    c.status.map_err(|e| format!("JTAG read: {e}"))?;
                    // Every packet starts with two FTDI status bytes.
                    for pkt in c.buffer[..c.actual_len].chunks(64) {
                        if pkt.len() > 2 {
                            got.extend_from_slice(&pkt[2..]);
                            last_progress = Instant::now();
                        }
                    }
                }
            }
            while self.out.pending() > 0 {
                let wait = if got.len() < nread { Duration::ZERO } else { TIMEOUT };
                match self.out.wait_next_complete(wait) {
                    Some(c) => {
                        c.status.map_err(|e| format!("JTAG write: {e}"))?;
                        last_progress = Instant::now();
                    }
                    None => break,
                }
            }
            if deadline(last_progress) {
                self.out.cancel_all();
                self.inp.cancel_all();
                return Err("the board stopped responding (JTAG timeout)".into());
            }
        }
        if got.len() > nread {
            return Err(format!("JTAG: {} unexpected bytes from the board", got.len() - nread));
        }
        // Leave no IN transfer pending: an empty status packet may still complete it.
        self.inp.cancel_all();
        while self.inp.pending() > 0 {
            if let Some(c) = self.inp.wait_next_complete(Duration::from_secs(1)) {
                if c.actual_len > 2 {
                    return Err("JTAG: unexpected data from the board".into());
                }
            }
        }
        Ok(got)
    }
}

fn get_bit(buf: &[u8], i: usize) -> bool {
    buf[i / 8] >> (i % 8) & 1 != 0
}

impl Cable for UsbJtagCable {
    fn tms(&mut self, bits: &[bool]) -> Result<(), String> {
        let mut cmds = Vec::with_capacity(bits.len() * 2 + 1);
        let mut level = 0;
        for &b in bits {
            level = if b { TMS } else { 0 };
            cmds.extend_from_slice(&[OE | level, OE | level | TCK]);
        }
        cmds.push(OE | level);
        self.xfer(&cmds, 0).map(|_| ())
    }

    fn shift(&mut self, tdi: &[u8], nbits: usize, exit: bool) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; nbits.div_ceil(8)];
        if nbits == 0 {
            return Ok(out);
        }
        let body = if exit { nbits - 1 } else { nbits };
        let whole = body / 8;
        // Byte-shift needs TMS low, as it is in Shift-IR/DR.
        let mut cmds = vec![OE];
        for block in tdi[..whole].chunks(MAX_SHIFT) {
            cmds.push(SHIFT | READ | block.len() as u8);
            cmds.extend_from_slice(block);
        }
        for i in whole * 8..nbits {
            let tms = if exit && i == nbits - 1 { TMS } else { 0 };
            let d = if get_bit(tdi, i) { TDI } else { 0 };
            cmds.extend_from_slice(&[OE | tms | d | READ, OE | tms | d | TCK]);
        }
        cmds.push(OE | if exit { TMS } else { 0 });
        let tdo = self.xfer(&cmds, whole + (nbits - whole * 8))?;
        out[..whole].copy_from_slice(&tdo[..whole]);
        for (k, i) in (whole * 8..nbits).enumerate() {
            if tdo[whole + k] & 1 != 0 {
                out[i / 8] |= 1 << (i % 8);
            }
        }
        Ok(out)
    }

    fn idle(&mut self, n: u32) -> Result<(), String> {
        let n = n as usize;
        let mut cmds = vec![OE];
        let mut bytes = n / 8;
        while bytes > 0 {
            let k = bytes.min(MAX_SHIFT);
            cmds.push(SHIFT | k as u8);
            cmds.extend(std::iter::repeat_n(0u8, k));
            bytes -= k;
        }
        for _ in 0..n % 8 {
            cmds.extend_from_slice(&[OE, OE | TCK]);
        }
        cmds.push(OE);
        self.xfer(&cmds, 0).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_firmware_parses() {
        let recs = parse_hex(FIRMWARE).unwrap();
        let total: usize = recs.iter().map(|(_, d)| d.len()).sum();
        assert_eq!(total, 3558);
        // Everything lands in the FX2's internal RAM, which request 0xA0 can write.
        assert!(recs.iter().all(|(a, d)| {
            let end = *a as usize + d.len();
            end <= 0x4000 || (*a >= 0xE000 && end <= 0xE200)
        }));
    }

    #[test]
    fn rejects_bad_checksum() {
        assert!(parse_hex(":0100000001FF\n").is_err());
    }
}
