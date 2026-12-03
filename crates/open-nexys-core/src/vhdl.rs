//! A deliberately small VHDL scanner.
//!
//! This is *not* a VHDL parser. It tokenizes well enough to find entity
//! declarations, their port lists, and which entities are instantiated by
//! others. That is all the front-ends need to pick the top-level entity and to
//! cross-check the UCF against the top-level ports before running a
//! (slow) synthesis.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    /// Name as written in the source.
    pub name: String,
    pub file: PathBuf,
    pub line: usize,
    pub ports: Vec<Port>,
    /// Generic names in declaration order (VHDL; Verilog parameters are not listed).
    pub generics: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortDir {
    In,
    Out,
    InOut,
    Buffer,
    Linkage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub name: String,
    pub dir: PortDir,
    /// True for array types (`std_logic_vector`, `unsigned`, ...).
    pub is_vector: bool,
    /// False when the type is not one the scanner recognises (e.g. a subtype from a
    /// package), so `is_vector` is only a guess and shape checks should be skipped.
    pub known_type: bool,
    /// Bounds `(left, right)` when they are integer literals, e.g. `(7, 0)` for `7 downto 0`.
    pub range: Option<(i64, i64)>,
}

impl Port {
    /// The bit indices of the port, when they are statically known.
    pub fn indices(&self) -> Option<std::ops::RangeInclusive<i64>> {
        self.range.map(|(a, b)| a.min(b)..=a.max(b))
    }
}

impl Entity {
    pub fn port(&self, name: &str) -> Option<&Port> {
        self.ports.iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }
}

/// Result of scanning one or more source files.
#[derive(Debug, Clone, Default)]
pub struct DesignScan {
    pub entities: Vec<Entity>,
    /// Lower-cased names of entities/components that are instantiated somewhere.
    pub instantiated: HashSet<String>,
    /// (instantiated name, entity whose architecture instantiates it), lower-cased. The
    /// owner is `None` outside an architecture (e.g. a component declared in a package).
    pub instantiated_by: HashSet<(String, Option<String>)>,
}

impl DesignScan {
    pub fn merge(&mut self, other: DesignScan) {
        self.entities.extend(other.entities);
        self.instantiated.extend(other.instantiated);
        self.instantiated_by.extend(other.instantiated_by);
    }

    pub fn entity(&self, name: &str) -> Option<&Entity> {
        self.entities.iter().find(|e| e.name.eq_ignore_ascii_case(name))
    }

    /// Entities that nobody instantiates: the plausible top levels. Entities without ports
    /// (testbenches) are left out when any candidate has ports, since a design's top must
    /// connect to pins.
    pub fn top_candidates(&self) -> Vec<&Entity> {
        let testbench: HashSet<String> = self
            .entities
            .iter()
            .filter(|e| e.ports.is_empty())
            .map(|e| e.name.to_ascii_lowercase())
            .collect();
        // Being instantiated by a testbench does not make an entity a sub-module.
        let used = |name: &str| {
            self.instantiated_by
                .iter()
                .any(|(t, owner)| t == name && !owner.as_ref().is_some_and(|o| testbench.contains(o)))
        };
        let mut free: Vec<&Entity> =
            self.entities.iter().filter(|e| !used(&e.name.to_ascii_lowercase())).collect();
        if free.iter().any(|e| !e.ports.is_empty()) {
            free.retain(|e| !e.ports.is_empty());
        }
        free
    }

    /// Testbenches: entities without ports that nothing instantiates.
    pub fn testbenches(&self) -> Vec<&Entity> {
        self.entities
            .iter()
            .filter(|e| e.ports.is_empty() && !self.instantiated.contains(&e.name.to_ascii_lowercase()))
            .collect()
    }

