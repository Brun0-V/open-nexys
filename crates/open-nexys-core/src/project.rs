//! Project model and the `nexys.toml` project file.
//!
//! ```toml
//! [project]
//! name = "blinky"
//! top = "blinky"              # optional, detected when there is a single candidate
//! sources = ["src/blinky.vhd"]
//! constraints = "nexys2.ucf"
//!
//! [device]                    # optional, defaults to the Nexys 2 500K
//! part = "xc3s500e"
//! package = "fg320"
//! speed = "4"
//!
//! [build]                     # optional
//! backend = "open"            # (default) or "ise"
//! startup_clk = "jtag"        # or "cclk" when booting from Platform Flash
//! out_dir = "build"
//!
//! [sim]                       # optional, for `open-nexys sim`
//! top = "blinky_tb"           # detected when there is a single testbench
//! stop_time = "2ms"           # default 1ms
//! ```

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::backend::BackendKind;
use crate::check::{check_constraints, CheckOptions};
use crate::device::Device;
use crate::diagnostics::{has_errors, Diagnostic};
use crate::ucf;
use crate::util::{absolutize, relativize, slash_path};
use crate::vhdl::{self, DesignScan};

pub const PROJECT_FILE_NAME: &str = "nexys.toml";

/// Clock used by the FPGA start-up sequence after configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StartupClk {
    /// Configuring over JTAG (Digilent Adept, openFPGALoader, iMPACT boundary scan).
    #[default]
    Jtag,
    /// Booting from the on-board Platform Flash.
    Cclk,
}

impl StartupClk {
    pub fn bitgen_value(self) -> &'static str {
        match self {
            StartupClk::Jtag => "JtagClk",
            StartupClk::Cclk => "CClk",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildSettings {
    pub backend: BackendKind,
    pub startup_clk: StartupClk,
    /// Directory for intermediate files, relative to the project root.
    pub out_dir: PathBuf,
    /// Where to copy the final bitstream. Defaults to `<out_dir>/<top>.bit`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<PathBuf>,
    /// Do not fail on UCF nets that are not in the design (`ngdbuild -aul`).
    pub allow_unmatched_constraints: bool,
}

impl Default for BuildSettings {
    fn default() -> Self {
        Self {
            backend: BackendKind::default(),
            startup_clk: StartupClk::default(),
            out_dir: PathBuf::from("build"),
            output: None,
            allow_unmatched_constraints: false,
        }
    }
}

/// `[sim]`: how `open-nexys sim` runs the testbench.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SimSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_time: Option<String>,
}

impl SimSettings {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ProjectFile {
    project: ProjectSection,
    #[serde(default)]
    device: Device,
    #[serde(default)]
    build: BuildSettings,
    #[serde(default, skip_serializing_if = "SimSettings::is_empty")]
    sim: SimSettings,
}

#[derive(Debug, Serialize, Deserialize)]
struct ProjectSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top: Option<String>,
    sources: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    constraints: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("cannot read {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("invalid project file {path}: {message}")]
    Parse { path: PathBuf, message: String },
}

/// A project with every path resolved to an absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Directory that relative paths are resolved against.
    pub root: PathBuf,
    pub name: Option<String>,
    /// Explicit top-level entity; detected automatically when `None`.
    pub top: Option<String>,
    pub sources: Vec<PathBuf>,
    pub constraints: Option<PathBuf>,
    pub device: Device,
    pub build: BuildSettings,
    pub sim: SimSettings,
}

/// What [`Project::analyze`] found out about a design.
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    pub scan: DesignScan,
    /// Resolved top-level entity name.
    pub top: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
}

impl Analysis {
    pub fn has_errors(&self) -> bool {
        has_errors(&self.diagnostics)
    }
}

