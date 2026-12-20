//! I/O planning: one row per top-level port bit, with its pin and I/O settings, filled
//! from an existing UCF or by matching port names to board resources, and written back
//! out as a UCF.

use std::path::Path;

use crate::board::{self, Resource, ResourceKind};
use crate::check::{check_constraints, CheckOptions};
use crate::device::Device;
use crate::diagnostics::Diagnostic;
use crate::ucf::{self, Attr, Statement, UcfFile};
use crate::vhdl::{Entity, PortDir};

/// I/O standards a 3.3 V bank of the Nexys 2 can use (empty = the tool's default, LVCMOS25
/// in ISE's eyes but fine at 3.3 V for inputs and LEDs).
pub const IOSTANDARDS: &[&str] = &["", "LVCMOS33", "LVTTL", "LVCMOS25", "LVCMOS18", "LVCMOS15", "LVCMOS12"];
pub const DRIVES: &[&str] = &["", "2", "4", "6", "8", "12", "16"];
pub const SLEWS: &[&str] = &["", "SLOW", "FAST", "QUIETIO"];

/// The 50 MHz oscillator's period, filled in when a port lands on `clk`.
const CLK_PERIOD_NS: &str = "20";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pull {
    #[default]
    None,
    Up,
    Down,
    Keeper,
}

impl Pull {
    pub const ALL: [Pull; 4] = [Pull::None, Pull::Up, Pull::Down, Pull::Keeper];

    /// The UCF flag, or `""` for none.
    pub fn keyword(self) -> &'static str {
        match self {
            Pull::None => "",
            Pull::Up => "PULLUP",
            Pull::Down => "PULLDOWN",
            Pull::Keeper => "KEEPER",
        }
    }

    fn from_keyword(k: &str) -> Option<Pull> {
        Pull::ALL.into_iter().skip(1).find(|p| p.keyword().eq_ignore_ascii_case(k))
    }
}

/// One port bit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinRow {
    /// Port name as written in the HDL.
    pub port: String,
    /// Bit index for vector ports.
    pub index: Option<i64>,
    pub dir: PortDir,
    /// Package pin, upper-case; empty when unassigned.
    pub loc: String,
    /// Empty strings mean "leave it to the tool's default".
    pub iostandard: String,
    pub drive: String,
    pub slew: String,
    pub pull: Pull,
    /// Clock period in ns (a `TNM_NET` + `TIMESPEC PERIOD` pair); empty for none.
    pub period_ns: String,
    /// Attributes the planner does not edit, kept as they were.
    pub extra: Vec<Attr>,
}

impl PinRow {
    fn new(port: &str, index: Option<i64>, dir: PortDir) -> Self {
        Self {
            port: port.to_string(),
            index,
            dir,
            loc: String::new(),
            iostandard: String::new(),
            drive: String::new(),
            slew: String::new(),
            pull: Pull::None,
            period_ns: String::new(),
            extra: Vec::new(),
        }
    }

    /// The UCF net name: `led<3>` or `clk`.
    pub fn net(&self) -> String {
        match self.index {
            Some(i) => format!("{}<{i}>", self.port),
            None => self.port.clone(),
        }
    }

    fn is(&self, port: &str, index: Option<i64>) -> bool {
        self.port.eq_ignore_ascii_case(port) && self.index == index
    }

    fn settings_from(&mut self, other: &PinRow) {
        self.loc = other.loc.clone();
        self.iostandard = other.iostandard.clone();
        self.drive = other.drive.clone();
        self.slew = other.slew.clone();
        self.pull = other.pull;
        self.period_ns = other.period_ns.clone();
        self.extra = other.extra.clone();
    }

    fn clear(&mut self) {
        let fresh = PinRow::new(&self.port, self.index, self.dir);
        *self = fresh;
    }

    /// The timing group name used for this row's clock constraint.
    fn tnm(&self) -> String {
        let mut s: String =
            self.net().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
        while s.ends_with('_') {
            s.pop();
        }
        s
    }
}

/// The whole plan for one top entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinPlan {
    /// Top entity name.
    pub top: String,
    pub device: Device,
    pub rows: Vec<PinRow>,
    /// Ports whose width the scanner cannot see (types from packages), so they have no rows.
    pub unexpanded: Vec<String>,
    /// UCF statements the planner does not model (`INST`, `CONFIG`, other `TIMESPEC`s, ...),
    /// without the trailing `;`, written back unchanged.
    pub other: Vec<String>,
}

