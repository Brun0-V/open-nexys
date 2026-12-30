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
/// inside the executable, unpacked on first use. `None` when there are none.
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

/// Whether this executable carries the tools inside (the release's single files).
pub fn has_embedded_tools() -> bool {
    embedded::archive().is_some()
}

/// The tools inside the executable: `packaging/append-tools.sh` puts a `.tar.zst` of the
/// bundle after the program, then its length (8 bytes, little endian) and [`MAGIC`].
/// Neither Windows nor Linux looks past the program itself, and one build serves both the
/// single files and the packages with a `tools` folder.
mod embedded {
    use std::fs::{self, File};
    use std::io::{Read, Seek, SeekFrom};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, OnceLock};

    pub const MAGIC: &[u8; 16] = b"open-nexys-tools";
    const FOOTER: u64 = 8 + MAGIC.len() as u64;

    /// Where the archive is in the executable. The open file keeps the archive readable even
    /// if the updater replaces the executable at that path before it is unpacked.
    #[derive(Debug, Clone)]
    pub struct Archive {
        file: Arc<File>,
        start: u64,
        len: u64,
    }

    impl PartialEq for Archive {
        fn eq(&self, other: &Self) -> bool {
            self.start == other.start && self.len == other.len
        }
    }

    impl Eq for Archive {}

    pub fn archive() -> Option<&'static Archive> {
        static ARCHIVE: OnceLock<Option<Archive>> = OnceLock::new();
        ARCHIVE.get_or_init(|| find(&std::env::current_exe().ok()?)).as_ref()
    }

    pub fn find(exe: &Path) -> Option<Archive> {
        let mut f = File::open(exe).ok()?;
        let end = f.seek(SeekFrom::End(0)).ok()?.checked_sub(FOOTER)?;
        f.seek(SeekFrom::Start(end)).ok()?;
        let (mut len, mut magic) = ([0; 8], [0; 16]);
        f.read_exact(&mut len).ok()?;
        f.read_exact(&mut magic).ok()?;
        let len = u64::from_le_bytes(len);
        (magic == *MAGIC).then_some(())?;
        let start = end.checked_sub(len)?;
        Some(Archive { file: Arc::new(f), start, len })
    }

    impl Archive {
        pub fn unpack(&self, to: &Path) -> std::io::Result<()> {
            let mut f = self.file.try_clone()?;
            f.seek(SeekFrom::Start(self.start))?;
            tar::Archive::new(zstd::Decoder::new(f.take(self.len))?).unpack(to)
        }
    }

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
        Some(base()?.join(format!("{}-{:x}", env!("CARGO_PKG_VERSION"), archive()?.len)))
    }

    const MARKER: &str = ".complete";

    pub fn pending() -> bool {
        DIR.get().is_none() && target().is_some_and(|t| !t.join(MARKER).is_file())
    }

    pub fn dir() -> Option<PathBuf> {
        DIR.get_or_init(|| match unpack(archive()?) {
            Ok(dir) => Some(dir),
            Err(e) => {
                eprintln!("open-nexys: could not unpack the bundled tools: {e}");
                None
            }
        })
        .clone()
    }

    fn unpack(archive: &Archive) -> std::io::Result<PathBuf> {
        let missing = || std::io::Error::other("no local data folder (LOCALAPPDATA / HOME unset)");
        let base = base().ok_or_else(missing)?;
        let dir = target().ok_or_else(missing)?;
        if !dir.join(MARKER).is_file() {
            // Unpack beside the target and rename, so an interrupted run leaves no half folder.
            let tmp = base.join(format!(".partial-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp)?;
            archive.unpack(&tmp)?;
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
    let is_ghdl = exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("ghdl"));
    // On Windows, GHDL garbles the letters outside ASCII of a `GHDL_PREFIX` (a user called José
    // has one in every path of the profile folder), so run it by its short name, all ASCII.
    let short = if cfg!(windows) && is_ghdl { ascii_path(exe) } else { None };
    let exe = short.as_deref().unwrap_or(exe);
    let mut cmd = std::process::Command::new(exe);
    if is_ghdl && std::env::var_os("GHDL_PREFIX").is_none() {
        if let Some(prefix) = ghdl_prefix(exe, cfg!(windows)) {
            cmd.env("GHDL_PREFIX", prefix);
        }
    }
    if cfg!(windows) {
        // Yosys does not quote its temporary files' paths, so a space in them stops it. Windows
        // itself shortens a profile's TEMP that has one; do the same for any other.
        let temp = std::env::temp_dir();
        let spaced = |p: &Path| p.to_string_lossy().contains(' ');
        if spaced(&temp) {
            if let Some(short) = short_path(&temp).filter(|p| !spaced(p)) {
                cmd.env("TMP", &short).env("TEMP", &short);
            }
        }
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

/// The `GHDL_PREFIX` to run `exe` with. GHDL finds its standard libraries (`<prefix>/lib/ghdl`)
/// from its own path, which fails for some paths (e.g. Windows `\\?\` ones); give it the prefix
/// when it is the usual one. Not on Windows for a path outside ASCII (no short name on that
/// drive): GHDL cannot read it from the variable, but does find it from its own path.
fn ghdl_prefix(exe: &Path, windows: bool) -> Option<PathBuf> {
    let prefix = exe.parent()?.parent()?.join("lib").join("ghdl");
    let there = prefix.join("std").is_dir() || prefix.join("ieee").is_dir();
    (there && !(windows && !is_ascii_path(&prefix))).then_some(prefix)
}

/// The user's Documents folder, wherever it was moved to (Windows lets it live on another
/// drive or in OneDrive). `None` when there is none.
pub fn documents_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath};
        let mut wide: *mut u16 = std::ptr::null_mut();
        // SAFETY: on success `wide` is a NUL-terminated string; it is ours to free either way.
        let dir = unsafe {
            let ok = SHGetKnownFolderPath(&FOLDERID_Documents, 0, std::ptr::null_mut(), &mut wide) >= 0;
            let dir = (ok && !wide.is_null()).then(|| {
                let len = (0..).take_while(|&i| *wide.add(i) != 0).count();
                PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(wide, len)))
            });
            CoTaskMemFree(wide.cast());
            dir
        };
        if let Some(dir) = dir.filter(|d| d.is_dir()) {
            return Some(dir);
        }
    }
    Some(home_dir()?.join("Documents")).filter(|d| d.is_dir())
}