impl Project {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            name: None,
            top: None,
            sources: Vec::new(),
            constraints: None,
            device: Device::default(),
            build: BuildSettings::default(),
            sim: SimSettings::default(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, ProjectError> {
        let text = std::fs::read_to_string(path)
            .map_err(|source| ProjectError::Io { path: path.to_path_buf(), source })?;
        let root = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let root = if root.as_os_str().is_empty() { PathBuf::from(".") } else { root };
        let root = std::path::absolute(&root).unwrap_or(root);
        Self::from_toml(&text, &root)
            .map_err(|message| ProjectError::Parse { path: path.to_path_buf(), message })
    }

    pub fn from_toml(text: &str, root: &Path) -> Result<Self, String> {
        let file: ProjectFile = toml::from_str(text).map_err(|e| e.to_string())?;
        Ok(Self {
            root: root.to_path_buf(),
            name: file.project.name,
            top: file.project.top.filter(|t| !t.trim().is_empty()),
            sources: file.project.sources.iter().map(|p| absolutize(root, p)).collect(),
            constraints: file.project.constraints.map(|p| absolutize(root, &p)),
            device: file.device,
            build: file.build,
            sim: SimSettings {
                top: file.sim.top.filter(|t| !t.trim().is_empty()),
                stop_time: file.sim.stop_time.filter(|t| !t.trim().is_empty()),
            },
        })
    }

    pub fn to_toml(&self) -> String {
        // Always '/' so a project saved on Windows opens on Linux and vice versa.
        let rel = |p: &Path| PathBuf::from(slash_path(&relativize(&self.root, p)));
        let file = ProjectFile {
            project: ProjectSection {
                name: self.name.clone(),
                top: self.top.clone(),
                sources: self.sources.iter().map(|p| rel(p)).collect(),
                constraints: self.constraints.as_deref().map(rel),
            },
            device: self.device.clone(),
            build: self.build.clone(),
            sim: self.sim.clone(),
        };
        toml::to_string_pretty(&file).expect("project serializes")
    }

    /// Save to `path`. Paths are written relative to the file's directory, which becomes
    /// the new project root.
    pub fn save(&mut self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            self.root = std::path::absolute(dir)?;
        }
        std::fs::write(path, self.to_toml())
    }

    pub fn work_dir(&self) -> PathBuf {
        absolutize(&self.root, &self.build.out_dir)
    }

    /// Final location of the bitstream for top-level entity `top`.
    pub fn output_bit(&self, top: &str) -> PathBuf {
        match &self.build.output {
            Some(p) => absolutize(&self.root, p),
            None => self.work_dir().join(format!("{top}.bit")),
        }
    }

    /// Check that files exist, find the top-level entity and cross-check the UCF.
    pub fn analyze(&self) -> Analysis {
        let mut a = Analysis::default();
        if self.sources.is_empty() {
            a.diagnostics.push(Diagnostic::error("no HDL source files in the project"));
        }
        for src in &self.sources {
            if !src.is_file() {
                a.diagnostics.push(Diagnostic::error("source file not found").in_file(src));
            }
        }
        let existing: Vec<&PathBuf> = self.sources.iter().filter(|p| p.is_file()).collect();
        match vhdl::scan_files(&existing) {
            Ok(scan) => a.scan = scan,
            Err(e) => a.diagnostics.push(Diagnostic::error(format!("cannot read sources: {e}"))),
        }

        a.top = self.resolve_top(&a.scan, &mut a.diagnostics);

        // ISE cannot open non-ASCII paths. On Windows the build gets around that with 8.3
        // short names; only report what cannot be shortened.
        if self.build.backend == crate::BackendKind::Ise {
            let root = Some(&self.root).filter(|r| r.is_dir());
            let files = root.into_iter().chain(existing.iter().copied()).chain(self.constraints.iter());
            if let Some(msg) =
                files.filter(|p| p.exists()).find_map(|p| crate::backend::ise::non_ascii_path_problem(p))
            {
                a.diagnostics.push(Diagnostic::error(msg));
            }
        }

        match &self.constraints {
            None => a.diagnostics.push(Diagnostic::error(
                "no constraints (.ucf) file: without pin assignments the design cannot drive the board",
            )),
            Some(ucf_path) => match std::fs::read(ucf_path) {
                Err(e) => {
                    a.diagnostics.push(Diagnostic::error(format!("cannot read: {e}")).in_file(ucf_path))
                }
                Ok(bytes) => {
                    let (ucf, diags) = ucf::parse(&String::from_utf8_lossy(&bytes));
                    a.diagnostics.extend(diags.into_iter().map(|d| d.in_file(ucf_path)));
                    let top_entity = a.top.as_deref().and_then(|t| a.scan.entity(t));
                    let opts = CheckOptions { allow_unmatched: self.build.allow_unmatched_constraints };
                    a.diagnostics.extend(check_constraints(&ucf, ucf_path, top_entity, &self.device, opts));
                }
            },
        }
        a
    }

