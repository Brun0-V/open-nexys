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
