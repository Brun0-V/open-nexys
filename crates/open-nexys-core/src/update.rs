//! Updates in place: the latest release on GitHub, compared with this build's version, and
//! the file of it that replaces this installation's (the AppImage, the single .exe, the
//! folder of the .zip or the CLI tarball, a bare CLI), checked against the SHA-256 GitHub
//! publishes for it.
//!
//! A running executable cannot be overwritten on Windows, but it can be renamed: each file
//! replaced is moved aside first (`<name>.old`) and the new one put in its place. What is
//! left aside is removed at the next start ([`cleanup`]).
//!
//! Set `OPEN_NEXYS_NO_UPDATE_CHECK=1` to never check (the GUI's check at startup included).

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const REPO: &str = "Brun0-V/open-nexys";
/// The suffix of what an update moved aside.
const OLD: &str = "old";

/// This build's version.
pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Whether checking is turned off by `OPEN_NEXYS_NO_UPDATE_CHECK`.
pub fn disabled() -> bool {
    std::env::var_os("OPEN_NEXYS_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty() && v != "0")
}

/// What this program was installed from, and so what replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    /// `Open_Nexys-vX.Y.Z-x86_64.AppImage`, at this path.
    AppImage(PathBuf),
    /// A single executable: `OpenNexys-vX.Y.Z.exe` (the GUI with the tools inside) or a bare
    /// CLI (`open-nexys-linux-x86_64`, `open-nexys-windows-x86_64.exe`).
    Single { exe: PathBuf, asset: SingleKind },
    /// The folder of the Windows .zip (both programs and `tools`) or of the Linux CLI
    /// tarball (the CLI and `tools`).
    Folder { dir: PathBuf, kind: FolderKind },
    /// Built from source, or installed some other way: only told about updates.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleKind {
    WindowsGui,
    WindowsCli,
    LinuxCli,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderKind {
    WindowsZip,
    LinuxCliTarball,
}

impl Install {
    /// This installation, from where the running executable is.
    pub fn detect() -> Install {
        if let Some(p) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
            if p.is_file() {
                return Install::AppImage(p);
            }
        }
        let Ok(exe) = std::env::current_exe() else { return Install::Other };
        let exe = if cfg!(windows) { exe } else { exe.canonicalize().unwrap_or(exe) };
        let Some(dir) = exe.parent() else { return Install::Other };
        let name = exe.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let tools = dir.join("tools").is_dir();
        // Release builds of the single files carry the tools inside.
        let embedded = crate::util::has_embedded_tools();
        if cfg!(windows) {
            if tools && dir.join("open-nexys.exe").is_file() && dir.join("open-nexys-gui.exe").is_file() {
                return Install::Folder { dir: dir.to_path_buf(), kind: FolderKind::WindowsZip };
            }
            if embedded && name.starts_with("opennexys") && name.ends_with(".exe") {
                return Install::Single { exe, asset: SingleKind::WindowsGui };
            }
            if embedded && name == "open-nexys-windows-x86_64.exe" {
                return Install::Single { exe, asset: SingleKind::WindowsCli };
            }
        } else if cfg!(target_os = "linux") {
            if tools && name == "open-nexys" && dir.join("README.md").is_file() {
                return Install::Folder { dir: dir.to_path_buf(), kind: FolderKind::LinuxCliTarball };
            }
            if embedded && name == "open-nexys-linux-x86_64" {
                return Install::Single { exe, asset: SingleKind::LinuxCli };
            }
        }
        Install::Other
    }

    /// The release file that replaces it (`tag`: `vX.Y.Z`).
    pub fn asset_name(&self, tag: &str) -> Option<String> {
        Some(match self {
            Install::AppImage(_) => format!("Open_Nexys-{tag}-x86_64.AppImage"),
            Install::Single { asset: SingleKind::WindowsGui, .. } => format!("OpenNexys-{tag}.exe"),
            Install::Single { asset: SingleKind::WindowsCli, .. } => "open-nexys-windows-x86_64.exe".into(),
            Install::Single { asset: SingleKind::LinuxCli, .. } => "open-nexys-linux-x86_64".into(),
            Install::Folder { kind: FolderKind::WindowsZip, .. } => {
                format!("open-nexys-{tag}-windows-x86_64.zip")
            }
            Install::Folder { kind: FolderKind::LinuxCliTarball, .. } => {
                format!("open-nexys-cli-{tag}-linux-x86_64.tar.gz")
            }
            Install::Other => return None,
        })
    }

    /// Where it is, for messages.
    pub fn describe(&self) -> String {
        match self {
            Install::AppImage(p) => format!("the AppImage {}", p.display()),
            Install::Single { exe, .. } => exe.display().to_string(),
            Install::Folder { dir, .. } => format!("the folder {}", dir.display()),
            Install::Other => "this build (not a release download)".into(),
        }
    }

    /// The executable to start after the update (the same path it was started from).
    pub fn relaunch_path(&self) -> Option<PathBuf> {
        match self {
            Install::AppImage(p) => Some(p.clone()),
            _ => std::env::current_exe().ok(),
        }
    }
}