    /// Files that only hold testbenches for synthesis of `top`: every entity they declare
    /// is port-less, is not `top`, and is not instantiated anywhere. Synthesis tools that
    /// parse every listed file (XST) reject the simulation-only code in them
    /// (`wait for`, `report`, file I/O), so they are left out of the synthesis file list.
    /// Files with no entity at all (packages) are never in the list.
    pub fn simulation_only_files(&self, top: &str) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = Vec::new();
        for e in &self.entities {
            if !files.contains(&e.file) {
                files.push(e.file.clone());
            }
        }
        files.retain(|f| {
            self.entities.iter().filter(|e| &e.file == f).all(|e| {
                e.ports.is_empty()
                    && !e.name.eq_ignore_ascii_case(top)
                    && !self.instantiated.contains(&e.name.to_ascii_lowercase())
            })
        });
        files
    }

    /// The single obvious top-level entity, if there is exactly one candidate.
    pub fn guess_top(&self) -> Option<&Entity> {
        match self.top_candidates().as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }
}

/// Scan VHDL (`.vhd`/`.vhdl`) and Verilog (`.v`) files; other files are ignored. Verilog
/// modules are reported as entities too.
pub fn scan_files<P: AsRef<Path>>(paths: &[P]) -> std::io::Result<DesignScan> {
    let mut scan = DesignScan::default();
    for path in paths {
        let path = path.as_ref();
        let verilog = crate::verilog::is_verilog(path);
        if !is_vhdl(path) && !verilog {
            continue;
        }
        let bytes = std::fs::read(path)?;
        let text = String::from_utf8_lossy(&bytes);
        scan.merge(if verilog { crate::verilog::scan_source(&text, path) } else { scan_source(&text, path) });
    }
    Ok(scan)
}

/// A source file the scanners understand (VHDL or Verilog).
pub fn is_hdl(path: &Path) -> bool {
    is_vhdl(path) || crate::verilog::is_verilog(path)
}

pub fn is_vhdl(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
        Some("vhd" | "vhdl")
    )
}

pub fn scan_source(text: &str, file: &Path) -> DesignScan {
    let toks = tokenize(text);
    let mut scan = DesignScan::default();
    // Entity whose architecture we are in, if any.
    let mut owner: Option<String> = None;
    let note = |scan: &mut DesignScan, name: &str, owner: &Option<String>| {
        let name = name.to_ascii_lowercase();
        scan.instantiated_by.insert((name.clone(), owner.clone()));
        scan.instantiated.insert(name);
    };
    let mut i = 0;
    while i < toks.len() {
        // architecture <name> of <entity> is
        if toks[i].is_kw("architecture") {
            if let (Some(of), Some(ent)) = (toks.get(i + 2), toks.get(i + 3)) {
                if of.is_kw("of") && ent.kind == Kind::Ident {
                    owner = Some(ent.lower.clone());
                }
            }
        }
        if toks[i].is_kw("package") {
            owner = None;
        }
        // entity <name> is
        if toks[i].is_kw("entity") {
            if let (Some(name), Some(is)) = (toks.get(i + 1), toks.get(i + 2)) {
                if name.kind == Kind::Ident && is.is_kw("is") {
                    owner = None;
                    let (ports, generics, next) = parse_entity_body(&toks, i + 3);
                    scan.entities.push(Entity {
                        name: name.text.clone(),
                        file: file.to_path_buf(),
                        line: toks[i].line,
                        ports,
                        generics,
                    });
                    i = next;
                    continue;
                }
                // entity work.foo  (direct instantiation)
                if name.kind == Kind::Ident && is.is_sym('.') {
                    if let Some(target) = toks.get(i + 3) {
                        note(&mut scan, &target.text, &owner);
                    }
                }
            }
        }
        // component <name>
        if toks[i].is_kw("component") {
            if let Some(name) = toks.get(i + 1).filter(|t| t.kind == Kind::Ident) {
                note(&mut scan, &name.text, &owner);
            }
        }
        // <label> : <name> (port|generic) map
        if toks[i].is_sym(':') {
            if let (Some(name), Some(kw), Some(map)) = (toks.get(i + 1), toks.get(i + 2), toks.get(i + 3)) {
                if name.kind == Kind::Ident && (kw.is_kw("port") || kw.is_kw("generic")) && map.is_kw("map") {
                    note(&mut scan, &name.text, &owner);
                }
            }
        }
        i += 1;
    }
    scan
}

