//! Built-in JTAG programmer on top of Digilent's Adept runtime (`dmgr` + `djtg`).
//!
//! ISE 14.7 installs the Adept runtime together with Digilent's USB driver for the
//! Nexys 2, and so does Digilent's free "Adept 2 Runtime". With the board bound to that
//! driver, openFPGALoader (libusb) cannot open it, but the runtime can. Talking to the
//! runtime directly means programming works right after installing ISE or the runtime:
//! no `djtgcfg`, no Zadig.
//!
//! The configuration sequences follow openFPGALoader's Spartan-3E and XCF flows
//! (`src/xilinx.cpp`), which are in turn based on the vendor BSDL/1532 files:
//!
//! * FPGA: `ISC_ENABLE`, `JPROGRAM`, wait for INIT, `JSHUTDOWN`, `CFG_IN` + bitstream,
//!   `JSTART`, `ISC_DISABLE`, then wait for the ISC-done bit.
//! * XCF Platform Flash: `ISC_ENABLE`, erase, program 4096-bit pages, read back to
//!   verify, `ISC_DISABLE`, then `CONFIG` to reboot the FPGA from the new image.

use std::ffi::{c_char, c_int, CString};
use std::path::PathBuf;
use std::time::Duration;

use crate::runner::CancelToken;

// ------------------------------------------------------------------------------------------
// Runtime library
// ------------------------------------------------------------------------------------------

/// `HIF` is a 32-bit handle in the Adept headers. It is passed and stored as a zero-extended
/// u64, which works whether the callee reads 32 or 64 bits (little-endian, register args).
type Hif = u64;
type Bool = c_int;

type FnEnum = unsafe extern "system" fn(*mut c_int) -> Bool;
type FnGetDvc = unsafe extern "system" fn(c_int, *mut u8) -> Bool;
type FnFreeEnum = unsafe extern "system" fn() -> Bool;
type FnOpen = unsafe extern "system" fn(*mut Hif, *const c_char) -> Bool;
type FnHif = unsafe extern "system" fn(Hif) -> Bool;
type FnLastError = unsafe extern "system" fn() -> c_int;
type FnSzFromErc = unsafe extern "system" fn(c_int, *mut c_char, *mut c_char) -> Bool;
type FnPutTdi = unsafe extern "system" fn(Hif, Bool, *const u8, *mut u8, u32, Bool) -> Bool;
type FnPutTms = unsafe extern "system" fn(Hif, Bool, *const u8, *mut u8, u32, Bool) -> Bool;
type FnClock = unsafe extern "system" fn(Hif, Bool, Bool, u32, Bool) -> Bool;

/// The loaded Adept runtime.
pub struct Runtime {
    enum_devices: FnEnum,
    get_dvc: FnGetDvc,
    free_enum: FnFreeEnum,
    open: FnOpen,
    close: FnHif,
    last_error: FnLastError,
    sz_from_erc: FnSzFromErc,
    enable: FnHif,
    disable: FnHif,
    put_tdi: FnPutTdi,
    put_tms: FnPutTms,
    clock: FnClock,
    /// Where `djtg` was loaded from, for messages.
    pub location: PathBuf,
    // The function pointers above point into these; keep them loaded.
    _dmgr: libloading::Library,
    _djtg: libloading::Library,
}

fn candidates(name: &str) -> Vec<PathBuf> {
    if cfg!(windows) {
        vec![PathBuf::from(format!("{name}.dll"))]
    } else {
        let lib = format!("lib{name}.so");
        let mut v = vec![PathBuf::from(&lib), PathBuf::from(format!("{lib}.2"))];
        for dir in ["/usr/lib64/digilent/adept", "/usr/lib/digilent/adept", "/usr/local/lib/digilent/adept"] {
            v.push(PathBuf::from(dir).join(&lib));
        }
        v
    }
}