/// A release file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Its SHA-256, hex (GitHub's `digest`), when GitHub gives one.
    pub sha256: Option<String>,
}

/// The latest release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// `vX.Y.Z`.
    pub tag: String,
    pub version: String,
    /// The release's page.
    pub page: String,
    /// Its notes (Markdown).
    pub notes: String,
    pub assets: Vec<Asset>,
}

impl Release {
    /// Whether it is newer than this build.
    pub fn is_newer(&self) -> bool {
        newer(&self.version, current())
    }

    /// The file that updates `install`, if this release has it.
    pub fn asset_for(&self, install: &Install) -> Option<&Asset> {
        let name = install.asset_name(&self.tag)?;
        self.assets.iter().find(|a| a.name == name)
    }
}

/// `a` newer than `b` (both `X.Y.Z`; a pre-release suffix counts as older than without).
pub fn newer(a: &str, b: &str) -> bool {
    fn parse(v: &str) -> (Vec<u64>, bool) {
        let v = v.trim().trim_start_matches('v');
        let (core, pre) = match v.split_once('-') {
            Some((c, _)) => (c, true),
            None => (v, false),
        };
        (core.split('.').map(|x| x.parse().unwrap_or(0)).collect(), pre)
    }
    let ((mut x, xp), (mut y, yp)) = (parse(a), parse(b));
    let n = x.len().max(y.len());
    x.resize(n, 0);
    y.resize(n, 0);
    match x.cmp(&y) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => !xp && yp,
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .user_agent(&format!("open-nexys/{}", current()))
        .build()
}

/// The latest release on GitHub (drafts and pre-releases left out).
pub fn latest() -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let body = agent()
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(20))
        .call()
        .map_err(|e| format!("checking for updates: {e}"))?
        .into_string()
        .map_err(|e| format!("checking for updates: {e}"))?;
    parse_release(&body)
}

/// A release from GitHub's JSON.
pub fn parse_release(json: &str) -> Result<Release, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("reading the release: {e}"))?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    let tag = s("tag_name");
    if tag.is_empty() {
        return Err("reading the release: no tag".into());
    }
    let assets = v
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(Asset {
                        name: x.get("name")?.as_str()?.to_string(),
                        url: x.get("browser_download_url")?.as_str()?.to_string(),
                        size: x.get("size").and_then(|s| s.as_u64()).unwrap_or(0),
                        sha256: x
                            .get("digest")
                            .and_then(|d| d.as_str())
                            .and_then(|d| d.strip_prefix("sha256:"))
                            .map(|d| d.to_lowercase()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        tag,
        page: s("html_url"),
        notes: s("body"),
        assets,
    })
}

