//! Windows: give the Nexys 2 a USB driver the built-in programmer can use, without Adept.
//!
//! On Windows a program can only talk to a USB device whose driver is WinUSB. The Nexys 2
//! shows up twice: as Digilent's firmware (1443:0005), which we need to load ours, and as
//! the usb_jtag firmware after that (16c0:06ad). Neither asks for WinUSB on its own, so
//! [`install`] binds Windows' own WinUSB driver to both, the way Device Manager's "Let me pick
//! from a list of available drivers" does: it selects the "WinUsb Device" entry of the
//! `winusb.inf` that ships with Windows 8 and later. Nothing is copied into the driver store
//! and nothing needs signing, since that INF and `winusb.sys` are Microsoft's.
//!
//! The binding belongs to the device as Windows sees it (its USB port, or its serial
//! number), so a board plugged into another port may need it again. [`remove`] undoes it:
//! the devices are uninstalled and detected again, getting whatever driver they had before
//! (none, or Digilent's).
//!
//! Installing a driver needs administrator rights. [`install_elevated`] / [`remove_elevated`]
//! start this same executable again through a UAC prompt with [`ELEVATED_ARG`]; both the
//! CLI and the GUI hand such a start to [`run_elevated_child`] first thing in `main`.

use std::path::Path;

use crate::usbjtag::{DIGILENT_ID, USBJTAG_ID};

/// The two USB IDs of a Nexys 2 (Digilent's firmware, then ours).
pub const IDS: [(u16, u16); 2] = [DIGILENT_ID, USBJTAG_ID];

/// First argument of an elevated helper start: `<exe> __open-nexys-driver install|remove <log file>`.
pub const ELEVATED_ARG: &str = "__open-nexys-driver";

/// The driver Windows has bound to a connected Nexys 2 USB device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    WinUsb,
    /// Another driver (its service name), e.g. Digilent's when Adept is installed.
    Other(String),
    /// No driver: the device shows under "Other devices" in Device Manager.
    None,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Binding {
    fn from_service(s: Option<&str>) -> Self {
        match s.map(str::trim) {
            None | Some("") => Binding::None,
            Some(s) if s.eq_ignore_ascii_case("winusb") => Binding::WinUsb,
            Some(s) => Binding::Other(s.to_string()),
        }
    }
}

/// Each connected Nexys 2 USB device and its driver. Elsewhere than Windows the driver is
/// always reported as WinUSB-equivalent (usable), since only Windows needs one.
pub fn bindings() -> Vec<((u16, u16), Binding)> {
    use nusb::MaybeFuture;
    let devs: Vec<nusb::DeviceInfo> = nusb::list_devices().wait().map(|d| d.collect()).unwrap_or_default();
    devs.iter()
        .filter_map(|d| {
            let id = (d.vendor_id(), d.product_id());
            IDS.contains(&id).then(|| (id, driver_of(d)))
        })
        .collect()
}

#[cfg(windows)]
fn driver_of(d: &nusb::DeviceInfo) -> Binding {
    Binding::from_service(d.driver())
}

#[cfg(not(windows))]
fn driver_of(_: &nusb::DeviceInfo) -> Binding {
    Binding::WinUsb
}

/// Whether a connected board cannot be opened by the built-in programmer for lack of a
/// driver (Windows only). A board bound to another driver (Digilent's) is left alone: Adept
/// drives it.
pub fn needs_install() -> bool {
    cfg!(windows) && bindings().iter().any(|(_, b)| *b == Binding::None)
}

/// Whether the built-in programmer can open a connected board: always outside Windows; on
/// Windows when one of its USB devices uses WinUSB.
pub fn usable() -> bool {
    !cfg!(windows) || bindings().iter().any(|(_, b)| *b == Binding::WinUsb)
}

/// The message for a board that has no driver yet.
pub fn needs_install_message() -> String {
    "the board has no USB driver yet. Open Nexys can bind Windows' own WinUSB driver to it (needed once per USB port, \
     asks for administrator permission): run `open-nexys driver install`, or click Program FPGA in the graphical interface"
        .into()
}