/// Parse from just after `entity X is` to the end of the entity. Returns ports and the
/// index of the first token after the entity declaration.
fn parse_entity_body(toks: &[Token], mut i: usize) -> (Vec<Port>, Vec<String>, usize) {
    let mut ports = Vec::new();
    let mut generics = Vec::new();
    while i < toks.len() {
        let t = &toks[i];
        if t.is_kw("end") || t.is_kw("begin") {
            return (ports, generics, i + 1);
        }
        if t.is_kw("generic") && toks.get(i + 1).is_some_and(|t| t.is_sym('(')) {
            let end = skip_parens(toks, i + 1);
            // `A, B : natural := 1; C : boolean`: the names before each `:` at depth 1.
            let mut depth = 0;
            let mut names: Vec<String> = Vec::new();
            let mut in_names = true;
            for t in &toks[i + 1..end] {
                if t.is_sym('(') {
                    depth += 1;
                } else if t.is_sym(')') {
                    depth -= 1;
                } else if depth == 1 && t.is_sym(':') {
                    generics.append(&mut names);
                    in_names = false;
                } else if depth == 1 && t.is_sym(';') {
                    names.clear();
                    in_names = true;
                } else if depth == 1 && in_names && t.kind == Kind::Ident {
                    names.push(t.text.clone());
                }
            }
            i = end;
            continue;
        }
        if t.is_kw("port") && toks.get(i + 1).is_some_and(|t| t.is_sym('(')) {
            let end = skip_parens(toks, i + 1);
            // Contents are toks[i+2 .. end-1] (end points past the closing paren).
            ports = parse_port_list(&toks[i + 2..end.saturating_sub(1).max(i + 2)]);
            i = end;
            continue;
        }
        i += 1;
    }
    (ports, generics, i)
}

/// Given the index of an opening paren, return the index just past its matching close.
fn skip_parens(toks: &[Token], open: usize) -> usize {
    let mut depth = 0i32;
    for (j, t) in toks.iter().enumerate().skip(open) {
        if t.is_sym('(') {
            depth += 1;
        } else if t.is_sym(')') {
            depth -= 1;
            if depth == 0 {
                return j + 1;
            }
        }
    }
    toks.len()
}

fn parse_port_list(toks: &[Token]) -> Vec<Port> {
    let mut ports = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (j, t) in toks.iter().enumerate() {
        if t.is_sym('(') {
            depth += 1;
        } else if t.is_sym(')') {
            depth -= 1;
        } else if t.is_sym(';') && depth == 0 {
            parse_port_decl(&toks[start..j], &mut ports);
            start = j + 1;
        }
    }
    parse_port_decl(&toks[start..], &mut ports);
    ports
}

fn parse_port_decl(toks: &[Token], out: &mut Vec<Port>) {
    let Some(colon) = toks.iter().position(|t| t.is_sym(':')) else {
        return;
    };
    let names: Vec<&Token> = toks[..colon].iter().filter(|t| t.kind == Kind::Ident).collect();
    let mut rest = &toks[colon + 1..];
    // Drop a default value (`:= ...`).
    if let Some(p) = rest.windows(2).position(|w| w[0].is_sym(':') && w[1].is_sym('=')) {
        rest = &rest[..p];
    }
    let mut dir = PortDir::In;
    if let Some(first) = rest.first() {
        let mode = match first.lower.as_str() {
            "in" => Some(PortDir::In),
            "out" => Some(PortDir::Out),
            "inout" => Some(PortDir::InOut),
            "buffer" => Some(PortDir::Buffer),
            "linkage" => Some(PortDir::Linkage),
            _ => None,
        };
        if let Some(m) = mode {
            dir = m;
            rest = &rest[1..];
        }
    }
    let type_name = rest.first().map(|t| t.lower.as_str()).unwrap_or("");
    let has_parens = rest.iter().any(|t| t.is_sym('('));
    let is_vector = has_parens
        || type_name.ends_with("_vector")
        || matches!(type_name, "unsigned" | "signed" | "bit_vector" | "string");
    let known_type = is_vector || matches!(type_name, "std_logic" | "std_ulogic" | "bit" | "boolean");
    let range = find_literal_range(rest);
    for n in names {
        out.push(Port { name: n.text.clone(), dir, is_vector, known_type, range });
    }
}