/// Download `asset` into `dir` (a temporary name there), calling `progress(done, total)`;
/// its SHA-256 checked when GitHub gave one. The file written.
pub fn download(asset: &Asset, dir: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf, String> {
    let e = |x: &dyn std::fmt::Display| format!("downloading {}: {x}", asset.name);
    let resp = agent().get(&asset.url).call().map_err(|x| e(&x))?;
    let total = resp.header("Content-Length").and_then(|l| l.parse().ok()).unwrap_or(asset.size);
    let path = dir.join(format!(".open-nexys-update-{}-{}", std::process::id(), asset.name));
    let mut out = fs::File::create(&path).map_err(|x| e(&x))?;
    let mut r = resp.into_reader();
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut done = 0u64;
    let result = (|| {
        loop {
            let n = r.read(&mut buf).map_err(|x| e(&x))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|x| e(&x))?;
            hash.update(&buf[..n]);
            done += n as u64;
            progress(done, total);
        }
        out.flush().map_err(|x| e(&x))?;
        if asset.size != 0 && done != asset.size {
            return Err(e(&format!("got {done} bytes of {}", asset.size)));
        }
        if let Some(want) = &asset.sha256 {
            let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
            if &got != want {
                return Err(e(&"the file's SHA-256 does not match the release's"));
            }
        }
        Ok(())
    })();
    drop(out);
    match result {
        Ok(()) => Ok(path),
        Err(x) => {
            let _ = fs::remove_file(&path);
            Err(x)
        }
    }
}

/// The folder the update's files go in (the download is put there too, so the files move
/// in by renaming).
pub fn staging_dir(install: &Install) -> Option<PathBuf> {
    match install {
        Install::AppImage(p) | Install::Single { exe: p, .. } => p.parent().map(Path::to_path_buf),
        Install::Folder { dir, .. } => Some(dir.clone()),
        Install::Other => None,
    }
}

/// Download and install `release` over `install`. Takes effect at the next start.
pub fn update(
    install: &Install,
    release: &Release,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let asset = release
        .asset_for(install)
        .ok_or_else(|| format!("release {} has no file for {}", release.tag, install.describe()))?;
    let dir = staging_dir(install).ok_or("this build cannot update itself: download the new release")?;
    let file = download(asset, &dir, progress).map_err(|e| writable_hint(e, &dir))?;
    let r = apply(install, &file);
    let _ = fs::remove_file(&file);
    r.map_err(|e| writable_hint(e, &dir))
}

fn writable_hint(e: String, dir: &Path) -> String {
    if e.contains("ermission denied")
        || e.contains("Access is denied")
        || e.contains("os error 13")
        || e.contains("os error 5")
    {
        format!("{e} (no permission to write in {}: download the new release by hand)", dir.display())
    } else {
        e
    }
}

