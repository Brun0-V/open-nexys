//! Parser for Xilinx User Constraints Files (`.ucf`).
//!
//! Only the subset that matters for board-level designs is understood
//! structurally (`NET ... LOC = ...`, attributes joined with `|`). Every other
//! statement (`TIMESPEC`, `INST`, `CONFIG`, ...) is kept verbatim so it can be
//! passed through untouched to the toolchain.

use crate::diagnostics::Diagnostic;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UcfFile {
    pub statements: Vec<Statement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    Net(NetConstraint),
    Other { line: usize, text: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetConstraint {
    /// 1-based line where the statement starts.
    pub line: usize,
    /// Net name exactly as written, e.g. `led<3>`.
    pub name: String,
    pub attrs: Vec<Attr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    /// Attribute name, upper-cased (`LOC`, `IOSTANDARD`, `PULLUP`, ...).
    pub key: String,
    /// Value with surrounding quotes removed. `None` for flags such as `PULLUP`.
    pub value: Option<String>,
}

impl NetConstraint {
    pub fn attr(&self, key: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.key.eq_ignore_ascii_case(key))
    }

    /// The `LOC` value, if any.
    pub fn loc(&self) -> Option<&str> {
        self.attr("LOC").and_then(|a| a.value.as_deref())
    }

    /// Split a bus bit reference: `led<3>` -> (`led`, Some(3)). Accepts `()` and `[]` too.
    pub fn base_and_index(&self) -> (&str, Option<i64>) {
        split_bus_name(&self.name)
    }
}

pub fn split_bus_name(name: &str) -> (&str, Option<i64>) {
    for (open, close) in [('<', '>'), ('(', ')'), ('[', ']')] {
        if let Some(stripped) = name.strip_suffix(close) {
            if let Some(pos) = stripped.rfind(open) {
                if let Ok(idx) = stripped[pos + 1..].trim().parse::<i64>() {
                    return (&name[..pos], Some(idx));
                }
            }
        }
    }
    (name, None)
}

impl UcfFile {
    pub fn nets(&self) -> impl Iterator<Item = &NetConstraint> {
        self.statements.iter().filter_map(|s| match s {
            Statement::Net(n) => Some(n),
            Statement::Other { .. } => None,
        })
    }
}

/// Parse UCF text. Syntax problems are reported as diagnostics (without a file name;
/// callers attach it). Parsing continues after an error so that all problems are shown.
pub fn parse(text: &str) -> (UcfFile, Vec<Diagnostic>) {
    let mut file = UcfFile::default();
    let mut diags = Vec::new();

    for raw in split_statements(text, &mut diags) {
        let (line, stmt) = raw;
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (keyword, rest) = split_word(trimmed);
        if keyword.eq_ignore_ascii_case("NET") {
            match parse_net(rest, line, &mut diags) {
                Ok(net) => file.statements.push(Statement::Net(net)),
                Err(msg) => diags.push(Diagnostic::error(msg).line(line)),
            }
        } else {
            file.statements.push(Statement::Other { line, text: trimmed.to_string() });
        }
    }
    (file, diags)
}

/// Keywords that start a UCF statement. One of them at the start of a line while the
/// previous statement is still open means that statement lacks its `;`.
const STATEMENT_KEYWORDS: [&str; 7] = ["NET", "INST", "TIMESPEC", "TIMEGRP", "CONFIG", "PIN", "AREA_GROUP"];

fn starts_statement(rest_of_line: &str) -> bool {
    let (word, after) = split_word(rest_of_line);
    STATEMENT_KEYWORDS.iter().any(|k| word.eq_ignore_ascii_case(k))
        && (after.starts_with(char::is_whitespace) || after.starts_with('"'))
}

/// Split into `;`-terminated statements, dropping `#` comments. Returns (start line, text).
fn split_statements(text: &str, diags: &mut Vec<Diagnostic>) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut start_line = 0usize;
    // Last line that added text to `current`: where a missing `;` belongs.
    let mut last_line = 0usize;
    let mut line = 1usize;
    let mut in_quotes = false;
    let mut in_comment = false;
    let mut at_line_start = true;

    for (pos, c) in text.char_indices() {
        if c == '\n' {
            line += 1;
            in_comment = false;
            at_line_start = true;
            if in_quotes {
                diags.push(Diagnostic::error("unterminated string").line(line - 1));
                in_quotes = false;
            }
            current.push(' ');
            continue;
        }
        if in_comment {
            continue;
        }
        if at_line_start && !c.is_whitespace() {
            at_line_start = false;
            if !current.trim().is_empty() && starts_statement(&text[pos..]) {
                diags.push(
                    Diagnostic::error(format!(
                        "missing ';' at the end of this line (the statement on line {line} was read as part of it)"
                    ))
                    .line(last_line),
                );
                out.push((start_line, std::mem::take(&mut current)));
                start_line = 0;
            }
        }
        if !c.is_whitespace() && (c != '#' || in_quotes) {
            last_line = line;
        }
        match c {
            '#' if !in_quotes => in_comment = true,
            '"' => {
                in_quotes = !in_quotes;
                current.push(c);
            }
            ';' if !in_quotes => {
                out.push((start_line, std::mem::take(&mut current)));
                start_line = 0;
            }
            _ => {
                if start_line == 0 && !c.is_whitespace() {
                    start_line = line;
                }
                current.push(c);
            }
        }
    }
    if !current.trim().is_empty() {
        diags.push(Diagnostic::error("statement is missing its terminating ';'").line(start_line));
        out.push((start_line, current));
    }
    out
}

