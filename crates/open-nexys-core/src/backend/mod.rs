//! Build backends: the part of the flow that turns a checked design into a bitstream.
//!
//! * [`open`] is the fully open-source flow (the default): GHDL + Yosys for synthesis,
//!   Open Nexys' own place & route and bitstream writer.
//! * [`ise`] drives the free Xilinx ISE 14.7 WebPACK command-line tools.

pub mod ise;
pub mod open;
mod synth_cache;

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::diagnostics::Diagnostic;
use crate::project::Project;
use crate::runner::CancelToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    Ise,
    #[default]
    Open,
}

impl BackendKind {
    pub const ALL: [BackendKind; 2] = [BackendKind::Open, BackendKind::Ise];

    pub fn label(self) -> &'static str {
        match self {
            BackendKind::Ise => "Xilinx ISE 14.7",
            BackendKind::Open => "Open source",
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
    StageStarted {
        name: &'static str,
        index: usize,
        total: usize,
    },
    Output {
        line: String,
        kind: LineKind,
    },
    StageFinished {
        name: &'static str,
        ok: bool,
    },
    Info(String),
    /// Something the user should see even in quiet mode, such as a tool being restarted
    /// after it hung.
    Notice(String),
}

/// Joins messages that a tool wraps over several lines back into one line.
///
/// ISE breaks long `ERROR:`/`WARNING:` messages and indents the continuation lines by three
/// spaces. Keeping only the first line cuts the message mid-sentence in summaries, `--json`
/// output and editor problem lists, so the continuation lines are appended to it.
#[derive(Debug, Default)]
pub(crate) struct LineJoiner {
    pending: Option<String>,
}

impl LineJoiner {
    pub(crate) fn push(&mut self, line: String, out: &mut dyn FnMut(String)) {
        if let Some(pending) = &mut self.pending {
            if line.starts_with("   ") && !line.trim().is_empty() {
                pending.push(' ');
                pending.push_str(line.trim());
                return;
            }
            if let Some(p) = self.pending.take() {
                out(p);
            }
        }
        let t = line.trim_start();
        if t.starts_with("ERROR:") || t.starts_with("WARNING:") {
            self.pending = Some(line);
        } else {
            out(line);
        }
    }

    pub(crate) fn finish(&mut self, out: &mut dyn FnMut(String)) {
        if let Some(p) = self.pending.take() {
            out(p);
        }
    }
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
    /// Placement and routing for the layout view (`<top>.layout.json`, open flow only).
    pub layout: Option<PathBuf>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_wrapped_ise_messages() {
        let input = [
            "Running map...",
            "ERROR:MapLib:30 - LOC constraint K17:PULLDOWN on sw<3> is invalid: Ranges not",
            "   supported for this type of site. To bypass this error set the environment",
            "   variable 'XIL_MAP_LOCWARN'.",
            "Mapping completed.",
            "WARNING:Pack:249 - The following adjacent carry multiplexers",
        ];
        let mut out = Vec::new();
        let mut j = LineJoiner::default();
        for l in input {
            j.push(l.to_string(), &mut |l| out.push(l));
        }
        j.finish(&mut |l| out.push(l));
        assert_eq!(out.len(), 4, "{out:?}");
        assert_eq!(
            out[1],
            "ERROR:MapLib:30 - LOC constraint K17:PULLDOWN on sw<3> is invalid: Ranges not supported for this type of site. To bypass this error set the environment variable 'XIL_MAP_LOCWARN'."
        );
        assert_eq!(out[2], "Mapping completed.");
        assert!(out[3].starts_with("WARNING:Pack:249"));
    }
}