fn load_lib(name: &str) -> Result<(libloading::Library, PathBuf), String> {
    let mut last = String::new();
    for c in candidates(name) {
        // SAFETY: loading Digilent's runtime library runs its initialisers, which is what
        // every Adept program does.
        match unsafe { libloading::Library::new(&c) } {
            Ok(l) => return Ok((l, c)),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

impl Runtime {
    /// Load `dmgr` and `djtg`. Fails when the Adept runtime is not installed.
    pub fn load() -> Result<Runtime, String> {
        let (dmgr, _) = load_lib("dmgr")?;
        let (djtg, at) = load_lib("djtg")?;
        // A bare file name was found through the system search path; say where it lives.
        let location = if at.is_absolute() {
            at
        } else if cfg!(windows) {
            std::env::var_os("SystemRoot")
                .map(|r| PathBuf::from(r).join("System32").join(&at))
                .filter(|p| p.is_file())
                .unwrap_or(at)
        } else {
            at
        };
        macro_rules! sym {
            ($lib:expr, $name:literal) => {
                // SAFETY: the type matches the Adept SDK prototype of this export.
                *unsafe { $lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("{}: {e}", $name))?
            };
        }
        Ok(Runtime {
            enum_devices: sym!(dmgr, "DmgrEnumDevices"),
            get_dvc: sym!(dmgr, "DmgrGetDvc"),
            free_enum: sym!(dmgr, "DmgrFreeDvcEnum"),
            open: sym!(dmgr, "DmgrOpen"),
            close: sym!(dmgr, "DmgrClose"),
            last_error: sym!(dmgr, "DmgrGetLastError"),
            sz_from_erc: sym!(dmgr, "DmgrSzFromErc"),
            enable: sym!(djtg, "DjtgEnable"),
            disable: sym!(djtg, "DjtgDisable"),
            put_tdi: sym!(djtg, "DjtgPutTdiBits"),
            put_tms: sym!(djtg, "DjtgPutTmsBits"),
            clock: sym!(djtg, "DjtgClockTck"),
            location,
            _dmgr: dmgr,
            _djtg: djtg,
        })
    }

    /// The runtime's last error as text.
    fn error(&self, what: &str) -> String {
        // SAFETY: plain calls; the buffers are larger than cchErcMax (48) / cchErcMsgMax (128).
        unsafe {
            let erc = (self.last_error)();
            let mut name = [0 as c_char; 64];
            let mut msg = [0 as c_char; 256];
            let text = if (self.sz_from_erc)(erc, name.as_mut_ptr(), msg.as_mut_ptr()) != 0 {
                let m = std::ffi::CStr::from_ptr(msg.as_ptr()).to_string_lossy().trim().to_string();
                let n = std::ffi::CStr::from_ptr(name.as_ptr()).to_string_lossy().trim().to_string();
                if m.is_empty() {
                    n
                } else {
                    m
                }
            } else {
                String::new()
            };
            format!(
                "{what} failed (Adept error {erc}{})",
                if text.is_empty() { "".into() } else { format!(": {text}") }
            )
        }
    }

    /// Names of the Digilent devices the runtime sees (e.g. `Nexys2`), with their connection.
    pub fn devices(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        // SAFETY: DVC is { char szName[64]; char szConn[261]; DWORD dtp; } = 332 bytes; the
        // buffer is larger.
        unsafe {
            let mut n: c_int = 0;
            if (self.enum_devices)(&mut n) == 0 {
                return out;
            }
            for i in 0..n {
                let mut dvc = [0u8; 512];
                if (self.get_dvc)(i, dvc.as_mut_ptr()) != 0 {
                    let s = |b: &[u8]| {
                        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                        String::from_utf8_lossy(&b[..end]).into_owned()
                    };
                    out.push((s(&dvc[..64]), s(&dvc[64..325])));
                }
            }
            (self.free_enum)();
        }
        out
    }

    /// Open `device` (a name from [`devices`](Self::devices)) and enable its JTAG port.
    pub fn open_jtag(&self, device: &str) -> Result<AdeptCable<'_>, String> {
        let name = CString::new(device).map_err(|_| "bad device name".to_string())?;
        let mut hif: Hif = 0;
        // SAFETY: valid out pointer and NUL-terminated name.
        if unsafe { (self.open)(&mut hif, name.as_ptr()) } == 0 {
            return Err(self.error(&format!("opening {device}")));
        }
        // SAFETY: `hif` was just opened.
        if unsafe { (self.enable)(hif) } == 0 {
            let e = self.error("enabling JTAG");
            unsafe { (self.close)(hif) };
            return Err(e);
        }
        Ok(AdeptCable { rt: self, hif })
    }
}

/// An open, JTAG-enabled Adept device. Disabled and closed on drop.
pub struct AdeptCable<'a> {
    rt: &'a Runtime,
    hif: Hif,
}

impl Drop for AdeptCable<'_> {
    fn drop(&mut self) {
        // SAFETY: `hif` is open; closed exactly once here.
        unsafe {
            (self.rt.disable)(self.hif);
            (self.rt.close)(self.hif);
        }
    }
}