fn split_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.find(|c: char| c.is_whitespace() || c == '"') {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

fn parse_net(rest: &str, line: usize, diags: &mut Vec<Diagnostic>) -> Result<NetConstraint, String> {
    let rest = rest.trim_start();
    let (name, after) = if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"').ok_or("unterminated net name")?;
        (stripped[..end].to_string(), &stripped[end + 1..])
    } else {
        let end = rest.find(|c: char| c.is_whitespace() || c == '|').unwrap_or(rest.len());
        (rest[..end].to_string(), &rest[end..])
    };
    if name.is_empty() {
        return Err("NET statement without a net name".into());
    }

    let mut attrs = Vec::new();
    let parts = split_outside_quotes(after, '|');
    let last = parts.len().saturating_sub(1);
    for (n, &raw) in parts.iter().enumerate() {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        // ISE reads an unquoted value up to the next blank, so in `LOC=K17|PULLDOWN` the
        // value is `K17|PULLDOWN` (shown as `K17:PULLDOWN`) and map rejects it.
        if n < last && !raw.ends_with(char::is_whitespace) {
            if let Some((k, v)) = part.split_once('=') {
                let v = v.trim();
                if !v.is_empty() && !v.starts_with('"') {
                    let next = parts.get(n + 1).map(|s| s.trim()).unwrap_or("");
                    let next_word = next.split(|c: char| c.is_whitespace() || c == '=').next().unwrap_or("");
                    diags.push(
                        Diagnostic::warning(format!(
                            "net `{name}`: ISE reads the unquoted value `{}={v}|{next_word}` as one value (`{v}:{next_word}`) and rejects it; quote the value (`{}=\"{v}\" | {next_word}`) or put a space before `|`",
                            k.trim(),
                            k.trim()
                        ))
                        .line(line),
                    );
                }
            }
        }
        let attr = match part.split_once('=') {
            Some((k, v)) => Attr { key: k.trim().to_ascii_uppercase(), value: Some(unquote(v.trim())) },
            None => Attr { key: unquote(part).to_ascii_uppercase(), value: None },
        };
        if attr.key.is_empty() || attr.key.contains(char::is_whitespace) && attr.value.is_some() {
            return Err(format!("malformed attribute `{part}` on net `{name}`"));
        }
        attrs.push(attr);
    }
    if attrs.is_empty() {
        return Err(format!("NET \"{name}\" has no constraints"));
    }
    Ok(NetConstraint { line, name, attrs })
}