/// What [`PinPlan::import_ucf`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Nets with a pin that are not ports (bits) of the top entity; left out of the plan.
    pub dropped: Vec<String>,
}

/// The UCF text of a plan, and which row each line belongs to.
#[derive(Debug, Clone)]
pub struct Rendered {
    pub text: String,
    /// `line_rows[n]` is the row written on line `n + 1`, if any.
    pub line_rows: Vec<Option<usize>>,
}

impl PinPlan {
    /// Empty plan with one row per bit of `top`'s ports (ascending bit order).
    pub fn new(top: &Entity, device: &Device) -> Self {
        let mut plan = Self {
            top: top.name.clone(),
            device: device.clone(),
            rows: Vec::new(),
            unexpanded: Vec::new(),
            other: Vec::new(),
        };
        for port in &top.ports {
            match (port.known_type, port.is_vector, port.indices()) {
                (true, false, _) => plan.rows.push(PinRow::new(&port.name, None, port.dir)),
                (_, true, Some(range)) => {
                    plan.rows.extend(range.map(|i| PinRow::new(&port.name, Some(i), port.dir)))
                }
                _ => plan.unexpanded.push(port.name.clone()),
            }
        }
        plan
    }

    /// Follow changes to the top entity's ports, keeping the settings of bits that still exist.
    pub fn resync(&mut self, top: &Entity) {
        let mut fresh = PinPlan::new(top, &self.device);
        for row in &mut fresh.rows {
            if let Some(old) = self.rows.iter().find(|o| o.is(&row.port, row.index)) {
                row.settings_from(old);
            }
        }
        fresh.other = std::mem::take(&mut self.other);
        *self = fresh;
    }

    /// Switch boards, moving pins that sit on a board resource to that resource's pin on the
    /// new board (the 500K and 1200K boards wire LD4..LD7 differently).
    pub fn set_device(&mut self, device: &Device) {
        for row in &mut self.rows {
            let moved = board::at_loc(&self.device, &row.loc).next().map(|r| r.loc(device));
            if let Some(loc) = moved {
                row.loc = loc.to_string();
            }
        }
        self.device = device.clone();
    }

    pub fn row_index(&self, net: &str) -> Option<usize> {
        let (base, index) = ucf::split_bus_name(net);
        self.rows.iter().position(|r| r.is(base, index))
    }

    /// Rows that have a pin.
    pub fn assigned(&self) -> usize {
        self.rows.iter().filter(|r| !r.loc.is_empty()).count()
    }

    /// The row placed on `loc`, other than `except`.
    pub fn owner_of_loc(&self, loc: &str, except: Option<usize>) -> Option<usize> {
        if loc.trim().is_empty() {
            return None;
        }
        self.rows
            .iter()
            .enumerate()
            .position(|(i, r)| Some(i) != except && r.loc.eq_ignore_ascii_case(loc.trim()))
    }

