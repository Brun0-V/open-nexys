//! Small helpers shared by backends and front-ends.

use std::path::{Path, PathBuf};

/// Locate an executable on `PATH` (honouring `PATHEXT` on Windows).
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.BAT;.CMD".into())
            .split(';')
            .map(|s| s.to_ascii_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for ext in &exts {
            let candidate = dir.join(format!("{name}{ext}"));
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// The tools shipped with release packages (Yosys, GHDL, openFPGALoader; see
/// `packaging/tools/bundle-tools.sh`): a `tools` folder next to the executable, or the copy
/// embedded in the executable, unpacked on first use. `None` when there are none.
pub fn bundled_tools_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    // Resolve symlinks (an `open-nexys` linked into ~/.local/bin). Not on Windows: there
    // `canonicalize` returns a `\\?\` path, which GHDL cannot find its libraries from.
    let exe = if cfg!(windows) { exe } else { exe.canonicalize().unwrap_or(exe) };
    let dir = exe.parent()?.join("tools");
    if dir.is_dir() {
        return Some(dir);
    }
    embedded::dir()
}

/// Whether the executable carries embedded tools that are not unpacked yet, so the first
/// [`bundled_tools_dir`] call will take a few seconds.
pub fn embedded_tools_pending() -> bool {
    embedded::pending()
}

/// Whether this executable was built with the tools inside (the release's single files).
pub fn has_embedded_tools() -> bool {
    cfg!(embedded_tools)
}

#[cfg(embedded_tools)]
mod embedded {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    /// `tools.tar.zst`, see `build.rs`.
    static ARCHIVE: &[u8] = include_bytes!(env!("OPEN_NEXYS_TOOLS_ARCHIVE"));
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

    /// `<local data dir>/open-nexys/tools`.
    fn base() -> Option<PathBuf> {
        let data = if cfg!(windows) {
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        } else {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        };
        Some(data?.join("open-nexys").join("tools"))
    }

    /// One folder per build of the bundle, so an upgrade unpacks its own tools.
    fn target() -> Option<PathBuf> {
        Some(base()?.join(format!("{}-{:x}", env!("CARGO_PKG_VERSION"), ARCHIVE.len())))
    }

    const MARKER: &str = ".complete";

    pub fn pending() -> bool {
        DIR.get().is_none() && target().is_some_and(|t| !t.join(MARKER).is_file())
    }

    pub fn dir() -> Option<PathBuf> {
        DIR.get_or_init(|| match unpack() {
            Ok(dir) => Some(dir),
            Err(e) => {
                eprintln!("open-nexys: could not unpack the bundled tools: {e}");
                None
            }
        })
        .clone()
    }

    fn unpack() -> std::io::Result<PathBuf> {
        let missing = || std::io::Error::other("no local data folder (LOCALAPPDATA / HOME unset)");
        let base = base().ok_or_else(missing)?;
        let dir = target().ok_or_else(missing)?;
        if !dir.join(MARKER).is_file() {
            // Unpack beside the target and rename, so an interrupted run leaves no half folder.
            let tmp = base.join(format!(".partial-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp)?;
            tar::Archive::new(zstd::Decoder::new(ARCHIVE)?).unpack(&tmp)?;
            fs::write(tmp.join(MARKER), b"")?;
            if fs::rename(&tmp, &dir).is_err() {
                // Another instance got there first, or a broken leftover is in the way.
                let _ = fs::remove_dir_all(&tmp);
                if !dir.join(MARKER).is_file() {
                    return Err(std::io::Error::other(format!("cannot create {}", dir.display())));
                }
            }
        }
        // Tools unpacked by older versions.
        if let Ok(entries) = fs::read_dir(&base) {
            for e in entries.flatten() {
                if e.path() != dir && !e.file_name().to_string_lossy().starts_with(".partial-") {
                    let _ = fs::remove_dir_all(e.path());
                }
            }
        }
        Ok(dir)
    }
}

#[cfg(not(embedded_tools))]
mod embedded {
    // Only used when tools are embedded.
    use tar as _;
    use zstd as _;

    pub fn pending() -> bool {
        false
    }
    pub fn dir() -> Option<std::path::PathBuf> {
        None
    }
}

/// Locate an external tool: the bundled copy (`tools/bin` or `tools/<name>/bin`), then `PATH`.
pub fn find_tool_exe(name: &str) -> Option<PathBuf> {
    bundled_tools_dir()
        .and_then(|tools| {
            let file = exe_name(name);
            [tools.join("bin").join(&file), tools.join(name.to_ascii_lowercase()).join("bin").join(&file)]
                .into_iter()
                .find(|p| is_executable(p))
        })
        .or_else(|| find_in_path(name))
}

pub fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// A [`Command`](std::process::Command) for an external tool. On Windows, a sibling `lib`
/// folder (the OSS CAD Suite layout: `bin\yosys.exe` + `lib\*.dll`) is put on `PATH` so the
/// tool finds its DLLs even when only `bin` is on `PATH` or the tool was given by full path.
pub fn tool_command(exe: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    // GHDL finds its standard libraries (`<prefix>/lib/ghdl`) from its own path, which fails
    // for some paths (e.g. Windows `\\?\` ones); give it the prefix when it is the usual one.
    let is_ghdl = exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("ghdl"));
    if is_ghdl && std::env::var_os("GHDL_PREFIX").is_none() {
        let prefix = exe.parent().and_then(Path::parent).map(|p| p.join("lib").join("ghdl"));
        if let Some(prefix) = prefix.filter(|p| p.join("std").is_dir() || p.join("ieee").is_dir()) {
            cmd.env("GHDL_PREFIX", prefix);
        }
    }
    if cfg!(windows) {
        let lib = exe.parent().and_then(Path::parent).map(|p| p.join("lib")).filter(|l| l.is_dir());
        if let Some(lib) = lib {
            let mut dirs = vec![lib];
            if let Some(existing) = std::env::var_os("PATH") {
                dirs.extend(std::env::split_paths(&existing));
            }
            if let Ok(path) = std::env::join_paths(dirs) {
                cmd.env("PATH", path);
            }
        }
    }
    cmd
}

/// Name of an executable on the current OS (`xst` -> `xst.exe` on Windows).
pub fn exe_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Path written with forward slashes. ISE accepts these on every platform and they avoid
/// escaping trouble inside generated scripts.
pub fn slash_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    // Strip the Windows verbatim prefix produced by `canonicalize`; ISE does not understand it.
    s.strip_prefix("//?/").map(str::to_string).unwrap_or(s)
}

/// Whether every character of `path` is ASCII. ISE 14.7 cannot open files whose path is not.
pub fn is_ascii_path(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.is_ascii())
}