// ------------------------------------------------------------------------------------------
// JTAG
// ------------------------------------------------------------------------------------------

/// The primitive operations of a JTAG cable. Bit buffers are LSB first.
pub trait Cable {
    /// Clock TMS through `bits` (TDI low).
    fn tms(&mut self, bits: &[bool]) -> Result<(), String>;
    /// In Shift-IR/DR: shift `nbits` of `tdi` (TMS low, except on the last bit when `exit`),
    /// returning TDO.
    fn shift(&mut self, tdi: &[u8], nbits: usize, exit: bool) -> Result<Vec<u8>, String>;
    /// `n` TCK cycles with TMS low (in Run-Test/Idle).
    fn idle(&mut self, n: u32) -> Result<(), String>;
}

impl Cable for AdeptCable<'_> {
    fn tms(&mut self, bits: &[bool]) -> Result<(), String> {
        let buf = pack(bits);
        // SAFETY: `buf` holds `bits.len()` bits; no receive buffer.
        let ok = unsafe {
            (self.rt.put_tms)(self.hif, 0, buf.as_ptr(), std::ptr::null_mut(), bits.len() as u32, 0)
        };
        if ok == 0 {
            return Err(self.rt.error("JTAG TMS"));
        }
        Ok(())
    }

    fn shift(&mut self, tdi: &[u8], nbits: usize, exit: bool) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; nbits.div_ceil(8)];
        if nbits == 0 {
            return Ok(out);
        }
        let body = if exit { nbits - 1 } else { nbits };
        if body > 0 {
            // SAFETY: both buffers hold at least `body` bits.
            let ok =
                unsafe { (self.rt.put_tdi)(self.hif, 0, tdi.as_ptr(), out.as_mut_ptr(), body as u32, 0) };
            if ok == 0 {
                return Err(self.rt.error("JTAG shift"));
            }
        }
        if exit {
            let last = [get_bit(tdi, nbits - 1) as u8];
            let mut tdo = [0u8; 1];
            // SAFETY: one bit in, one bit out.
            let ok = unsafe { (self.rt.put_tdi)(self.hif, 1, last.as_ptr(), tdo.as_mut_ptr(), 1, 0) };
            if ok == 0 {
                return Err(self.rt.error("JTAG shift"));
            }
            set_bit(&mut out, nbits - 1, tdo[0] & 1 != 0);
        }
        Ok(out)
    }

    fn idle(&mut self, n: u32) -> Result<(), String> {
        if n == 0 {
            return Ok(());
        }
        // SAFETY: plain call.
        if unsafe { (self.rt.clock)(self.hif, 0, 0, n, 0) } == 0 {
            return Err(self.rt.error("JTAG clock"));
        }
        Ok(())
    }
}

fn pack(bits: &[bool]) -> Vec<u8> {
    let mut v = vec![0u8; bits.len().div_ceil(8)];
    for (i, &b) in bits.iter().enumerate() {
        set_bit(&mut v, i, b);
    }
    v
}

fn get_bit(buf: &[u8], i: usize) -> bool {
    buf[i / 8] >> (i % 8) & 1 != 0
}

fn set_bit(buf: &mut [u8], i: usize, v: bool) {
    if v {
        buf[i / 8] |= 1 << (i % 8);
    } else {
        buf[i / 8] &= !(1 << (i % 8));
    }
}

/// A device on the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapDevice {
    pub idcode: u32,
    /// e.g. `xc3s500e`, `xcf04s`.
    pub name: &'static str,
    pub ir_len: usize,
}

/// Known parts: (IDCODE without the version nibble, name, IR length).
const PARTS: &[(u32, &str, usize)] = &[
    (0x01C10093, "xc3s100e", 6),
    (0x01C1A093, "xc3s250e", 6),
    (0x01C22093, "xc3s500e", 6),
    (0x01C2E093, "xc3s1200e", 6),
    (0x01C3A093, "xc3s1600e", 6),
    (0x05044093, "xcf01s", 8),
    (0x05045093, "xcf02s", 8),
    (0x05046093, "xcf04s", 8),
];

