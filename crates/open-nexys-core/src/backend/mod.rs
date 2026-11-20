//! Build backends: the part of the flow that turns a checked design into a bitstream.
//!
//! * [`ise`] drives the free Xilinx ISE 14.7 WebPACK command-line tools.
//! * [`open`] is the experimental fully open-source flow (GHDL + Yosys today;
//!   place & route and bitstream generation for Spartan-3E are on the roadmap).

pub mod ise;
pub mod open;

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::diagnostics::Diagnostic;
use crate::project::Project;
use crate::runner::CancelToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    #[default]
    Ise,
    Open,
}

impl BackendKind {
    pub const ALL: [BackendKind; 2] = [BackendKind::Ise, BackendKind::Open];

    pub fn label(self) -> &'static str {
        match self {
            BackendKind::Ise => "Xilinx ISE 14.7",
            BackendKind::Open => "Open source (experimental)",
        }
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            BackendKind::Ise => "ise",
            BackendKind::Open => "open",
        })
    }
}

/// User-level tool locations that override auto-detection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolPaths {
    /// ISE installation (any of `.../14.7`, `.../ISE_DS`, `.../ISE_DS/ISE` or its `bin/<platform>`).
    pub ise: Option<PathBuf>,
    pub yosys: Option<PathBuf>,
    pub ghdl: Option<PathBuf>,
}

pub fn make_backend(kind: BackendKind, tools: &ToolPaths) -> Box<dyn Backend> {
    match kind {
        BackendKind::Ise => Box::new(ise::IseBackend::new(tools.ise.clone())),
        BackendKind::Open => Box::new(open::OpenBackend::new(tools.clone())),
    }
}

/// Everything a backend needs for one build.
#[derive(Debug, Clone)]
pub struct BuildRequest {
    pub project: Project,
    /// Resolved top-level entity.
    pub top: String,
    pub cancel: CancelToken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainStatus {
    pub ok: bool,
    /// One line, e.g. "ISE 14.7 at /opt/Xilinx/14.7/ISE_DS/ISE".
    pub summary: String,
    pub details: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Normal,
    Warning,
    Error,
}

impl LineKind {
    /// Classify a tool output line by the prefixes Xilinx and open tools use.
    pub fn classify(line: &str) -> Self {
        let t = line.trim_start();
        if t.starts_with("ERROR")
            || t.starts_with("error:")
            || t.starts_with("ERROR:")
            || t.contains(": error:")
        {
            LineKind::Error
        } else if t.starts_with("WARNING") || t.starts_with("warning:") || t.contains(": warning:") {
            LineKind::Warning
        } else {
            LineKind::Normal
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildEvent {
    StageStarted { name: &'static str, index: usize, total: usize },
    Output { line: String, kind: LineKind },
    StageFinished { name: &'static str, ok: bool },
    Info(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildSummary {
    pub warnings: usize,
    /// e.g. ("Number of occupied Slices", "340 out of 4,656 7%")
    pub utilization: Vec<(String, String)>,
    pub timing_met: Option<bool>,
    pub max_frequency: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BuildOutcome {
    pub bitstream: PathBuf,
    pub summary: BuildSummary,
}

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("the design has errors; fix them before building")]
    Precheck(Vec<Diagnostic>),
    #[error("{0}")]
    ToolchainMissing(String),
    #[error("{stage} failed{}", .code.map(|c| format!(" (exit code {c})")).unwrap_or_default())]
    StageFailed { stage: &'static str, code: Option<i32>, errors: Vec<String>, hint: Option<String> },
    #[error("build cancelled")]
    Cancelled,
    #[error("{0}")]
    NotImplemented(String),
    #[error("{context}: {source}")]
    Io { context: String, source: std::io::Error },
}

impl BuildError {
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        BuildError::Io { context: context.into(), source }
    }
}

pub trait Backend: Send {
    fn kind(&self) -> BackendKind;

    /// Look for the tools without building anything.
    fn probe(&self) -> ToolchainStatus;

    /// Run the flow. Progress and tool output are reported through `events`.
    fn build(
        &self,
        req: &BuildRequest,
        events: &mut dyn FnMut(BuildEvent),
    ) -> Result<BuildOutcome, BuildError>;
}

/// Check the project, then build it with the given backend. This is the entry point both
/// front-ends use.
pub fn check_and_build(
    project: &Project,
    tools: &ToolPaths,
    cancel: CancelToken,
    events: &mut dyn FnMut(BuildEvent),
) -> Result<BuildOutcome, BuildError> {
    let analysis = project.analyze();
    for d in &analysis.diagnostics {
        events(BuildEvent::Output {
            line: d.to_string(),
            kind: match d.severity {
                crate::Severity::Error => LineKind::Error,
                crate::Severity::Warning => LineKind::Warning,
                crate::Severity::Info => LineKind::Normal,
            },
        });
    }
    let top = match (analysis.has_errors(), analysis.top) {
        (false, Some(top)) => top,
        _ => return Err(BuildError::Precheck(analysis.diagnostics)),
    };
    let backend = make_backend(project.build.backend, tools);
    backend.build(&BuildRequest { project: project.clone(), top, cancel }, events)
}
