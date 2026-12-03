//! Problems found while checking a design, independent of any toolchain.

use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    pub message: String,
}

impl Diagnostic {
    pub fn new(severity: Severity, message: impl Into<String>) -> Self {
        Self { severity, file: None, line: None, message: message.into() }
    }
    pub fn error(message: impl Into<String>) -> Self {
        Self::new(Severity::Error, message)
    }
    pub fn warning(message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, message)
    }
    pub fn at(mut self, file: impl Into<PathBuf>, line: usize) -> Self {
        self.file = Some(file.into());
        self.line = Some(line);
        self
    }
    pub fn in_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.file = Some(file.into());
        self
    }
    pub fn line(mut self, line: usize) -> Self {
        self.line = Some(line);
        self
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        })
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.severity)?;
        match (&self.file, self.line) {
            (Some(file), Some(line)) => write!(f, "{}:{}: ", file.display(), line)?,
            (Some(file), None) => write!(f, "{}: ", file.display())?,
            _ => {}
        }
        f.write_str(&self.message)
    }
}

pub fn has_errors(diags: &[Diagnostic]) -> bool {
    diags.iter().any(|d| d.severity == Severity::Error)
}

/// Recognise a file/line error or warning in tool output (ISE, GHDL, Yosys, our checks).
///
/// Formats handled:
/// * ISE:   `ERROR:HDLCompiler:806 - "C:/p/top.vhd" Line 42: Syntax error near "end".`
/// * ISE constraints: `ERROR:ConstraintSystem:59 - Constraint <...> [top.ucf(12)]: NET "x" not found.`
/// * GHDL:  `top.vhd:42:5:error: msg` / `...:warning: msg`
/// * GHDL simulation: `tb.vhd:12:9:@150ns:(assertion error): msg` (error/failure, warning)
/// * Open Nexys: `error: top.ucf:12: msg`
pub fn parse_tool_line(line: &str) -> Option<Diagnostic> {
    let t = line.trim();
    let sev_of = |s: &str| {
        let s = s.to_ascii_lowercase();
        if s.starts_with("error") {
            Some(Severity::Error)
        } else if s.starts_with("warning") {
            Some(Severity::Warning)
        } else {
            None
        }
    };
    // Open Nexys' own `severity: file:line: message`.
    if let Some((sev, rest)) = t.split_once(": ") {
        if let Some(severity) = sev_of(sev).filter(|_| !sev.contains(':')) {
            if let Some((file, rest)) = rest.split_once(':') {
                if let Some((line_no, msg)) = rest.split_once(": ") {
                    if let Ok(n) = line_no.trim().parse::<usize>() {
                        return Some(Diagnostic {
                            severity,
                            file: Some(file.into()),
                            line: Some(n),
                            message: msg.to_string(),
                        });
                    }
                }
            }
        }
    }
    // ISE `SEVERITY:Tool:code - "file" Line N: message` (also `line N.`).
    if let Some(severity) = t.split(':').next().and_then(sev_of) {
        if let Some((head, rest)) = t.split_once(" - ") {
            let code = head.split_once(':').map(|x| x.1).unwrap_or("").to_string();
            if let Some(after) = rest.strip_prefix('"') {
                if let Some((file, tail)) = after.split_once('"') {
                    let tail = tail.trim_start();
                    let lower = tail.to_ascii_lowercase();
                    if let Some(num) = lower.strip_prefix("line ") {
                        let digits: String = num.chars().take_while(|c| c.is_ascii_digit()).collect();
                        if let Ok(n) = digits.parse::<usize>() {
                            let msg =
                                tail[5 + digits.len()..].trim_start_matches([':', '.', ' ']).to_string();
                            return Some(Diagnostic {
                                severity,
                                file: Some(file.into()),
                                line: Some(n),
                                message: format!("{msg} [{code}]"),
                            });
                        }
                    }
                }
            }
            // `[file.ucf(12)]` anywhere in the message (constraint errors).
            if let Some(open) = rest.find('[') {
                if let Some(close) = rest[open..].find(")]") {
                    let inner = &rest[open + 1..open + close];
                    if let Some((file, n)) = inner.rsplit_once('(') {
                        if let Ok(n) = n.parse::<usize>() {
                            let msg = rest[open + close + 2..].trim_start_matches([':', ' ']).to_string();
                            return Some(Diagnostic {
                                severity,
                                file: Some(file.into()),
                                line: Some(n),
                                message: format!("{msg} [{code}]"),
                            });
                        }
                    }
                }
            }
        }
    }
    // GHDL / generic `file:line:col:severity: message`.
    let parts: Vec<&str> = t.splitn(5, ':').collect();
    if parts.len() == 5 {
        // Windows drive letters (`C:`) shift the fields by one.
        let (file, l, c, s, m) = (parts[0], parts[1], parts[2], parts[3], parts[4]);
        // A simulation assert/report: the 4th field is the simulated time.
        if let (Ok(n), Ok(_), Some(at)) = (l.parse::<usize>(), c.parse::<usize>(), s.strip_prefix('@')) {
            let m = m.trim_start();
            let (kind, msg) = m.strip_prefix('(').and_then(|r| r.split_once("):"))?;
            let severity = match kind.rsplit(' ').next()? {
                "error" | "failure" => Severity::Error,
                "warning" => Severity::Warning,
                _ => return None,
            };
            return Some(Diagnostic {
                severity,
                file: Some(file.into()),
                line: Some(n),
                message: format!("{} (at {at})", msg.trim()),
            });
        }
        if let (Ok(n), Ok(_), Some(severity)) = (l.parse::<usize>(), c.parse::<usize>(), sev_of(s)) {
            return Some(Diagnostic {
                severity,
                file: Some(file.into()),
                line: Some(n),
                message: m.trim().to_string(),
            });
        }
    }
    if parts.len() >= 5 && parts[0].len() == 1 {
        let rest = &t[2..];
        if let Some(mut d) = parse_tool_line(rest) {
            if let Some(f) = &d.file {
                d.file = Some(format!("{}:{}", parts[0], f.display()).into());
            }
            return Some(d);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tool_lines() {
        let d =
            parse_tool_line(r#"ERROR:HDLCompiler:806 - "C:/p/top.vhd" Line 42: Syntax error near "end"."#)
                .unwrap();
        assert_eq!((d.severity, d.line), (Severity::Error, Some(42)));
        assert_eq!(d.file.unwrap(), PathBuf::from("C:/p/top.vhd"));
        assert!(d.message.starts_with("Syntax error") && d.message.ends_with("[HDLCompiler:806]"));

        let d =
            parse_tool_line(r#"WARNING:Xst:647 - "/p/kb.vhd" line 30: Input <x> is never used."#).unwrap();
        assert_eq!((d.severity, d.line), (Severity::Warning, Some(30)));

        let d = parse_tool_line(
            r#"ERROR:ConstraintSystem:59 - Constraint <NET "sw<0>" LOC = "G18";> [top.ucf(12)]: NET "sw<0>" not found."#,
        )
        .unwrap();
        assert_eq!((d.file.unwrap(), d.line), (PathBuf::from("top.ucf"), Some(12)));
        assert!(d.message.starts_with("NET \"sw<0>\" not found"));

        let d = parse_tool_line("/p/top.vhd:7:12:error: missing \";\"").unwrap();
        assert_eq!((d.line, d.message.as_str()), (Some(7), "missing \";\""));
        let d = parse_tool_line("C:/p/top.vhd:7:12:warning: unused").unwrap();
        assert_eq!((d.file.unwrap(), d.severity), (PathBuf::from("C:/p/top.vhd"), Severity::Warning));

        let d = parse_tool_line("error: nexys2.ucf:30: net `sw<0>` is not a port").unwrap();
        assert_eq!((d.line, d.file.unwrap()), (Some(30), PathBuf::from("nexys2.ucf")));

        let d = parse_tool_line("tb.vhd:5:50:@100ns:(assertion error): boom").unwrap();
        assert_eq!((d.severity, d.line, d.message.as_str()), (Severity::Error, Some(5), "boom (at 100ns)"));
        let d = parse_tool_line("C:/p/tb.vhd:5:9:@1us:(report warning): slow").unwrap();
        assert_eq!((d.file.unwrap(), d.severity), (PathBuf::from("C:/p/tb.vhd"), Severity::Warning));
        assert!(parse_tool_line("tb.vhd:5:34:@100ns:(report note): hello").is_none());

        assert!(parse_tool_line("Running ngdbuild...").is_none());
        assert!(parse_tool_line("ERROR: Module `foo' not found!").is_none());
    }
}