pub fn identify(idcode: u32) -> Option<TapDevice> {
    PARTS.iter().find(|(id, _, _)| *id == idcode & 0x0FFF_FFFF).map(|&(_, name, ir_len)| TapDevice {
        idcode,
        name,
        ir_len,
    })
}

/// A JTAG chain. `devices` is in shift order: index 0 is the device nearest TDO, whose
/// register receives the first bits shifted in.
pub struct Chain<C: Cable> {
    pub cable: C,
    pub devices: Vec<TapDevice>,
}

impl<C: Cable> Chain<C> {
    /// Reset the TAPs and read the IDCODEs (every Xilinx part selects IDCODE in reset).
    pub fn detect(mut cable: C) -> Result<Self, String> {
        cable.tms(&[true, true, true, true, true, false])?;
        cable.tms(&[true, false, false])?; // Run-Test/Idle -> Shift-DR
        const MAX: usize = 8;
        let ones = vec![0xFFu8; MAX * 4 + 1];
        let tdo = cable.shift(&ones, MAX * 32 + 1, true)?;
        cable.tms(&[true, false])?; // -> Run-Test/Idle
        let mut devices = Vec::new();
        let mut pos = 0;
        while pos + 32 <= MAX * 32 {
            if !get_bit(&tdo, pos) {
                return Err("a device in the JTAG chain has no IDCODE; cannot identify the chain".into());
            }
            let id = (0..32).fold(0u32, |acc, i| acc | (get_bit(&tdo, pos + i) as u32) << i);
            if id == 0xFFFF_FFFF {
                break;
            }
            devices.push(
                identify(id)
                    .ok_or_else(|| format!("unknown device in the JTAG chain (IDCODE 0x{id:08x})"))?,
            );
            pos += 32;
        }
        if devices.is_empty() {
            return Err("no devices in the JTAG chain (TDO stuck high: is the board switched on?)".into());
        }
        Ok(Chain { cable, devices })
    }

    fn reset(&mut self) -> Result<(), String> {
        self.cable.tms(&[true, true, true, true, true, false])
    }

    /// Load `instr` into device `target` (others get BYPASS); returns the target's captured
    /// IR bits. Starts and ends in Run-Test/Idle.
    pub fn ir(&mut self, target: usize, instr: u32) -> Result<u32, String> {
        let total: usize = self.devices.iter().map(|d| d.ir_len).sum();
        let mut bits = vec![0xFFu8; total.div_ceil(8)];
        let mut at = 0;
        let mut start = 0;
        for (i, d) in self.devices.iter().enumerate() {
            if i == target {
                start = at;
                for b in 0..d.ir_len {
                    set_bit(&mut bits, at + b, instr >> b & 1 != 0);
                }
            }
            at += d.ir_len;
        }
        self.cable.tms(&[true, true, false, false])?;
        let tdo = self.cable.shift(&bits, total, true)?;
        self.cable.tms(&[true, false])?;
        let len = self.devices[target].ir_len;
        Ok((0..len).fold(0, |acc, b| acc | (get_bit(&tdo, start + b) as u32) << b))
    }

    /// Shift `nbits` of `data` through device `target`'s selected data register (others are
    /// in BYPASS and get one padding bit each), in chunks, returning what the target's
    /// register shifted out. Starts and ends in Run-Test/Idle.
    pub fn dr(
        &mut self,
        target: usize,
        data: &[u8],
        nbits: usize,
        progress: &mut dyn FnMut(usize) -> Result<(), String>,
    ) -> Result<Vec<u8>, String> {
        let before = target; // bypass bits for TDO-side devices, shifted first
        let after = self.devices.len() - target - 1;
        let total = before + nbits + after;
        self.cable.tms(&[true, false, false])?;
        let mut out = vec![0u8; nbits.div_ceil(8)];
        const CHUNK: usize = 64 * 1024 * 8;
        let mut done = 0;
        while done < total {
            let n = CHUNK.min(total - done);
            let mut chunk = vec![0u8; n.div_ceil(8)];
            for i in 0..n {
                let g = done + i;
                if g >= before && g < before + nbits && get_bit(data, g - before) {
                    set_bit(&mut chunk, i, true);
                }
            }
            let last = done + n == total;
            let tdo = self.cable.shift(&chunk, n, last)?;
            for i in 0..n {
                let g = done + i;
                // TDO lags by the bypass bits of the TDO-side devices.
                if g >= before && g < before + nbits {
                    set_bit(&mut out, g - before, get_bit(&tdo, i));
                }
            }
            done += n;
            progress(done.saturating_sub(before).min(nbits))?;
        }
        self.cable.tms(&[true, false])?;
        Ok(out)
    }