/// Put the downloaded `file` in place.
fn apply(install: &Install, file: &Path) -> Result<(), String> {
    match install {
        Install::AppImage(p) | Install::Single { exe: p, .. } => {
            make_executable(file)?;
            replace(p, file)
        }
        Install::Folder { dir, kind } => {
            let tmp = dir.join(format!(".open-nexys-update-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
            let r = (|| {
                extract(file, &tmp)?;
                // The zip has the files at its root, the tarball in `open-nexys-cli/`.
                let marker = match kind {
                    FolderKind::WindowsZip => "open-nexys-gui.exe",
                    FolderKind::LinuxCliTarball => "open-nexys",
                };
                let root = [tmp.clone(), tmp.join("open-nexys-cli")]
                    .into_iter()
                    .find(|d| d.join(marker).is_file())
                    .ok_or("the archive does not have the expected files")?;
                let entries = fs::read_dir(&root).map_err(|e| e.to_string())?;
                for en in entries.flatten() {
                    replace(&dir.join(en.file_name()), &en.path())?;
                }
                Ok(())
            })();
            let _ = fs::remove_dir_all(&tmp);
            r
        }
        Install::Other => Err("this build cannot update itself".into()),
    }
}

/// Unpack a .zip or .tar.gz with the system's `tar` (bsdtar on Windows 10 and later, which
/// reads zips too).
fn extract(archive: &Path, into: &Path) -> Result<(), String> {
    let tar = if cfg!(windows) {
        std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("tar"))
    } else {
        PathBuf::from("tar")
    };
    let out = std::process::Command::new(&tar)
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .output()
        .map_err(|e| format!("unpacking the update with {}: {e}", tar.display()))?;
    if !out.status.success() {
        return Err(format!("unpacking the update: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

fn aside(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(format!(".{OLD}"));
    PathBuf::from(s)
}

/// Put `new` at `target`, the old one moved aside (removed now if it can be, else at the
/// next start).
fn replace(target: &Path, new: &Path) -> Result<(), String> {
    let old = aside(target);
    remove_any(&old);
    let had = target.exists();
    if had {
        fs::rename(target, &old).map_err(|e| format!("moving {} aside: {e}", target.display()))?;
    }
    if let Err(e) = fs::rename(new, target) {
        if had {
            let _ = fs::rename(&old, target);
        }
        return Err(format!("putting the new {} in place: {e}", target.display()));
    }
    if had {
        remove_any(&old);
    }
    Ok(())
}

fn remove_any(p: &Path) {
    if p.is_dir() {
        let _ = fs::remove_dir_all(p);
    } else {
        let _ = fs::remove_file(p);
    }
}

#[cfg(unix)]
fn make_executable(p: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", p.display()))
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> Result<(), String> {
    Ok(())
}

/// Remove what an earlier update left aside (an executable that was running then) and
/// interrupted downloads.
pub fn cleanup() {
    let install = Install::detect();
    let Some(dir) = staging_dir(&install) else { return };
    let Ok(entries) = fs::read_dir(&dir) else { return };
    let mine = format!(".open-nexys-update-{}", std::process::id());
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(&format!(".{OLD}"))
            || (name.starts_with(".open-nexys-update-") && !name.starts_with(&mine))
        {
            // Only what an update of this installation leaves.
            let base = name.trim_end_matches(&format!(".{OLD}"));
            let ours = name.starts_with(".open-nexys-update-")
                || base == "tools"
                || base.to_lowercase().starts_with("open-nexys")
                || base.to_lowercase().starts_with("opennexys")
                || base.starts_with("Open_Nexys")
                || base == "README.md"
                || base == "LICENSE";
            if ours {
                remove_any(&e.path());
            }
        }
    }
}

/// Start `exe` again with this process's arguments (after an update).
pub fn relaunch(exe: &Path) -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    // An AppImage's own variables must not leak into the new one.
    for v in ["APPIMAGE", "APPDIR", "OWD", "ARGV0"] {
        cmd.env_remove(v);
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("starting {}: {e}", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("0.8.1", "0.8.0"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0.0", "0.99.0"));
        assert!(!newer("0.8.0", "0.8.0"));
        assert!(!newer("0.7.9", "0.8.0"));
        assert!(newer("0.8.0", "0.8.0-rc1"));
        assert!(!newer("0.8.0-rc1", "0.8.0"));
    }

    #[test]
    fn reads_a_release() {
        let json = r#"{"tag_name":"v0.9.0","html_url":"https://example/r","body":"notes",
            "assets":[{"name":"Open_Nexys-v0.9.0-x86_64.AppImage","size":3,
            "browser_download_url":"https://example/a","digest":"sha256:ABC"},
            {"name":"open-nexys-linux-x86_64","size":5,"browser_download_url":"https://example/b"}]}"#;
        let r = parse_release(json).unwrap();
        assert_eq!(r.version, "0.9.0");
        assert_eq!(r.assets.len(), 2);
        assert_eq!(r.assets[0].sha256.as_deref(), Some("abc"));
        assert!(r.assets[1].sha256.is_none());
        let app = Install::AppImage(PathBuf::from("/x/Open_Nexys-v0.8.0-x86_64.AppImage"));
        assert_eq!(r.asset_for(&app).unwrap().url, "https://example/a");
        let cli =
            Install::Single { exe: PathBuf::from("/x/open-nexys-linux-x86_64"), asset: SingleKind::LinuxCli };
        assert_eq!(r.asset_for(&cli).unwrap().size, 5);
        assert!(r.asset_for(&Install::Other).is_none());
    }

    #[test]
    fn replaces_a_folder_install() {
        // The tarball's layout, unpacked over an older one with the system's tar.
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("install");
        fs::create_dir_all(dir.join("tools/bin")).unwrap();
        fs::write(dir.join("open-nexys"), "old").unwrap();
        fs::write(dir.join("tools/bin/yosys"), "old").unwrap();
        fs::write(dir.join("tools/bin/stale"), "old").unwrap();
        fs::write(dir.join("mine.txt"), "keep").unwrap();
        let src = t.path().join("src/open-nexys-cli");
        fs::create_dir_all(src.join("tools/bin")).unwrap();
        fs::write(src.join("open-nexys"), "new").unwrap();
        fs::write(src.join("README.md"), "readme").unwrap();
        fs::write(src.join("tools/bin/yosys"), "new").unwrap();
        let archive = t.path().join("u.tar.gz");
        let ok = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(t.path().join("src"))
            .arg("open-nexys-cli")
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let install = Install::Folder { dir: dir.clone(), kind: FolderKind::LinuxCliTarball };
        apply(&install, &archive).unwrap();
        assert_eq!(fs::read_to_string(dir.join("open-nexys")).unwrap(), "new");
        assert_eq!(fs::read_to_string(dir.join("README.md")).unwrap(), "readme");
        assert_eq!(fs::read_to_string(dir.join("tools/bin/yosys")).unwrap(), "new");
        assert!(!dir.join("tools/bin/stale").exists());
        assert_eq!(fs::read_to_string(dir.join("mine.txt")).unwrap(), "keep");
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 4, "{left:?}");
    }

    #[test]
    fn replaces_a_single_file() {
        let t = tempfile::tempdir().unwrap();
        let exe = t.path().join("open-nexys-linux-x86_64");
        fs::write(&exe, "old").unwrap();
        let new = t.path().join("dl");
        fs::write(&new, "new").unwrap();
        let install = Install::Single { exe: exe.clone(), asset: SingleKind::LinuxCli };
        apply(&install, &new).unwrap();
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new");
        assert!(!aside(&exe).exists());
    }

    /// Over the network: the latest release's bare Linux CLI downloaded, checked and put
    /// over a stand-in.
    #[test]
    #[ignore]
    fn live_update_of_a_bare_cli() {
        let r = latest().unwrap();
        let t = tempfile::tempdir().unwrap();
        let exe = t.path().join("open-nexys-linux-x86_64");
        fs::write(&exe, "old").unwrap();
        let install = Install::Single { exe: exe.clone(), asset: SingleKind::LinuxCli };
        assert!(r.asset_for(&install).unwrap().sha256.is_some());
        let mut seen = 0;
        update(&install, &r, &mut |d, _| seen = d).unwrap();
        assert_eq!(fs::metadata(&exe).unwrap().len(), seen);
        let out = std::process::Command::new(&exe).arg("--version").output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains(&r.version), "{out:?}");
    }

    /// Over the network: the latest CLI tarball unpacked over a stand-in folder.
    #[test]
    #[ignore]
    fn live_update_of_the_cli_tarball() {
        let r = latest().unwrap();
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().to_path_buf();
        fs::create_dir_all(dir.join("tools")).unwrap();
        fs::write(dir.join("open-nexys"), "old").unwrap();
        let install = Install::Folder { dir: dir.clone(), kind: FolderKind::LinuxCliTarball };
        update(&install, &r, &mut |_, _| {}).unwrap();
        let out = std::process::Command::new(dir.join("open-nexys")).arg("doctor").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(dir.join("tools").read_dir().unwrap().count() > 0);
    }
}