fn split_outside_quotes(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if c == '"' {
            in_quotes = !in_quotes;
        } else if c == sep && !in_quotes {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&s[start..]);
    parts
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    s.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(s).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
## header comment
NET "clk"       LOC = "B8";
NET "clk"       TNM_NET = "clk";
TIMESPEC "TS_clk" = PERIOD "clk" 20 ns HIGH 50%;
NET "ps2_clk"   LOC = "R12" | PULLUP;            # comment with ; inside
NET led<0> LOC=J14 | IOSTANDARD = LVCMOS33 ;
NET "an<3>"
    LOC = "F15";
"#;

    #[test]
    fn parses_sample() {
        let (ucf, diags) = parse(SAMPLE);
        assert!(diags.is_empty(), "{diags:?}");
        let nets: Vec<_> = ucf.nets().collect();
        assert_eq!(nets.len(), 5);
        assert_eq!(nets[0].name, "clk");
        assert_eq!(nets[0].loc(), Some("B8"));
        assert_eq!(nets[0].line, 3);
        assert_eq!(nets[1].loc(), None);
        assert_eq!(nets[2].attrs[1], Attr { key: "PULLUP".into(), value: None });
        assert_eq!(nets[3].loc(), Some("J14"));
        assert_eq!(nets[3].attr("iostandard").unwrap().value.as_deref(), Some("LVCMOS33"));
        assert_eq!(nets[3].base_and_index(), ("led", Some(0)));
        assert_eq!(nets[4].line, 8);
        assert_eq!(nets[4].loc(), Some("F15"));
        assert!(matches!(&ucf.statements[2], Statement::Other { text, .. } if text.starts_with("TIMESPEC")));
    }

    #[test]
    fn reports_missing_semicolon() {
        let (_, diags) = parse("NET \"a\" LOC = \"B8\";\nNET \"b\" LOC = \"C9\"\n");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].line, Some(2));
    }

    #[test]
    fn missing_semicolon_before_next_statement() {
        let (ucf, diags) = parse("# pins\nNET \"sw<0>\" LOC = \"G18\"      \nNET \"sw<1>\" LOC = \"H18\";\n");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].line, Some(2));
        assert!(diags[0].message.contains("missing ';'"), "{}", diags[0].message);
        // Both statements are still understood, so no follow-up errors.
        let locs: Vec<_> = ucf.nets().map(|n| (n.name.as_str(), n.loc())).collect();
        assert_eq!(locs, [("sw<0>", Some("G18")), ("sw<1>", Some("H18"))]);
        // A statement continued on the next line is fine.
        let (_, diags) = parse("NET \"an<3>\"\n    LOC = \"F15\";\n");
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn unquoted_value_glued_to_bar() {
        let (ucf, diags) = parse("NET sw<3> LOC=K17|PULLDOWN;\n");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].severity, crate::Severity::Warning);
        assert!(diags[0].message.contains("K17:PULLDOWN"), "{}", diags[0].message);
        assert_eq!(ucf.nets().next().unwrap().loc(), Some("K17"));
        for ok in ["NET sw<3> LOC=K17 | PULLDOWN;", "NET sw<3> LOC=\"K17\"|PULLDOWN;", "NET a PULLUP|LOC=B8;"]
        {
            let (_, diags) = parse(ok);
            assert!(diags.is_empty(), "{ok}: {diags:?}");
        }
    }

    #[test]
    fn bus_names() {
        assert_eq!(split_bus_name("sw(7)"), ("sw", Some(7)));
        assert_eq!(split_bus_name("sw[1]"), ("sw", Some(1)));
        assert_eq!(split_bus_name("clk"), ("clk", None));
        assert_eq!(split_bus_name("x<a>"), ("x<a>", None));
    }
}