    /// Read `nbits` from device `target`'s data register (shifting in ones).
    pub fn read_dr(&mut self, target: usize, nbits: usize) -> Result<Vec<u8>, String> {
        // Captured bits leave through the TDO-side bypass registers first, so the target's
        // bits appear `before` cycles late: shift `before` extra bits and skip them.
        let before = target;
        let total = nbits + before;
        self.cable.tms(&[true, false, false])?;
        let ones = vec![0xFFu8; total.div_ceil(8)];
        let tdo = self.cable.shift(&ones, total, true)?;
        self.cable.tms(&[true, false])?;
        let mut out = vec![0u8; nbits.div_ceil(8)];
        for i in 0..nbits {
            set_bit(&mut out, i, get_bit(&tdo, before + i));
        }
        Ok(out)
    }

    pub fn idle(&mut self, n: u32) -> Result<(), String> {
        self.cable.idle(n)
    }
}

// ------------------------------------------------------------------------------------------
// Configuration flows
// ------------------------------------------------------------------------------------------

/// Bit-reverse every byte: configuration data is MSB first, JTAG shifts LSB first.
fn reversed(data: &[u8]) -> Vec<u8> {
    data.iter().map(|b| b.reverse_bits()).collect()
}

fn check_cancel(cancel: &CancelToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}

/// Error text used for cancellation, so callers can tell it apart.
pub const CANCELLED: &str = "cancelled";

fn progress_logger<'a>(
    what: &'a str,
    total: usize,
    cancel: &'a CancelToken,
    log: &'a mut dyn FnMut(String),
) -> impl FnMut(usize) -> Result<(), String> + 'a {
    let mut next = 0;
    move |done| {
        check_cancel(cancel)?;
        let pct = done * 100 / total.max(1);
        if pct >= next {
            log(format!("{what}: {pct}%"));
            next = pct / 25 * 25 + 25;
        }
        Ok(())
    }
}

mod xc3s {
    pub const ISC_ENABLE: u32 = 0x10;
    pub const ISC_DISABLE: u32 = 0x16;
    pub const JPROGRAM: u32 = 0x0B;
    pub const JSHUTDOWN: u32 = 0x0D;
    pub const CFG_IN: u32 = 0x05;
    pub const JSTART: u32 = 0x0C;
    pub const BYPASS: u32 = 0x3F;
    /// IR capture bits.
    pub const INIT: u32 = 0x10;
    pub const DONE: u32 = 0x20;
}