/// Look for `( <int> downto|to <int> )` in a subtype indication.
fn find_literal_range(toks: &[Token]) -> Option<(i64, i64)> {
    toks.windows(5).find_map(|w| {
        if w[0].is_sym('(')
            && w[1].kind == Kind::Number
            && (w[2].is_kw("downto") || w[2].is_kw("to"))
            && w[3].kind == Kind::Number
            && w[4].is_sym(')')
        {
            Some((parse_int(&w[1].text)?, parse_int(&w[3].text)?))
        } else {
            None
        }
    })
}

fn parse_int(s: &str) -> Option<i64> {
    s.replace('_', "").parse().ok()
}

// ---------------------------------------------------------------------------------------
// Tokenizer

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ident,
    Number,
    Str,
    Char,
    Sym,
}

#[derive(Debug, Clone)]
struct Token {
    kind: Kind,
    text: String,
    lower: String,
    line: usize,
}

impl Token {
    fn is_kw(&self, kw: &str) -> bool {
        self.kind == Kind::Ident && self.lower == kw
    }
    fn is_sym(&self, c: char) -> bool {
        self.kind == Kind::Sym && self.text.len() == 1 && self.text.starts_with(c)
    }
}

fn tokenize(src: &str) -> Vec<Token> {
    let chars: Vec<char> = src.chars().collect();
    let mut toks: Vec<Token> = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let push = |toks: &mut Vec<Token>, kind, text: String, line| {
        let lower = text.to_ascii_lowercase();
        toks.push(Token { kind, text, lower, line });
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 2;
        } else if c.is_ascii_alphabetic() {
            let s = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            push(&mut toks, Kind::Ident, chars[s..i].iter().collect(), line);
        } else if c == '\\' {
            // Extended identifier \like this\
            let s = i;
            i += 1;
            while i < chars.len() && chars[i] != '\\' && chars[i] != '\n' {
                i += 1;
            }
            i += 1;
            push(&mut toks, Kind::Ident, chars[s..i.min(chars.len())].iter().collect(), line);
        } else if c.is_ascii_digit() {
            let s = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '.' | '#'))
            {
                i += 1;
            }
            push(&mut toks, Kind::Number, chars[s..i].iter().collect(), line);
        } else if c == '"' {
            let s = i;
            i += 1;
            while i < chars.len() && chars[i] != '"' && chars[i] != '\n' {
                i += 1;
            }
            i += 1;
            push(&mut toks, Kind::Str, chars[s..i.min(chars.len())].iter().collect(), line);
        } else if c == '\''
            && chars.get(i + 2) == Some(&'\'')
            && !toks.last().is_some_and(|t| t.kind == Kind::Ident || t.is_sym(')'))
        {
            push(&mut toks, Kind::Char, chars[i..i + 3].iter().collect(), line);
            i += 3;
        } else {
            push(&mut toks, Kind::Sym, c.to_string(), line);
            i += 1;
        }
    }
    toks
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP: &str = r#"
library IEEE;
use IEEE.STD_LOGIC_1164.ALL;

entity System_Top is
    generic (CLK_FREQ_HZ : integer := 50_000_000);
    port (
        clk, btn_reset    : in  std_logic;   -- comment : with colon
        lcd_data          : out std_logic_vector(3 downto 0);
        led               : out std_logic_vector(7 downto 0);
        bus_g             : inout std_logic_vector(WIDTH-1 downto 0);
        cnt               : buffer unsigned(0 to 3) := (others => '0'));
end System_Top;

architecture rtl of system_top is
    component kbInterface
        port (clk : in std_logic);
    end component;