/// One line per connected device, for `doctor` and error messages.
pub fn describe() -> Vec<String> {
    bindings()
        .into_iter()
        .map(|((vid, pid), b)| {
            let what = if (vid, pid) == DIGILENT_ID {
                "Nexys 2 (Digilent firmware)"
            } else {
                "Nexys 2 (JTAG firmware)"
            };
            let drv = match b {
                Binding::WinUsb => "WinUSB".to_string(),
                Binding::Other(s) => format!("driver {s}"),
                Binding::None => "no driver".to_string(),
            };
            format!("{what} {vid:04x}:{pid:04x}: {drv}")
        })
        .collect()
}

/// Bind WinUSB to the board's USB IDs, loading the JTAG firmware in between so its ID shows
/// up too. Needs administrator rights; see [`install_elevated`].
#[cfg(windows)]
pub fn install(log: &mut dyn FnMut(String)) -> Result<(), String> {
    use std::time::{Duration, Instant};
    let bound = |id: (u16, u16)| bindings().iter().any(|(i, b)| *i == id && *b == Binding::WinUsb);
    let present = |id: (u16, u16)| bindings().iter().any(|(i, _)| *i == id);
    let wait_for = |what: &dyn Fn() -> bool, secs: u64| {
        let start = Instant::now();
        while !what() {
            if start.elapsed() > Duration::from_secs(secs) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        true
    };

    if !present(DIGILENT_ID) && !present(USBJTAG_ID) {
        return Err("no Nexys 2 on the USB bus. Plug the board in, switch it on and try again".into());
    }
    if present(DIGILENT_ID) && !bound(DIGILENT_ID) {
        log("Binding WinUSB to the board (USB ID 1443:0005)".into());
        let n = win::bind_winusb(DIGILENT_ID)?;
        log(format!("WinUSB installed on {n} device{}", if n == 1 { "" } else { "s" }));
        if !wait_for(&|| bound(DIGILENT_ID), 15) {
            return Err("WinUSB was installed, but the board does not use it yet. Unplug the board, plug it back in and try again".into());
        }
    }
    if !present(USBJTAG_ID) {
        // The JTAG firmware has its own USB ID, which needs the driver as well.
        crate::usbjtag::load_jtag_firmware(log).map_err(|e| e.to_string())?;
        if !wait_for(&|| present(USBJTAG_ID), 15) {
            return Err("the board did not come back after loading the JTAG firmware; switch it off and on and try again".into());
        }
    }
    if !bound(USBJTAG_ID) {
        log("Binding WinUSB to the board's JTAG firmware (USB ID 16c0:06ad)".into());
        win::bind_winusb(USBJTAG_ID)?;
        if !wait_for(&|| bound(USBJTAG_ID), 15) {
            return Err("WinUSB was installed for the JTAG firmware, but it is not in use yet. Switch the board off and on and try again".into());
        }
    }
    log("The board is ready for the built-in programmer".into());
    Ok(())
}

/// Uninstall the board's devices that use WinUSB, so Windows detects them again with the
/// driver they would get on their own. Needs administrator rights.
#[cfg(windows)]
pub fn remove(log: &mut dyn FnMut(String)) -> Result<(), String> {
    let mut n = 0;
    for id in IDS {
        n += win::uninstall(id)?;
    }
    win::rescan();
    log(match n {
        0 => "No Nexys 2 device was using WinUSB".to_string(),
        n => format!(
            "Removed WinUSB from {n} device{}; Windows detects the board again",
            if n == 1 { "" } else { "s" }
        ),
    });
    Ok(())
}

/// Whether this process runs with administrator rights (always true outside Windows).
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        win::is_elevated()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// [`install`] in this same executable started with administrator rights (one UAC prompt).
/// Its output lines are passed to `log`.
pub fn install_elevated(log: &mut dyn FnMut(String)) -> Result<(), String> {
    elevated("install", log)
}

/// [`remove`], with administrator rights.
pub fn remove_elevated(log: &mut dyn FnMut(String)) -> Result<(), String> {
    elevated("remove", log)
}

#[cfg(windows)]
fn elevated(action: &str, log: &mut dyn FnMut(String)) -> Result<(), String> {
    if is_elevated() {
        return match action {
            "install" => install(log),
            _ => remove(log),
        };
    }
    let dir = std::env::temp_dir().join(format!("open-nexys-driver-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let log_file = dir.join("log.txt");
    let _ = std::fs::remove_file(&log_file);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let code = win::run_as_admin(&exe, &[ELEVATED_ARG, action, &log_file.display().to_string()])?;
    let text = std::fs::read_to_string(&log_file).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    let mut last_error = None;
    for line in text.lines() {
        match line.strip_prefix("error: ") {
            Some(e) => last_error = Some(e.to_string()),
            None => log(line.to_string()),
        }
    }
    match (code, last_error) {
        (0, _) => Ok(()),
        (_, Some(e)) => Err(e),
        (c, None) => Err(format!("the driver helper failed (exit code {c})")),
    }
}

#[cfg(not(windows))]
fn elevated(_: &str, _: &mut dyn FnMut(String)) -> Result<(), String> {
    Err("only Windows needs a USB driver for the board".into())
}

/// If this process was started as the elevated driver helper (`args` without the program
/// name), do the work, write its output to the log file and return the exit code.
pub fn run_elevated_child(args: &[String]) -> Option<i32> {
    let [first, action, log_file] = args else { return None };
    if first != ELEVATED_ARG {
        return None;
    }
    Some(child(action, Path::new(log_file)))
}

#[cfg(windows)]
fn child(action: &str, log_file: &Path) -> i32 {
    use std::io::Write;
    let mut out = match std::fs::File::create(log_file) {
        Ok(f) => f,
        Err(_) => return 3,
    };
    let mut log = |l: String| {
        let _ = writeln!(out, "{l}");
    };
    let r = match action {
        "install" => install(&mut log),
        "remove" => remove(&mut log),
        a => Err(format!("unknown action {a}")),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            log(format!("error: {e}"));
            1
        }
    }
}

#[cfg(not(windows))]
fn child(_: &str, _: &Path) -> i32 {
    2
}

#[cfg(windows)]
mod win {
    //! SetupAPI / newdev calls. Error messages carry the Win32 error code.

    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_NO_MORE_ITEMS, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    fn last_error(what: &str) -> String {
        let code = unsafe { GetLastError() };
        let hint = match code {
            5 => ": access denied (needs administrator rights)",
            0xE000_0203 => ": no driver found in winusb.inf (Windows 8 or later is needed)",
            0xE000_022F => ": Windows refused the driver (blocked by policy?)",
            _ => "",
        };
        format!("{what} failed (error 0x{code:08x}){hint}")
    }

    /// A device information set of the present USB devices.
    struct DevSet(HDEVINFO);

    impl DevSet {
        fn usb() -> Result<Self, String> {
            let enumerator = wide(OsStr::new("USB"));
            let h = unsafe {
                SetupDiGetClassDevsW(
                    null(),
                    enumerator.as_ptr(),
                    null_mut(),
                    DIGCF_ALLCLASSES | DIGCF_PRESENT,
                )
            };
            if h as isize == INVALID_HANDLE_VALUE as isize {
                return Err(last_error("listing USB devices"));
            }
            Ok(DevSet(h))
        }

        /// Devices whose hardware IDs start with `USB\VID_xxxx&PID_xxxx`.
        fn matching(&self, (vid, pid): (u16, u16)) -> Vec<SP_DEVINFO_DATA> {
            let want = format!("USB\\VID_{vid:04X}&PID_{pid:04X}");
            let mut out = Vec::new();
            for i in 0.. {
                let mut dev: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
                dev.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
                if unsafe { SetupDiEnumDeviceInfo(self.0, i, &mut dev) } == 0 {
                    break;
                }
                if self.hardware_ids(&dev).iter().any(|id| id.to_ascii_uppercase().starts_with(&want)) {
                    out.push(dev);
                }
            }
            out
        }

        fn hardware_ids(&self, dev: &SP_DEVINFO_DATA) -> Vec<String> {
            let mut buf = vec![0u16; 2048];
            let mut size = 0u32;
            let ok = unsafe {
                SetupDiGetDeviceRegistryPropertyW(
                    self.0,
                    dev,
                    SPDRP_HARDWAREID,
                    null_mut(),
                    buf.as_mut_ptr() as *mut u8,
                    (buf.len() * 2) as u32,
                    &mut size,
                )
            };
            if ok == 0 {
                return Vec::new();
            }
            let n = (size as usize / 2).min(buf.len());
            String::from_utf16_lossy(&buf[..n])
                .split('\0')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        }
    }

    impl Drop for DevSet {
        fn drop(&mut self) {
            unsafe { SetupDiDestroyDeviceInfoList(self.0) };
        }
    }

    /// Install the "WinUsb Device" driver of Windows' own winusb.inf on every present device
    /// with this USB ID. Returns how many devices got it.
    pub fn bind_winusb(id: (u16, u16)) -> Result<usize, String> {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let inf = Path::new(&root).join("INF").join("winusb.inf");
        if !inf.is_file() {
            return Err(format!("{} not found: Windows 8 or later is needed", inf.display()));
        }
        let inf_w = wide(inf.as_os_str());
        if inf_w.len() > 260 {
            return Err("the Windows folder path is too long".into());
        }
        let set = DevSet::usb()?;
        let devs = set.matching(id);
        if devs.is_empty() {
            return Err(format!("no USB device {:04x}:{:04x} is connected", id.0, id.1));
        }
        let mut n = 0;
        for mut dev in devs {
            unsafe {
                // The device's own list of class drivers, from winusb.inf only. If the device
                // has a class without a WinUSB entry, fall back to the list of the whole set,
                // which has no class and so covers every class.
                let (mut drv, own) = match winusb_node(set.0, &mut dev, &inf_w) {
                    Ok(Some(d)) => (d, true),
                    _ => match winusb_node(set.0, null_mut(), &inf_w)? {
                        Some(d) => (d, false),
                        None => {
                            return Err(
                                "winusb.inf has no driver to install (Windows 8 or later is needed)".into()
                            )
                        }
                    },
                };
                // As administrator this also moves the device into the driver's class
                // ("Universal Serial Bus devices").
                if own && SetupDiSetSelectedDriverW(set.0, &mut dev, &mut drv) == 0 {
                    SetupDiDestroyDriverInfoList(set.0, &dev, SPDIT_CLASSDRIVER);
                    return Err(last_error("selecting the WinUSB driver"));
                }
                let mut reboot = 0;
                let ok = DiInstallDevice(null_mut(), set.0, &dev, &drv, 0, &mut reboot);
                let err = (ok == 0).then(|| last_error("installing WinUSB on the board"));
                SetupDiDestroyDriverInfoList(set.0, &dev, SPDIT_CLASSDRIVER);
                SetupDiDestroyDriverInfoList(set.0, null(), SPDIT_CLASSDRIVER);
                if let Some(e) = err {
                    return Err(e);
                }
            }
            n += 1;
        }
        Ok(n)
    }

    /// The "WinUsb Device" entry of winusb.inf in the class driver list of `dev` (or of the
    /// whole set when `dev` is null). `None` when the list has no such entry.
    unsafe fn winusb_node(
        set: HDEVINFO,
        dev: *mut SP_DEVINFO_DATA,
        inf_w: &[u16],
    ) -> Result<Option<SP_DRVINFO_DATA_V2_W>, String> {
        let mut p: SP_DEVINSTALL_PARAMS_W = std::mem::zeroed();
        p.cbSize = std::mem::size_of::<SP_DEVINSTALL_PARAMS_W>() as u32;
        if SetupDiGetDeviceInstallParamsW(set, dev, &mut p) == 0 {
            return Err(last_error("reading the device's install settings"));
        }
        // Search winusb.inf only, including entries hidden from Device Manager's list.
        p.Flags |= DI_ENUMSINGLEINF;
        p.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
        p.DriverPath = [0; 260];
        p.DriverPath[..inf_w.len()].copy_from_slice(inf_w);
        if SetupDiSetDeviceInstallParamsW(set, dev, &p) == 0 {
            return Err(last_error("pointing the driver search at winusb.inf"));
        }
        if SetupDiBuildDriverInfoList(set, dev, SPDIT_CLASSDRIVER) == 0 {
            return Err(last_error("reading winusb.inf"));
        }
        let mut chosen: Option<SP_DRVINFO_DATA_V2_W> = None;
        for j in 0.. {
            let mut drv: SP_DRVINFO_DATA_V2_W = std::mem::zeroed();
            drv.cbSize = std::mem::size_of::<SP_DRVINFO_DATA_V2_W>() as u32;
            if SetupDiEnumDriverInfoW(set, dev, SPDIT_CLASSDRIVER, j, &mut drv) == 0 {
                if GetLastError() != ERROR_NO_MORE_ITEMS {
                    return Err(last_error("listing the drivers in winusb.inf"));
                }
                break;
            }
            let desc = String::from_utf16_lossy(&drv.Description).to_ascii_lowercase();
            if desc.contains("winusb") {
                return Ok(Some(drv));
            }
            chosen.get_or_insert(drv);
        }
        Ok(chosen)
    }

    /// Uninstall the present devices with this USB ID that use WinUSB. Returns how many.
    pub fn uninstall(id: (u16, u16)) -> Result<usize, String> {
        let set = DevSet::usb()?;
        let mut n = 0;
        for dev in set.matching(id) {
            let mut buf = vec![0u16; 256];
            let mut size = 0u32;
            let ok = unsafe {
                SetupDiGetDeviceRegistryPropertyW(
                    set.0,
                    &dev,
                    SPDRP_SERVICE,
                    null_mut(),
                    buf.as_mut_ptr() as *mut u8,
                    (buf.len() * 2) as u32,
                    &mut size,
                )
            };
            let service = if ok == 0 {
                String::new()
            } else {
                String::from_utf16_lossy(&buf[..(size as usize / 2).min(buf.len())])
            };
            if !service.trim_end_matches('\0').eq_ignore_ascii_case("winusb") {
                continue;
            }
            let mut reboot = 0;
            if unsafe { DiUninstallDevice(null_mut(), set.0, &dev, 0, &mut reboot) } == 0 {
                return Err(last_error("uninstalling the board's USB device"));
            }
            n += 1;
        }
        Ok(n)
    }

    /// Ask Windows to look for new hardware (the uninstalled devices come back).
    pub fn rescan() {
        unsafe {
            let mut root = 0u32;
            if CM_Locate_DevNodeW(&mut root, null(), CM_LOCATE_DEVNODE_NORMAL) == CR_SUCCESS {
                CM_Reenumerate_DevNode(root, 0);
            }
        }
    }

    pub fn is_elevated() -> bool {
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut e as *mut _ as *mut _,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            );
            CloseHandle(token);
            ok != 0 && e.TokenIsElevated != 0
        }
    }

    /// Start `exe args` with the "runas" verb (a UAC prompt), wait for it, return its exit code.
    pub fn run_as_admin(exe: &Path, args: &[&str]) -> Result<i32, String> {
        let quote = |a: &str| format!("\"{}\"", a.replace('"', "\\\""));
        let params = args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");
        let verb = wide(OsStr::new("runas"));
        let file = wide(exe.as_os_str());
        let params = wide(OsStr::new(&params));
        unsafe {
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = params.as_ptr();
            info.nShow = SW_HIDE;
            if ShellExecuteExW(&mut info) == 0 {
                return Err(match GetLastError() {
                    1223 => "administrator permission was not granted".to_string(),
                    _ => last_error("starting the driver helper as administrator"),
                });
            }
            if info.hProcess.is_null() {
                return Err("the driver helper did not start".into());
            }
            let w = WaitForSingleObject(info.hProcess, INFINITE);
            let mut code = 1u32;
            if w == WAIT_OBJECT_0 {
                GetExitCodeProcess(info.hProcess, &mut code);
            }
            CloseHandle(info.hProcess);
            Ok(code as i32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bindings_from_service_names() {
        assert_eq!(Binding::from_service(Some("WinUSB")), Binding::WinUsb);
        assert_eq!(Binding::from_service(Some("")), Binding::None);
        assert_eq!(Binding::from_service(None), Binding::None);
        assert_eq!(Binding::from_service(Some("DigiUSB")), Binding::Other("DigiUSB".into()));
    }

    #[test]
    fn elevated_child_args() {
        assert_eq!(run_elevated_child(&["build".into()]), None);
        assert_eq!(run_elevated_child(&["build".into(), "a".into(), "b".into()]), None);
        // Recognised; on non-Windows it does nothing and reports that.
        #[cfg(not(windows))]
        assert_eq!(run_elevated_child(&[ELEVATED_ARG.into(), "install".into(), "x".into()]), Some(2));
    }
}