    /// The board resource a row's pin is wired to, if any (an LED rather than the Pmod pin
    /// it shares).
    pub fn resource_of(&self, row: &PinRow) -> Option<&'static Resource> {
        board::at_loc(&self.device, &row.loc).next()
    }

    /// Forget every pin and setting.
    pub fn clear(&mut self) {
        self.rows.iter_mut().for_each(PinRow::clear);
        self.other.clear();
    }

    /// Fill the plan from a parsed UCF. Expects a fresh plan; nets that are not ports of the
    /// top entity are left out (and reported) when they carry a pin, and kept otherwise.
    pub fn import_ucf(&mut self, file: &UcfFile) -> ImportReport {
        let mut report = ImportReport::default();
        // Timing group named on each row, to pair with `TIMESPEC ... PERIOD`.
        let mut tnm: Vec<Option<String>> = vec![None; self.rows.len()];
        for stmt in &file.statements {
            let net = match stmt {
                Statement::Net(n) => n,
                Statement::Other { text, .. } => {
                    self.other.push(text.clone());
                    continue;
                }
            };
            let (base, index) = net.base_and_index();
            let targets: Vec<usize> = match index {
                Some(i) => self.rows.iter().position(|r| r.is(base, Some(i))).into_iter().collect(),
                // A setting on a whole bus applies to every bit; a pin cannot.
                None => self
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.port.eq_ignore_ascii_case(base))
                    .map(|(i, _)| i)
                    .collect(),
            };
            let whole_bus = index.is_none() && targets.iter().any(|&t| self.rows[t].index.is_some());
            if targets.is_empty() || whole_bus && net.loc().is_some() {
                if net.loc().is_some() {
                    report.dropped.push(net.name.clone());
                } else {
                    self.other.push(render_net(&net.name, &net.attrs));
                }
                continue;
            }
            for t in targets {
                let row = &mut self.rows[t];
                for a in &net.attrs {
                    let value = a.value.clone().unwrap_or_default();
                    match (a.key.as_str(), &a.value) {
                        ("LOC", Some(_)) => row.loc = value.trim().to_ascii_uppercase(),
                        ("IOSTANDARD", Some(_)) => row.iostandard = value.to_ascii_uppercase(),
                        ("DRIVE", Some(_)) => row.drive = value,
                        ("SLEW", Some(_)) => row.slew = value.to_ascii_uppercase(),
                        ("TNM_NET", Some(_)) => tnm[t] = Some(value),
                        (k, None) if Pull::from_keyword(k).is_some() => {
                            row.pull = Pull::from_keyword(k).unwrap_or_default()
                        }
                        _ => {
                            row.extra.retain(|e| e.key != a.key);
                            row.extra.push(a.clone());
                        }
                    }
                }
            }
        }
        // Clock periods: absorb `TIMESPEC "TS_x" = PERIOD "x" 20 ns HIGH 50%` for a row's
        // timing group; anything fancier stays verbatim, with its TNM_NET.
        let mut absorbed = vec![false; self.rows.len()];
        self.other.retain(|text| {
            let Some((group, period)) = parse_period_timespec(text) else { return true };
            let hit = tnm.iter().position(|t| t.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(&group)));
            match hit {
                Some(i) if !absorbed[i] => {
                    absorbed[i] = true;
                    self.rows[i].period_ns = period;
                    false
                }
                _ => true,
            }
        });
        for (i, t) in tnm.into_iter().enumerate() {
            if let (Some(t), false) = (t, absorbed[i]) {
                self.rows[i].extra.push(Attr { key: "TNM_NET".into(), value: Some(t) });
            }
        }
        report
    }

    /// Give unassigned rows the board resource their port name suggests (`led` -> LD0..7,
    /// `sw` -> switches, `clk` -> the oscillator, ...). Never puts an output on an input
    /// resource or reuses a pin. Returns how many rows got a pin.
    pub fn auto_assign(&mut self) -> usize {
        let mut count = 0;
        let mut ports: Vec<String> = Vec::new();
        for r in &self.rows {
            if !ports.iter().any(|p| p.eq_ignore_ascii_case(&r.port)) {
                ports.push(r.port.clone());
            }
        }
        for port in ports {
            let Some(fam) = family_for(&port) else { continue };
            let members = board::family(fam);
            let rows: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].port == port).collect();
            let by_index = rows.iter().all(|&i| {
                members.iter().any(|m| m.family().1.is_some() && m.family().1 == self.rows[i].index)
            });
            let pairs: Vec<(usize, &Resource)> = if rows.len() == 1 && self.rows[rows[0]].index.is_none() {
                vec![(rows[0], members[0])]
            } else if by_index {
                rows.iter()
                    .filter_map(|&i| {
                        members.iter().find(|m| m.family().1 == self.rows[i].index).map(|m| (i, *m))
                    })
                    .collect()
            } else {
                rows.iter().copied().zip(members.iter().copied()).collect()
            };
            for (i, res) in pairs {
                let row = &self.rows[i];
                let loc = res.loc(&self.device);
                if !row.loc.is_empty()
                    || res.kind == ResourceKind::Input && row.dir != PortDir::In
                    || self.owner_of_loc(loc, Some(i)).is_some()
                {
                    continue;
                }
                let row = &mut self.rows[i];
                row.loc = loc.to_string();
                if res.name == "clk" && row.period_ns.is_empty() {
                    row.period_ns = CLK_PERIOD_NS.to_string();
                }
                count += 1;
            }
        }
        count
    }

    /// The plan as UCF text.
    pub fn to_ucf(&self) -> String {
        self.render().text
    }

    pub fn render(&self) -> Rendered {
        let mut lines: Vec<(String, Option<usize>)> = vec![
            (
                format!(
                    "## Pin assignments for `{}` on the {} ({}), written by the Open Nexys I/O planner.",
                    self.top,
                    board::BOARD_NAME,
                    self.device.ise_part()
                ),
                None,
            ),
            (String::new(), None),
        ];
        let mut timespecs = Vec::new();
        let mut prev: Option<&PinRow> = None;
        for (i, row) in self.rows.iter().enumerate() {
            let mut attrs = Vec::new();
            let quoted = |k: &str, v: &str| Attr { key: k.into(), value: Some(v.to_string()) };
            if !row.loc.is_empty() {
                attrs.push(quoted("LOC", &row.loc));
            }
            for (k, v) in [("IOSTANDARD", &row.iostandard), ("DRIVE", &row.drive), ("SLEW", &row.slew)] {
                if !v.is_empty() {
                    attrs.push(quoted(k, v));
                }
            }
            if row.pull != Pull::None {
                attrs.push(Attr { key: row.pull.keyword().into(), value: None });
            }
            attrs.extend(row.extra.iter().cloned());
            let period = row.period_ns.trim();
            if attrs.is_empty() && period.is_empty() {
                continue;
            }
            // A blank line around each bus; single-bit ports stay together.
            if prev.is_some_and(|p: &PinRow| p.port != row.port && (p.index.is_some() || row.index.is_some()))
            {
                lines.push((String::new(), None));
            }
            prev = Some(row);
            if !attrs.is_empty() {
                let mut line = render_net(&row.net(), &attrs);
                line.push(';');
                if let Some(r) = self.resource_of(row) {
                    line = format!("{line:<40} # {}", r.label);
                }
                lines.push((line, Some(i)));
            }
            if !period.is_empty() {
                let tnm = row.tnm();
                lines.push((format!("NET \"{}\" TNM_NET = \"{tnm}\";", row.net()), Some(i)));
                timespecs.push((
                    format!("TIMESPEC \"TS_{tnm}\" = PERIOD \"{tnm}\" {period} ns HIGH 50%;"),
                    Some(i),
                ));
            }
        }
        if !timespecs.is_empty() {
            lines.push((String::new(), None));
            lines.extend(timespecs);
        }
        if !self.other.is_empty() {
            lines.push((String::new(), None));
            lines.extend(self.other.iter().map(|s| (format!("{s};"), None)));
        }
        let mut text = String::new();
        let mut line_rows = Vec::new();
        for (l, r) in lines {
            text.push_str(&l);
            text.push('\n');
            line_rows.push(r);
        }
        Rendered { text, line_rows }
    }

    /// Problems with the plan, from the same checks a build runs, each with the row it is
    /// about when there is one.
    pub fn check(&self, top: &Entity, opts: CheckOptions) -> Vec<(Option<usize>, Diagnostic)> {
        let rendered = self.render();
        let name = format!("{}.ucf", self.top);
        let (file, diags) = ucf::parse(&rendered.text);
        let row_at = |line: Option<usize>| {
            line.and_then(|l| rendered.line_rows.get(l.wrapping_sub(1)).copied().flatten())
        };
        let mut out: Vec<(Option<usize>, Diagnostic)> =
            diags.into_iter().map(|d| (row_at(d.line), d)).collect();
        for (i, row) in self.rows.iter().enumerate() {
            let p = row.period_ns.trim();
            if !p.is_empty() && !p.parse::<f64>().is_ok_and(|v| v > 0.0 && v.is_finite()) {
                out.push((
                    Some(i),
                    Diagnostic::error(format!("`{}`: clock period `{p}` is not a number of ns", row.net())),
                ));
            }
        }
        for d in check_constraints(&file, Path::new(&name), Some(top), &self.device, opts) {
            out.push((row_at(d.line).filter(|_| d.file.as_deref() == Some(Path::new(&name))), d));
        }
        out
    }
}