    fn resolve_top(&self, scan: &DesignScan, diags: &mut Vec<Diagnostic>) -> Option<String> {
        let any_hdl = self.sources.iter().any(|p| vhdl::is_hdl(p));
        if let Some(top) = &self.top {
            if any_hdl && scan.entity(top).is_none() && self.sources.iter().all(|p| vhdl::is_hdl(p)) {
                diags.push(Diagnostic::error(format!(
                    "top entity `{top}` not found; entities in the sources: {}",
                    list_names(scan.entities.iter().map(|e| e.name.as_str()))
                )));
                return None;
            }
            // Use the spelling from the source so tools see a consistent name.
            return Some(scan.entity(top).map(|e| e.name.clone()).unwrap_or_else(|| top.clone()));
        }
        if let Some(e) = scan.guess_top() {
            return Some(e.name.clone());
        }
        let candidates = scan.top_candidates();
        if candidates.is_empty() {
            if !self.sources.is_empty() {
                diags.push(Diagnostic::error(
                    "could not find an entity declaration; set the top entity explicitly",
                ));
            }
        } else {
            diags.push(Diagnostic::error(format!(
                "several possible top entities ({}); choose one with --top or `top = \"...\"`",
                list_names(candidates.iter().map(|e| e.name.as_str()))
            )));
        }
        None
    }
}

fn list_names<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let v: Vec<&str> = names.collect();
    if v.is_empty() {
        "none".into()
    } else {
        v.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dcm_accepted_by_both_backends() {
        let dir = tempfile::tempdir().unwrap();
        let (vhdl, _) = crate::ip::dcm("clk75", 50.0, 75.0).unwrap();
        std::fs::write(dir.path().join("clk75.vhd"), vhdl).unwrap();
        std::fs::write(
            dir.path().join("top.vhd"),
            "entity top is port(clk : in std_logic; o : out std_logic); end top;
             architecture rtl of top is begin
               u_clk : entity work.clk75 port map (clk_in => clk, rst => '0', clk_out => o);
             end rtl;",
        )
        .unwrap();
        std::fs::write(dir.path().join("top.ucf"), "NET clk LOC=B8; NET o LOC=J14;").unwrap();
        let mut p = Project::new(dir.path());
        p.sources = vec![dir.path().join("top.vhd"), dir.path().join("clk75.vhd")];
        p.constraints = Some(dir.path().join("top.ucf"));
        p.top = Some("top".into());
        let ise = p.analyze();
        assert!(!ise.diagnostics.iter().any(|d| d.message.contains("DCM")), "{:?}", ise.diagnostics);
        p.build.backend = crate::BackendKind::Open;
        let open = p.analyze();
        assert!(!open.diagnostics.iter().any(|d| d.message.contains("DCM")), "{:?}", open.diagnostics);
    }

    #[test]
    fn roundtrip_relative_paths() {
        let root = PathBuf::from(if cfg!(windows) { r"C:\work\p" } else { "/work/p" });
        let text = r#"
            [project]
            sources = ["src/top.vhd", "lib.vhd"]
            constraints = "nexys2.ucf"
            [build]
            startup_clk = "cclk"
            [sim]
            top = "top_tb"
        "#;
        let p = Project::from_toml(text, &root).unwrap();
        assert_eq!(p.sources[0], root.join("src/top.vhd"));
        assert_eq!(p.build.startup_clk, StartupClk::Cclk);
        assert_eq!(p.sim.top.as_deref(), Some("top_tb"));
        assert_eq!(p.device, Device::nexys2_500k());
        assert_eq!(p.work_dir(), root.join("build"));
        assert_eq!(p.output_bit("top"), root.join("build").join("top.bit"));
        let again = Project::from_toml(&p.to_toml(), &root).unwrap();
        assert_eq!(p, again);
        assert!(p.to_toml().contains("\"src/top.vhd\""), "{}", p.to_toml());
    }
}