begin
    process(clk) begin
        if clk'event and clk = '1' then null; end if;
    end process;
    U_KB: kbInterface port map (clk => clk);
    U_LCD: entity work.lcd_driver generic map (X => 1) port map (clk => clk);
end rtl;
"#;

    #[test]
    fn finds_entity_and_ports() {
        let scan = scan_source(TOP, Path::new("top.vhd"));
        assert_eq!(scan.entities.len(), 1);
        let e = &scan.entities[0];
        assert_eq!(e.name, "System_Top");
        assert_eq!(e.line, 5);
        let names: Vec<_> = e.ports.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["clk", "btn_reset", "lcd_data", "led", "bus_g", "cnt"]);
        assert_eq!(e.port("CLK").unwrap().dir, PortDir::In);
        assert!(!e.port("clk").unwrap().is_vector);
        assert_eq!(e.port("led").unwrap().range, Some((7, 0)));
        assert_eq!(e.port("led").unwrap().dir, PortDir::Out);
        let g = e.port("bus_g").unwrap();
        assert!(g.is_vector && g.range.is_none() && g.dir == PortDir::InOut);
        assert_eq!(e.port("cnt").unwrap().range, Some((0, 3)));
        assert_eq!(e.port("cnt").unwrap().dir, PortDir::Buffer);
    }

    #[test]
    fn finds_instantiations_and_top() {
        let mut scan = scan_source(TOP, Path::new("top.vhd"));
        assert!(scan.instantiated.contains("kbinterface"));
        assert!(scan.instantiated.contains("lcd_driver"));
        scan.merge(scan_source("entity kbInterface is port(clk: in std_logic); end;", Path::new("kb.vhd")));
        scan.merge(scan_source("entity lcd_driver is end entity;", Path::new("lcd.vhd")));
        assert_eq!(scan.entities.len(), 3);
        assert_eq!(scan.guess_top().unwrap().name, "System_Top");
    }

    #[test]
    fn testbench_is_not_the_top() {
        let mut scan = scan_source(
            "entity blinky is port (clk : in std_logic; led : out std_logic); end blinky;
             architecture rtl of blinky is begin led <= clk; end rtl;",
            Path::new("blinky.vhd"),
        );
        scan.merge(scan_source(
            "entity tb_blinky is end tb_blinky;
             architecture sim of tb_blinky is
               signal clk, led : std_logic;
             begin
               dut: entity work.blinky port map (clk => clk, led => led);
             end sim;",
            Path::new("tb_blinky.vhd"),
        ));
        assert_eq!(scan.guess_top().unwrap().name, "blinky");
    }

    #[test]
    fn testbench_files_are_simulation_only() {
        let mut scan = scan_source(
            "entity traffic is port (clk : in std_logic; led : out std_logic); end traffic;
             architecture rtl of traffic is begin led <= clk; end rtl;",
            Path::new("traffic.vhd"),
        );
        scan.merge(scan_source("package p is constant n : integer := 3; end package;", Path::new("pkg.vhd")));
        scan.merge(scan_source(
            "entity traffic_tb is end traffic_tb;
             architecture sim of traffic_tb is signal clk, led : std_logic; begin
               dut: entity work.traffic port map (clk => clk, led => led);
               stim: process begin wait for 100 ns; wait; end process;
             end sim;",
            Path::new("traffic_tb.vhd"),
        ));
        assert_eq!(scan.simulation_only_files("traffic"), vec![PathBuf::from("traffic_tb.vhd")]);
        // A port-less entity chosen as top is kept.
        assert!(scan.simulation_only_files("traffic_tb").is_empty());
    }

    #[test]
    fn package_types_are_unknown() {
        let scan = scan_source(
            "entity t is port (a : in std_logic; b : out byte_t; c : out unsigned(3 downto 0)); end t;",
            Path::new("t.vhd"),
        );
        let e = &scan.entities[0];
        assert!(e.port("a").unwrap().known_type && !e.port("a").unwrap().is_vector);
        assert!(!e.port("b").unwrap().known_type);
        assert!(e.port("c").unwrap().known_type && e.port("c").unwrap().is_vector);
    }
}