/// A plan for `top`, filled from the UCF at `ucf` when that file exists. Unassigned rows are
/// left for [`PinPlan::auto_assign`].
pub fn plan_from_file(
    top: &Entity,
    device: &Device,
    ucf: Option<&Path>,
) -> Result<(PinPlan, Option<ImportReport>), String> {
    let mut plan = PinPlan::new(top, device);
    let Some(path) = ucf.filter(|p| p.exists()) else { return Ok((plan, None)) };
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let (file, _) = ucf::parse(&String::from_utf8_lossy(&bytes));
    let report = plan.import_ucf(&file);
    Ok((plan, Some(report)))
}

/// `NET "name" K = "v" | FLAG` (no `;`).
fn render_net(name: &str, attrs: &[Attr]) -> String {
    let parts: Vec<String> = attrs
        .iter()
        .map(|a| match &a.value {
            Some(v) => format!("{} = \"{v}\"", a.key),
            None => a.key.clone(),
        })
        .collect();
    format!("NET \"{name}\" {}", parts.join(" | "))
}

/// `TIMESPEC "TS_x" = PERIOD "x" 20 ns HIGH 50%` -> (`x`, `20`). Periods in MHz are turned
/// into ns. `None` for anything else (other forms are kept verbatim).
fn parse_period_timespec(text: &str) -> Option<(String, String)> {
    let spaced = text.replace('=', " = ");
    let toks: Vec<&str> = spaced.split_whitespace().map(|t| t.trim_matches('"')).collect();
    if toks.len() < 6 || !toks[0].eq_ignore_ascii_case("TIMESPEC") || toks[2] != "=" {
        return None;
    }
    if !toks[3].eq_ignore_ascii_case("PERIOD") {
        return None;
    }
    let group = toks[4].to_string();
    // The value and unit may be glued together ("20ns").
    let (num, unit, rest) = match toks[5].find(|c: char| c.is_ascii_alphabetic()) {
        Some(p) => (&toks[5][..p], &toks[5][p..], &toks[6..]),
        None => (toks[5], *toks.get(6)?, toks.get(7..).unwrap_or(&[])),
    };
    let value: f64 = num.parse().ok().filter(|v: &f64| *v > 0.0)?;
    let ns = match unit.to_ascii_lowercase().as_str() {
        "ns" => value,
        "mhz" => 1000.0 / value,
        _ => return None,
    };
    let rest: Vec<String> = rest.iter().map(|t| t.to_ascii_uppercase()).collect();
    if !(rest.is_empty() || rest == ["HIGH", "50%"]) {
        return None;
    }
    let text = format!("{:.3}", ns);
    Some((group, text.trim_end_matches('0').trim_end_matches('.').to_string()))
}