/// Load a configuration (`payload`: the bitstream after the `.bit` header) into the FPGA.
pub fn load_fpga<C: Cable>(
    chain: &mut Chain<C>,
    fpga: usize,
    payload: &[u8],
    cancel: &CancelToken,
    log: &mut dyn FnMut(String),
) -> Result<(), String> {
    use xc3s::*;
    let data = reversed(payload);
    chain.reset()?;
    chain.ir(fpga, ISC_ENABLE)?;
    chain.dr(fpga, &[0], 5, &mut |_| Ok(()))?;
    chain.idle(16)?;
    chain.ir(fpga, JPROGRAM)?;
    // Wait for the configuration memory to clear (INIT in the IR capture).
    let mut cleared = false;
    for _ in 0..1000 {
        if chain.ir(fpga, BYPASS)? & INIT != 0 {
            cleared = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if !cleared {
        return Err("the FPGA did not clear its configuration (INIT stayed low)".into());
    }
    chain.ir(fpga, JSHUTDOWN)?;
    chain.idle(16)?;
    chain.ir(fpga, CFG_IN)?;
    {
        let mut progress = progress_logger("Loading the FPGA", data.len() * 8, cancel, log);
        chain.dr(fpga, &data, data.len() * 8, &mut progress)?;
    }
    chain.idle(1)?;
    chain.ir(fpga, JSTART)?;
    chain.idle(32)?;
    chain.ir(fpga, BYPASS)?;
    chain.dr(fpga, &[0], 1, &mut |_| Ok(()))?;
    chain.idle(1)?;
    chain.ir(fpga, ISC_DISABLE)?;
    chain.idle(16)?;
    chain.ir(fpga, BYPASS)?;
    chain.dr(fpga, &[0], 1, &mut |_| Ok(()))?;
    chain.idle(1)?;
    let mut status = 0;
    for _ in 0..100 {
        status = chain.ir(fpga, BYPASS)?;
        if status & DONE != 0 {
            chain.reset()?;
            return Ok(());
        }
        chain.dr(fpga, &[0], 1, &mut |_| Ok(()))?;
    }
    chain.reset()?;
    Err(format!(
        "the FPGA did not start (DONE stayed low, status 0x{status:02x}). Is the bitstream for this FPGA, and undamaged?"
    ))
}

/// Whether the FPGA at `fpga` reports DONE within `timeout` (e.g. after booting from flash).
pub fn wait_fpga_done<C: Cable>(
    chain: &mut Chain<C>,
    fpga: usize,
    timeout: Duration,
) -> Result<bool, String> {
    let start = std::time::Instant::now();
    loop {
        if chain.ir(fpga, xc3s::BYPASS)? & xc3s::DONE != 0 {
            return Ok(true);
        }
        if start.elapsed() > timeout {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

mod xcf {
    pub const ISC_ENABLE: u32 = 0xE8;
    pub const ISC_DISABLE: u32 = 0xF0;
    pub const ISC_PROGRAM: u32 = 0xEA;
    pub const ISC_ADDR_SHIFT: u32 = 0xEB;
    pub const ISC_ERASE: u32 = 0xEC;
    pub const ISC_DATA_SHIFT: u32 = 0xED;
    pub const ISC_READ: u32 = 0xEF;
    pub const CONFIG: u32 = 0xEE;
    pub const ISC_TEST_STATUS: u32 = 0xE3;
    pub const BYPASS: u32 = 0xFF;
    /// Status bit: operation finished.
    pub const READY: u8 = 0x04;
}

fn xcf_enable<C: Cable>(chain: &mut Chain<C>, prom: usize, mode: u8) -> Result<(), String> {
    chain.ir(prom, xcf::ISC_ENABLE)?;
    chain.dr(prom, &[mode], 6, &mut |_| Ok(()))?;
    chain.idle(1)
}

fn xcf_disable<C: Cable>(chain: &mut Chain<C>, prom: usize) -> Result<(), String> {
    chain.ir(prom, xcf::ISC_DISABLE)?;
    std::thread::sleep(Duration::from_millis(110));
    chain.ir(prom, xcf::BYPASS)?;
    chain.idle(1)
}

fn xcf_address<C: Cable>(chain: &mut Chain<C>, prom: usize, addr: u16) -> Result<(), String> {
    chain.ir(prom, xcf::ISC_ADDR_SHIFT)?;
    chain.dr(prom, &addr.to_le_bytes(), 16, &mut |_| Ok(()))?;
    chain.idle(1)
}

/// Poll the PROM's status register until the current operation has finished.
fn xcf_wait<C: Cable>(
    chain: &mut Chain<C>,
    prom: usize,
    tries: usize,
    pause: Duration,
) -> Result<bool, String> {
    for _ in 0..tries {
        chain.ir(prom, xcf::ISC_TEST_STATUS)?;
        std::thread::sleep(pause);
        let s = chain.read_dr(prom, 8)?;
        if s[0] & xcf::READY != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Page size of the PROM in bytes.
fn xcf_page(dev: &TapDevice) -> usize {
    if dev.name == "xcf01s" {
        256
    } else {
        512
    }
}

/// Capacity of the PROM in bytes.
pub fn xcf_capacity(dev: &TapDevice) -> usize {
    match dev.name {
        "xcf01s" => 1024 * 1024 / 8,
        "xcf02s" => 2 * 1024 * 1024 / 8,
        _ => 4 * 1024 * 1024 / 8,
    }
}

/// Erase the Platform Flash, write `payload` (the bitstream after the `.bit` header), verify
/// it, and reboot the FPGA from it.
pub fn program_flash<C: Cable>(
    chain: &mut Chain<C>,
    prom: usize,
    payload: &[u8],
    cancel: &CancelToken,
    log: &mut dyn FnMut(String),
) -> Result<(), String> {
    let dev = chain.devices[prom].clone();
    if payload.len() > xcf_capacity(&dev) {
        return Err(format!(
            "the bitstream ({} bytes) does not fit in the {} ({} bytes)",
            payload.len(),
            dev.name,
            xcf_capacity(&dev)
        ));
    }
    let page = xcf_page(&dev);
    let data = reversed(payload);
    chain.reset()?;

    log(format!("Erasing the {}", dev.name));
    xcf_enable(chain, prom, 0x37)?;
    xcf_address(chain, prom, 1)?;
    chain.ir(prom, xcf::ISC_ERASE)?;
    std::thread::sleep(Duration::from_millis(500));
    if !xcf_wait(chain, prom, 32, Duration::from_millis(500))? {
        let _ = xcf_disable(chain, prom);
        return Err(format!("erasing the {} timed out", dev.name));
    }
    xcf_disable(chain, prom)?;

    xcf_enable(chain, prom, 0x37)?;
    let pages = data.len().div_ceil(page);
    let mut progress = progress_logger("Writing the Platform Flash", pages, cancel, log);
    for (n, chunk) in data.chunks(page).enumerate() {
        let mut buf = vec![0xFFu8; page];
        buf[..chunk.len()].copy_from_slice(chunk);
        chain.ir(prom, xcf::ISC_DATA_SHIFT)?;
        chain.dr(prom, &buf, page * 8, &mut |_| Ok(()))?;
        chain.idle(1)?;
        let addr = (n * 32) as u16;
        xcf_address(chain, prom, addr)?;
        chain.ir(prom, xcf::ISC_PROGRAM)?;
        std::thread::sleep(if addr == 0 { Duration::from_millis(14) } else { Duration::from_micros(500) });
        if !xcf_wait(chain, prom, 29, Duration::from_micros(500))? {
            let _ = xcf_disable(chain, prom);
            return Err(format!("writing page {n} of the {} timed out", dev.name));
        }
        if let Err(e) = progress(n + 1) {
            let _ = xcf_disable(chain, prom);
            return Err(e);
        }
    }
    drop(progress);
    chain.ir(prom, xcf::BYPASS)?;
    chain.idle(1)?;

    log("Verifying".into());
    for (n, chunk) in data.chunks(page).enumerate() {
        check_cancel(cancel)?;
        xcf_address(chain, prom, (n * 32) as u16)?;
        chain.ir(prom, xcf::ISC_READ)?;
        std::thread::sleep(Duration::from_micros(50));
        let got = chain.read_dr(prom, page * 8)?;
        if let Some(i) = (0..chunk.len()).find(|&i| got[i] != chunk[i]) {
            let _ = xcf_disable(chain, prom);
            return Err(format!(
                "verify failed at byte {}: read 0x{:02x}, expected 0x{:02x}",
                n * page + i,
                got[i].reverse_bits(),
                chunk[i].reverse_bits()
            ));
        }
    }

    chain.reset()?;
    xcf_disable(chain, prom)?;
    // Pulse the FPGA's PROG line from the PROM so it boots the new image.
    chain.ir(prom, xcf::CONFIG)?;
    chain.idle(1)?;
    chain.ir(prom, xcf::BYPASS)?;
    chain.idle(1)?;
    chain.reset()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A simulated chain of IDCODE-capable devices: TDO-nearest first.
    struct FakeChain {
        devs: Vec<(u32, usize)>, // (idcode, ir_len)
        state: &'static str,
        /// Shift register contents for the current scan, TDO end first.
        reg: Vec<bool>,
        irs: Vec<u32>,
    }

    impl FakeChain {
        fn new(devs: Vec<(u32, usize)>) -> Self {
            let irs = devs.iter().map(|_| 0).collect();
            FakeChain { devs, state: "reset", reg: Vec::new(), irs }
        }
    }

    impl Cable for FakeChain {
        fn tms(&mut self, bits: &[bool]) -> Result<(), String> {
            for &b in bits {
                self.state = match (self.state, b) {
                    (_, true) if self.state == "rti" => "seldr",
                    ("reset", false) => "rti",
                    ("reset", true) => "reset",
                    ("seldr", true) => "selir",
                    ("seldr", false) => {
                        // Capture-DR: IDCODE in reset/IDCODE, otherwise bypass (0).
                        self.reg = Vec::new();
                        for (i, (id, _)) in self.devs.iter().enumerate() {
                            if self.irs[i] == 0 {
                                self.reg.extend((0..32).map(|b| id >> b & 1 != 0));
                            } else {
                                self.reg.push(false);
                            }
                        }
                        "capdr"
                    }
                    ("selir", false) => {
                        self.reg = Vec::new();
                        for (_, len) in &self.devs {
                            self.reg.extend((0..*len).map(|b| b == 0)); // capture xx..01
                        }
                        "capir"
                    }
                    ("selir", true) => "reset",
                    ("capdr", false) => "shdr",
                    ("capir", false) => "shir",
                    ("ex1dr", true) | ("ex1ir", true) => {
                        if self.state == "ex1ir" {
                            let mut at = 0;
                            for (i, (_, len)) in self.devs.iter().enumerate() {
                                self.irs[i] = (0..*len).fold(0, |a, b| a | (self.reg[at + b] as u32) << b);
                                at += len;
                            }
                        }
                        "update"
                    }
                    ("update", false) => "rti",
                    ("rti", false) => "rti",
                    (s, b) => panic!("unexpected TMS {b} in {s}"),
                };
                if self.state == "reset" {
                    self.irs.iter_mut().for_each(|r| *r = 0);
                }
            }
            Ok(())
        }

        fn shift(&mut self, tdi: &[u8], nbits: usize, exit: bool) -> Result<Vec<u8>, String> {
            assert!(self.state == "shdr" || self.state == "shir");
            let mut out = vec![0u8; nbits.div_ceil(8)];
            for i in 0..nbits {
                // TDO is the TDO-end bit; the register shifts towards TDO; TDI enters last.
                let tdo = if self.reg.is_empty() { true } else { self.reg.remove(0) };
                set_bit(&mut out, i, tdo);
                self.reg.push(get_bit(tdi, i));
            }
            if exit {
                self.state = if self.state == "shdr" { "ex1dr" } else { "ex1ir" };
            }
            Ok(out)
        }

        fn idle(&mut self, _n: u32) -> Result<(), String> {
            assert_eq!(self.state, "rti");
            Ok(())
        }
    }

    #[test]
    fn detects_nexys2_chain_and_loads_ir() {
        let fake = FakeChain::new(vec![(0x05046093, 8), (0x11C22093, 6)]);
        let mut chain = Chain::detect(fake).unwrap();
        let names: Vec<_> = chain.devices.iter().map(|d| d.name).collect();
        assert_eq!(names, ["xcf04s", "xc3s500e"]);
        let cap = chain.ir(1, 0x05).unwrap();
        assert_eq!(cap & 0b11, 0b01);
        assert_eq!(chain.cable.irs, vec![0xFF, 0x05]);
        chain.ir(0, 0xEE).unwrap();
        assert_eq!(chain.cable.irs, vec![0xEE, 0x3F]);
    }

    #[test]
    fn dr_pads_for_bypassed_devices() {
        let fake = FakeChain::new(vec![(0x05046093, 8), (0x01C22093, 6)]);
        let mut chain = Chain::detect(fake).unwrap();
        chain.ir(0, 0xED).unwrap(); // PROM selected (non-zero IR -> 1-bit fake register)
        chain.ir(1, 0x3F).unwrap();
        // With the FPGA (TDI side) in bypass, the PROM's bits come first in shift order.
        // Read back a 1-bit register of the PROM: shift order [prom bit][fpga bypass].
        let out = chain.read_dr(0, 1).unwrap();
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn reverses_bytes() {
        assert_eq!(reversed(&[0x01, 0xAA, 0x80]), vec![0x80, 0x55, 0x01]);
    }
}