/// The user's home folder.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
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

#[cfg(test)]
mod tests {
    use super::{embedded, ghdl_prefix};

    #[test]
    fn no_ghdl_prefix_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        for (name, on_windows) in [("Jose", true), ("José", false)] {
            let prefix = dir.path().join(name).join("lib").join("ghdl");
            let exe = dir.path().join(name).join("bin").join("ghdl");
            assert_eq!(ghdl_prefix(&exe, false), None, "no libraries there");
            std::fs::create_dir_all(prefix.join("std")).unwrap();
            assert_eq!(ghdl_prefix(&exe, false), Some(prefix.clone()));
            assert_eq!(ghdl_prefix(&exe, true), on_windows.then_some(prefix));
        }
    }

    /// What `packaging/append-tools.sh` writes, read back.
    #[test]
    fn finds_and_unpacks_appended_tools() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("program");
        std::fs::write(&exe, vec![7u8; 5000]).unwrap();
        assert_eq!(embedded::find(&exe), None, "a program without tools");

        let mut tar = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(5);
        h.set_mode(0o755);
        tar.append_data(&mut h, "bin/yosys", &b"hello"[..]).unwrap();
        let archive = zstd::encode_all(&tar.into_inner().unwrap()[..], 1).unwrap();
        let mut file = std::fs::read(&exe).unwrap();
        file.extend_from_slice(&archive);
        file.extend_from_slice(&(archive.len() as u64).to_le_bytes());
        file.extend_from_slice(embedded::MAGIC);
        std::fs::write(&exe, &file).unwrap();
        let found = embedded::find(&exe).unwrap();
        found.unpack(&dir.path().join("out")).unwrap();
        assert_eq!(std::fs::read(dir.path().join("out/bin/yosys")).unwrap(), b"hello");

        // Replacing the executable after the archive was found (as the updater can) does not
        // change what the open archive reads.
        std::fs::rename(&exe, dir.path().join("old-program")).unwrap();
        std::fs::write(&exe, b"a new program").unwrap();
        found.unpack(&dir.path().join("out-replaced")).unwrap();
        assert_eq!(std::fs::read(dir.path().join("out-replaced/bin/yosys")).unwrap(), b"hello");

        // A length longer than the file is not ours.
        let n = file.len();
        file[n - 24..n - 16].copy_from_slice(&u64::MAX.to_le_bytes());
        std::fs::write(&exe, &file).unwrap();
        assert_eq!(embedded::find(&exe), None);
    }
}