/// The board resource family a port name suggests, if any.
pub fn family_for(port: &str) -> Option<&'static str> {
    let mut name = port.to_ascii_lowercase();
    for prefix in ["i_", "o_", "io_", "in_", "out_"] {
        if let Some(rest) = name.strip_prefix(prefix).filter(|r| !r.is_empty()) {
            name = rest.to_string();
            break;
        }
    }
    for suffix in ["_i", "_o", "_in", "_out", "_pin", "_pad"] {
        if let Some(rest) = name.strip_suffix(suffix).filter(|r| !r.is_empty()) {
            name = rest.to_string();
            break;
        }
    }
    let key: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    Some(match key.as_str() {
        "clk" | "clock" | "mclk" | "sysclk" | "sysclock" | "clkin" | "clk50" | "clk50mhz" | "osc" => "clk",
        "led" | "leds" | "ld" => "led",
        "sw" | "sws" | "switch" | "switches" => "sw",
        "btn" | "btns" | "button" | "buttons" | "pb" => "btn",
        "seg" | "segs" | "segment" | "segments" | "cathode" | "cathodes" => "seg",
        "an" | "anode" | "anodes" => "an",
        "dp" | "dot" => "dp",
        "vgared" | "red" | "vgar" => "vgaRed",
        "vgagreen" | "vgagrn" | "green" | "grn" | "vgag" => "vgaGreen",
        "vgablue" | "vgablu" | "blue" | "blu" | "vgab" => "vgaBlue",
        "hsync" | "hs" | "vgahsync" | "vgahs" => "Hsync",
        "vsync" | "vs" | "vgavsync" | "vgavs" => "Vsync",
        "rx" | "rxd" | "rsrx" | "uartrx" | "uartrxd" | "serialrx" => "RsRx",
        "tx" | "txd" | "rstx" | "uarttx" | "uarttxd" | "serialtx" => "RsTx",
        "ps2c" | "ps2clk" | "ps2clock" | "kbclk" => "PS2C",
        "ps2d" | "ps2data" | "kbdata" => "PS2D",
        "ja" => "JA",
        "jb" => "JB",
        "jc" => "JC",
        "jd" => "JD",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vhdl::scan_source;

    const PONG: &str = "entity pong is port(
        clk : in std_logic;
        btn : in std_logic_vector(3 downto 0);
        cpu, rst : in std_logic;
        vga_red, vga_grn : out std_logic_vector(2 downto 0);
        vga_blu : out std_logic_vector(2 downto 1);
        hsync, vsync : out std_logic;
        seg : out std_logic_vector(6 downto 0);
        dp : out std_logic;
        an : out std_logic_vector(3 downto 0);
        led : out std_logic_vector(7 downto 0));
    end pong;";

    fn entity(src: &str) -> Entity {
        scan_source(src, Path::new("top.vhd")).entities.remove(0)
    }

    #[test]
    fn expands_ports_to_bits() {
        let e = entity(PONG);
        let plan = PinPlan::new(&e, &Device::nexys2_500k());
        let nets: Vec<String> = plan.rows.iter().map(PinRow::net).collect();
        assert_eq!(&nets[..6], ["clk", "btn<0>", "btn<1>", "btn<2>", "btn<3>", "cpu"]);
        assert!(nets.contains(&"vga_blu<1>".to_string()) && !nets.contains(&"vga_blu<0>".to_string()));
        assert_eq!(plan.rows.len(), 1 + 4 + 2 + 3 + 3 + 2 + 2 + 7 + 1 + 4 + 8);
        let e = entity("entity t is port(a : in my_t; b : out std_logic); end t;");
        let plan = PinPlan::new(&e, &Device::nexys2_500k());
        assert_eq!(plan.unexpanded, ["a"]);
        assert_eq!(plan.rows.len(), 1);
    }

    #[test]
    fn auto_assign_by_name() {
        let e = entity(PONG);
        let mut plan = PinPlan::new(&e, &Device::nexys2_500k());
        let n = plan.auto_assign();
        let loc = |net: &str| plan.rows[plan.row_index(net).unwrap()].loc.clone();
        assert_eq!(loc("clk"), "B8");
        assert_eq!(plan.rows[0].period_ns, "20");
        assert_eq!(loc("btn<3>"), "H13");
        assert_eq!(loc("vga_grn<2>"), "P6");
        assert_eq!(loc("vga_blu<1>"), "U5");
        assert_eq!(loc("hsync"), "T4");
        assert_eq!(loc("seg<6>"), "H14");
        assert_eq!(loc("led<7>"), "R4");
        assert_eq!(loc("cpu"), "");
        assert_eq!(n, plan.rows.len() - 2);
        // The 1200K board wires LD4..LD7 elsewhere.
        plan.set_device(&Device::nexys2_1200k());
        assert_eq!(plan.rows[plan.row_index("led<7>").unwrap()].loc, "P4");
        assert_eq!(plan.rows[plan.row_index("led<0>").unwrap()].loc, "J14");
        let errors: Vec<_> = plan
            .check(&e, CheckOptions::default())
            .into_iter()
            .filter(|(_, d)| d.severity == crate::Severity::Error)
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn auto_assign_respects_direction_and_used_pins() {
        let e = entity(
            "entity t is port(sw : out std_logic; leds : out std_logic_vector(1 downto 0);
             o_led : out std_logic; red : out std_logic_vector(1 downto 0)); end t;",
        );
        let mut plan = PinPlan::new(&e, &Device::nexys2_500k());
        plan.auto_assign();
        let locs: Vec<&str> = plan.rows.iter().map(|r| r.loc.as_str()).collect();
        // sw is an output: never on a switch. o_led would take LD0, which leds<0> has.
        // red(1 downto 0) maps by position onto RED0, RED1.
        assert_eq!(locs, ["", "J14", "J15", "", "R9", "T8"]);
    }

    #[test]
    fn import_and_round_trip() {
        let e = entity(PONG);
        let text = r#"
NET "clk" LOC = "B8";
NET "clk" TNM_NET = "sys_clk";
TIMESPEC "TS_sys_clk" = PERIOD "sys_clk" 50 MHz HIGH 50%;
NET "btn<0>" LOC = "B18" | PULLDOWN;
NET "led" IOSTANDARD = LVCMOS33;
NET "led<0>" LOC = J14 | DRIVE = 8 | SLEW = fast | IOB = TRUE;
NET "sw<0>" LOC = "G18";
NET "internal" TNM_NET = "grp";
CONFIG VCCAUX = "3.3";
"#;
        let (file, diags) = ucf::parse(text);
        assert!(diags.is_empty(), "{diags:?}");
        let mut plan = PinPlan::new(&e, &Device::nexys2_500k());
        let report = plan.import_ucf(&file);
        assert_eq!(report.dropped, ["sw<0>"]);
        let clk = &plan.rows[0];
        assert_eq!((clk.loc.as_str(), clk.period_ns.as_str()), ("B8", "20"));
        assert!(clk.extra.is_empty(), "{:?}", clk.extra);
        assert_eq!(plan.rows[1].pull, Pull::Down);
        let led0 = &plan.rows[plan.row_index("led<0>").unwrap()];
        assert_eq!(
            (led0.iostandard.as_str(), led0.drive.as_str(), led0.slew.as_str()),
            ("LVCMOS33", "8", "FAST")
        );
        assert_eq!(led0.extra, [Attr { key: "IOB".into(), value: Some("TRUE".into()) }]);
        assert_eq!(plan.rows[plan.row_index("led<7>").unwrap()].iostandard, "LVCMOS33");
        assert_eq!(plan.other, ["NET \"internal\" TNM_NET = \"grp\"", "CONFIG VCCAUX = \"3.3\""]);

        let out = plan.to_ucf();
        assert!(out.contains("NET \"led<0>\" LOC = \"J14\" | IOSTANDARD = \"LVCMOS33\" | DRIVE = \"8\" | SLEW = \"FAST\" | IOB = \"TRUE\";"), "{out}");
        assert!(out.contains("TIMESPEC \"TS_clk\" = PERIOD \"clk\" 20 ns HIGH 50%;"), "{out}");
        assert!(out.contains("CONFIG VCCAUX = \"3.3\";"), "{out}");
        // Reading the output back gives the same plan.
        let (file, diags) = ucf::parse(&out);
        assert!(diags.is_empty(), "{diags:?}\n{out}");
        let mut again = PinPlan::new(&e, &Device::nexys2_500k());
        assert!(again.import_ucf(&file).dropped.is_empty());
        assert_eq!(again, plan);
    }

    #[test]
    fn unusual_timespec_is_kept() {
        let e = entity("entity t is port(clk : in std_logic); end t;");
        let text = "NET clk LOC=B8; NET clk TNM_NET=clk; TIMESPEC TS_clk = PERIOD clk 20 ns HIGH 50% INPUT_JITTER 1 ns;";
        let (file, _) = ucf::parse(text);
        let mut plan = PinPlan::new(&e, &Device::nexys2_500k());
        plan.import_ucf(&file);
        assert_eq!(plan.rows[0].period_ns, "");
        assert_eq!(plan.rows[0].extra, [Attr { key: "TNM_NET".into(), value: Some("clk".into()) }]);
        assert_eq!(plan.other.len(), 1);
    }

    #[test]
    fn check_points_at_rows() {
        let e =
            entity("entity t is port(clk : in std_logic; led : out std_logic_vector(1 downto 0)); end t;");
        let mut plan = PinPlan::new(&e, &Device::nexys2_500k());
        plan.rows[0].loc = "B8".into();
        plan.rows[1].loc = "B8".into();
        plan.rows[2].loc = "J15".into();
        plan.rows[2].period_ns = "fast".into();
        let problems = plan.check(&e, CheckOptions::default());
        let rows: Vec<Option<usize>> = problems.iter().map(|(r, _)| *r).collect();
        assert!(
            problems.iter().any(|(r, d)| *r == Some(1) && d.message.contains("pin B8 is assigned to both")),
            "{problems:?}"
        );
        assert!(rows.contains(&Some(2)), "{problems:?}");
    }

    #[test]
    fn timespec_parsing() {
        assert_eq!(
            parse_period_timespec("TIMESPEC \"TS_a\" = PERIOD \"a\" 20ns"),
            Some(("a".into(), "20".into()))
        );
        assert_eq!(
            parse_period_timespec("TIMESPEC TS_a=PERIOD a 12 MHz"),
            Some(("a".into(), "83.333".into()))
        );
        assert_eq!(parse_period_timespec("TIMESPEC TS_a = FROM a TO b 5 ns"), None);
    }
}