/// A path ISE can open: `path` itself when it is plain ASCII, otherwise (on Windows) its 8.3
/// short form, e.g. `C:\proj\t20 ñandú dir` -> `C:\proj\T20AND~1`. Returns `None` when there
/// is no ASCII form (8.3 names disabled on that volume, or not Windows). `path` must exist.
pub fn ascii_path(path: &Path) -> Option<PathBuf> {
    if is_ascii_path(path) {
        return Some(path.to_path_buf());
    }
    let short = short_path(path)?;
    // Keep the file's own name when it is ASCII: ISE wants the real extension in lower case
    // (NGDBuild rejects `MYPINS~1.UCF`) and the full name is easier to read in logs.
    let short = match path.file_name().filter(|n| n.to_str().is_some_and(|s| s.is_ascii())) {
        Some(name) => short.with_file_name(name),
        None => match short.extension().and_then(|e| e.to_str()) {
            Some(ext) => short.with_extension(ext.to_ascii_lowercase()),
            None => short,
        },
    };
    Some(short).filter(|p| is_ascii_path(p))
}

#[cfg(windows)]
fn short_path(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    #[link(name = "kernel32")]
    extern "system" {
        fn GetShortPathNameW(long: *const u16, short: *mut u16, len: u32) -> u32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: `wide` is NUL-terminated and `buf` holds `buf.len()` writable u16s.
        let n = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            return Some(PathBuf::from(OsString::from_wide(&buf[..n])));
        }
        buf.resize(n + 1, 0);
    }
}

#[cfg(not(windows))]
fn short_path(_path: &Path) -> Option<PathBuf> {
    None
}

/// Make `path` absolute relative to `base`, without touching the filesystem.
pub fn absolutize(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// Express `path` relative to `base` when it lives below it; otherwise return it unchanged.
pub fn relativize(base: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(base).map(Path::to_path_buf).unwrap_or_else(|_| path.to_path_buf())
}
