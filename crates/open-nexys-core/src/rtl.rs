//! RTL schematic: the design as written (adders, comparators, muxes, registers, submodule
//! instances) wired together, before it is mapped to LUTs and flip-flops.
//!
//! Yosys' `prep` writes the netlist ([`export`]); [`Netlist::parse`] reads it and
//! [`Schematic::layout`] places one module for drawing: module inputs on the left, outputs on
//! the right, cells in columns by signal flow (a layered layout with crossing reduction).
//! Wires that go back to an earlier column (register feedback) are marked so they can be
//! drawn as loops. [`Schematic::to_svg`] draws it without the GUI.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::backend::{BuildError, BuildEvent, ToolPaths};
use crate::project::Project;
use crate::runner::CancelToken;

/// Write the RTL netlist of `top` (`<out_dir>/rtl/<top>.rtl.json`) with the bundled Yosys.
pub fn export(
    project: &Project,
    tools: &ToolPaths,
    top: &str,
    cancel: &CancelToken,
    events: &mut dyn FnMut(BuildEvent),
) -> Result<PathBuf, BuildError> {
    crate::backend::open::OpenBackend::new(tools.clone()).export_rtl(project, top, cancel, events)
}

// --- netlist ------------------------------------------------------------------------------

/// One bit of a connection: a net, or a constant (`0`, `1`, `x`, `z`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Bit {
    Net(u64),
    Const(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Input,
    Output,
    Inout,
}

#[derive(Debug, Clone)]
pub struct Port {
    pub name: String,
    pub dir: Dir,
    /// LSB first.
    pub bits: Vec<Bit>,
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub name: String,
    /// `$add`, `$dff`, … or the module name of a submodule instance.
    pub kind: String,
    pub params: Vec<(String, String)>,
    /// `file:line`, when the frontend recorded it (Verilog does, GHDL does not).
    pub src: Option<String>,
    pub ports: Vec<Port>,
    /// Yosys made the name up (`$add$x.v:3$12`, `:11`).
    pub auto_name: bool,
}

#[derive(Debug, Clone)]
pub struct NetName {
    pub name: String,
    pub bits: Vec<Bit>,
    pub hidden: bool,
}

#[derive(Debug, Clone)]
pub struct Module {
    pub name: String,
    pub ports: Vec<Port>,
    pub cells: Vec<Cell>,
    pub nets: Vec<NetName>,
}

#[derive(Debug, Clone)]
pub struct Netlist {
    pub top: String,
    pub modules: BTreeMap<String, Module>,
    /// Readable names for the modules (see [`Netlist::name_modules`]).
    pub display: BTreeMap<String, String>,
}

/// `s32'00000000000000000000000000001100` → `12`; anything else as it is.
fn yosys_const(v: &str) -> String {
    let (signed, rest) = match v.strip_prefix('s') {
        Some(r) => (true, r),
        None => (false, v),
    };
    match rest.split_once('\'') {
        Some((w, bits))
            if w.chars().all(|c| c.is_ascii_digit())
                && !bits.is_empty()
                && bits.len() <= 64
                && bits.chars().all(|c| c == '0' || c == '1') =>
        {
            let n = u64::from_str_radix(bits, 2).unwrap_or(0);
            if signed && bits.starts_with('1') && bits.len() < 64 {
                (n as i64 - (1i64 << bits.len())).to_string()
            } else {
                n.to_string()
            }
        }
        _ => v.to_string(),
    }
}

/// A design entity for [`display_name`]: its name and its generics in declaration order.
pub type EntityNames = (String, Vec<String>);

/// A readable name for a module of the RTL netlist: Yosys' `$paramod\debounce\N=s32'…1100`
/// becomes `debounce (N=12)`; GHDL's `counter_Brtl_524_10` becomes `counter (MAX=524, W=10)`
/// when `counter` is one of the design's `entities` (generic names from it).
pub fn display_name(module: &str, entities: &[EntityNames]) -> String {
    if let Some(rest) = module.strip_prefix("$paramod") {
        // `$paramod\name\P=v\Q=w`, or `$paramod$<hash>\name` for long parameter lists.
        let mut parts = rest.split('\\').filter(|p| !p.is_empty() && !p.starts_with('$'));
        let Some(name) = parts.next() else { return module.to_string() };
        let params: Vec<String> = parts
            .map(|p| match p.split_once('=') {
                Some((k, v)) => format!("{k}={}", yosys_const(v)),
                None => p.to_string(),
            })
            .collect();
        return if params.is_empty() { name.to_string() } else { format!("{name} ({})", params.join(", ")) };
    }
    let lower = module.to_ascii_lowercase();
    for (e, gnames) in entities {
        let el = e.to_ascii_lowercase();
        // GHDL: <entity>_B<architecture>[_<generic values>]
        if let Some(rest) = lower.strip_prefix(&format!("{el}_b")) {
            let start = module.len() - rest.len();
            let values: Vec<&str> = module[start..].split('_').skip(1).filter(|g| !g.is_empty()).collect();
            // GHDL lists every generic's value, in order: name them when the counts agree
            // (an architecture name with `_` in it would shift them).
            let shown: Vec<String> = if values.len() == gnames.len() {
                gnames.iter().zip(&values).map(|(n, v)| format!("{n}={v}")).collect()
            } else {
                values.iter().map(|v| v.to_string()).collect()
            };
            return if shown.is_empty() { e.clone() } else { format!("{e} ({})", shown.join(", ")) };
        }
    }
    module.to_string()
}

fn bits(v: &Value) -> Vec<Bit> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|b| match b {
                    Value::Number(n) => Bit::Net(n.as_u64().unwrap_or(0)),
                    Value::String(s) => Bit::Const(s.chars().next().unwrap_or('x')),
                    _ => Bit::Const('x'),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn dir(s: Option<&str>) -> Dir {
    match s {
        Some("output") => Dir::Output,
        Some("inout") => Dir::Inout,
        _ => Dir::Input,
    }
}

/// Yosys writes integer parameters as 32-bit binary strings: show them as numbers.
fn param_value(v: &Value) -> String {
    match v {
        Value::String(s) if !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c == '0' || c == '1') => {
            u64::from_str_radix(s, 2).map(|n| n.to_string()).unwrap_or_else(|_| s.clone())
        }
        Value::String(s) => s.trim_end().to_string(),
        other => other.to_string(),
    }
}

/// `$dff$file.v:3$12` / `$auto$ghdl.cc:…` / `:11`: names nobody wrote.
fn is_auto_name(name: &str) -> bool {
    name.starts_with('$') || name.starts_with(':') || name.contains("$auto$")
}

/// A JSON object read in file order (serde_json's own map sorts its keys).
struct Ordered<T>(Vec<(String, T)>);

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Ordered(Vec::new())
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for Ordered<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for V<T> {
            type Value = Ordered<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> Result<Ordered<T>, A::Error> {
                let mut v = Vec::new();
                while let Some(e) = a.next_entry()? {
                    v.push(e);
                }
                Ok(Ordered(v))
            }
        }
        d.deserialize_map(V(std::marker::PhantomData))
    }
}

#[derive(serde::Deserialize)]
struct JFile {
    modules: Ordered<JModule>,
}

#[derive(serde::Deserialize)]
struct JModule {
    #[serde(default)]
    attributes: serde_json::Map<String, Value>,
    #[serde(default)]
    ports: Ordered<Value>,
    #[serde(default)]
    cells: Ordered<JCell>,
    #[serde(default)]
    netnames: Ordered<Value>,
}

#[derive(serde::Deserialize)]
struct JCell {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    hide_name: Option<u64>,
    #[serde(default)]
    parameters: Ordered<Value>,
    #[serde(default)]
    attributes: serde_json::Map<String, Value>,
    #[serde(default)]
    port_directions: serde_json::Map<String, Value>,
    #[serde(default)]
    connections: Ordered<Value>,
}

impl Netlist {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(json: &str) -> Result<Self, String> {
        let file: JFile = serde_json::from_str(json).map_err(|e| format!("RTL netlist: {e}"))?;
        let mut modules = BTreeMap::new();
        let mut top = None;
        for (name, m) in file.modules.0 {
            let attr = |k: &str| m.attributes.get(k);
            let is_top = attr("top").is_some_and(|t| {
                t.as_str().map_or(t.as_u64() == Some(1), |s| s.trim_start_matches('0') == "1")
            });
            if is_top {
                top = Some(name.clone());
            }
            if attr("blackbox").is_some() {
                continue;
            }
            // Declaration order, as Yosys writes them (the maps keep it).
            let ports = m
                .ports
                .0
                .into_iter()
                .map(|(pn, p)| Port {
                    name: pn,
                    dir: dir(p.get("direction").and_then(Value::as_str)),
                    bits: bits(&p["bits"]),
                })
                .collect();
            let cells = m
                .cells
                .0
                .into_iter()
                .map(|(cn, c)| {
                    let ports = c
                        .connections
                        .0
                        .into_iter()
                        .map(|(pn, b)| {
                            let d = c.port_directions.get(&pn).and_then(Value::as_str);
                            Port { dir: dir(d), bits: bits(&b), name: pn }
                        })
                        // A RAM read without a clock (`assign q = mem[a]`) has constant clock,
                        // enable and reset pins that mean nothing: leave them out.
                        .filter(|p: &Port| {
                            !(matches!(c.kind.as_str(), "$mem" | "$mem_v2")
                                && p.name.starts_with("RD_")
                                && !matches!(p.name.as_str(), "RD_ADDR" | "RD_DATA")
                                && p.bits.iter().all(|b| matches!(b, Bit::Const(_))))
                        })
                        .collect();
                    let src = c
                        .attributes
                        .get("src")
                        .and_then(Value::as_str)
                        .map(|s| s.split('|').next().unwrap_or(s).to_string());
                    Cell {
                        auto_name: is_auto_name(&cn) || c.hide_name == Some(1),
                        name: cn,
                        kind: c.kind,
                        params: c.parameters.0.iter().map(|(k, v)| (k.clone(), param_value(v))).collect(),
                        src,
                        ports,
                    }
                })
                .collect();
            let nets = m
                .netnames
                .0
                .into_iter()
                .map(|(nn, n)| NetName {
                    hidden: n.get("hide_name").and_then(Value::as_u64) == Some(1) || is_auto_name(&nn),
                    bits: bits(&n["bits"]),
                    name: nn,
                })
                .collect();
            modules.insert(name.clone(), Module { name, ports, cells, nets });
        }
        // Instance pins in the order the instantiated module declares its ports.
        let order: HashMap<String, Vec<String>> = modules
            .iter()
            .map(|(k, m)| (k.clone(), m.ports.iter().map(|p| p.name.clone()).collect()))
            .collect();
        for m in modules.values_mut() {
            for c in &mut m.cells {
                if let Some(o) = order.get(&c.kind) {
                    c.ports.sort_by_key(|p| o.iter().position(|n| *n == p.name).unwrap_or(usize::MAX));
                }
            }
        }
        let top = top
            .or_else(|| (modules.len() == 1).then(|| modules.keys().next().cloned()).flatten())
            .ok_or("RTL netlist: no top module")?;
        let display = modules.keys().map(|k| (k.clone(), display_name(k, &[]))).collect();
        Ok(Netlist { top, modules, display })
    }

    /// Give modules readable names, using the design's entity names to recognise GHDL's.
    pub fn name_modules(&mut self, entities: &[EntityNames]) {
        for k in self.modules.keys() {
            self.display.insert(k.clone(), display_name(k, entities));
        }
    }

    /// The readable name of a module (its own name if it has none).
    pub fn name_of<'a>(&'a self, module: &'a str) -> &'a str {
        self.display.get(module).map(String::as_str).unwrap_or(module)
    }

    /// A module by its name or its readable name.
    pub fn find(&self, name: &str) -> Option<&str> {
        self.modules
            .keys()
            .find(|k| k.as_str() == name)
            .or_else(|| self.modules.keys().find(|k| self.name_of(k).eq_ignore_ascii_case(name)))
            .or_else(|| {
                // `debounce` for `debounce (N=12)`, when there is only one of them.
                let mut it = self.modules.keys().filter(|k| {
                    self.name_of(k).split(" (").next().is_some_and(|b| b.eq_ignore_ascii_case(name))
                });
                let first = it.next();
                if it.next().is_some() {
                    None
                } else {
                    first
                }
            })
            .map(String::as_str)
    }
}

// --- schematic ----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Input,
    Output,
    Inout,
    /// A Yosys cell (`$add`, `$dff`, …).
    Cell,
    /// An instance of one of the design's modules (can be opened).
    Instance,
}

#[derive(Debug, Clone)]
pub struct Pin {
    pub name: String,
    pub width: usize,
    /// From the top of the node.
    pub dy: f32,
    /// Constant value tied to this input, e.g. `1`, `4'b0011`, or a pattern MSB first where
    /// `_` is a bit driven by a wire and `?` one driven by nothing (`10__`).
    pub constant: Option<String>,
    /// For outputs: the name of the signal on this pin (empty when unnamed).
    pub net: String,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub kind: NodeKind,
    /// What is drawn in the box: `+`, `MUX`, `DFF`, an instance name, a port name.
    pub title: String,
    /// Under the title: the instance's module, the cell's width, the port's width.
    pub subtitle: String,
    /// Tooltip lines.
    pub detail: Vec<String>,
    /// For [`NodeKind::Instance`]: the module it instantiates, when the netlist has it.
    pub module: Option<String>,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub inputs: Vec<Pin>,
    pub outputs: Vec<Pin>,
    /// Column (0 = module inputs).
    pub layer: usize,
}

#[derive(Debug, Clone)]
pub struct Wire {
    /// (node, output pin).
    pub from: (usize, usize),
    /// (node, input pin).
    pub to: (usize, usize),
    pub width: usize,
    /// Signal name, e.g. `count`, `sw[0]`, `count[7:4]`; empty when unnamed.
    pub label: String,
    /// Where it lands when it fills only part of the input pin, e.g. `[15:1]`; empty when it
    /// fills all of it.
    pub sink_bits: String,
    /// Goes back to an earlier column (a loop through a register).
    pub feedback: bool,
    /// Waypoints between the columns it crosses (forward wires that skip columns).
    pub via: Vec<(f32, f32)>,
    /// Drawn as a named stub at each end instead of a line: clocks, forward wires crossing more
    /// than six columns, long wires of nets that go to many places (they would cross the
    /// whole drawing), and wires between the bands of a wrapped design.
    pub stub: bool,
    /// A loop's lanes: the run up from its source column, the run into its sink's column,
    /// the run under the boxes. Nested: a wider loop runs further out and lower.
    pub lanes: (usize, usize, usize),
}

#[derive(Debug, Clone)]
pub struct Schematic {
    pub module: String,
    pub nodes: Vec<Node>,
    pub wires: Vec<Wire>,
    /// Bits driven by several outputs or by none, as sentences.
    pub warnings: Vec<String>,
    pub width: f32,
    pub height: f32,
    /// Left and right edge of each column.
    pub columns: Vec<(f32, f32)>,
    /// The band of each column: a very long design is wrapped into bands stacked top to
    /// bottom (band 0 first), joined by stubs.
    pub bands: Vec<usize>,
    /// Per column: where its loops' first lane runs on the right (going out), and on the
    /// left (coming in); further lanes are [`LANE`] apart, outwards.
    pub loop_x: Vec<(f32, f32)>,
}

/// (node, pin) of a schematic.
type PinRef = (usize, usize);

/// Layout units (pixels at zoom 1).
pub const PIN_SPACING: f32 = 18.0;
/// Space between the parallel runs of loops.
pub const LANE: f32 = 8.0;
/// Space between the bands of a wrapped design.
const BAND_GAP: f32 = 60.0;
/// Width of a character of the 9-unit label font, generously (proportional fonts vary).
pub const LABEL_PX: f32 = 5.6;
pub const HEADER: f32 = 34.0;
const COL_GAP: f32 = 110.0;
const ROW_GAP: f32 = 26.0;
const MARGIN: f32 = 30.0;

/// The symbol shown for a Yosys cell type.
pub fn cell_title(kind: &str) -> String {
    let t = match kind {
        "$add" => "+",
        "$sub" => "-",
        "$mul" => "*",
        "$div" | "$divfloor" => "/",
        "$mod" | "$modfloor" => "mod",
        "$pow" => "**",
        "$neg" => "negate",
        "$pos" => "buffer",
        "$and" => "AND",
        "$or" => "OR",
        "$xor" => "XOR",
        "$xnor" => "XNOR",
        "$not" => "NOT",
        "$logic_not" => "= 0",
        "$logic_and" => "&&",
        "$logic_or" => "||",
        "$reduce_and" => "AND (all bits)",
        "$reduce_or" | "$reduce_bool" => "OR (all bits)",
        "$reduce_xor" => "XOR (all bits)",
        "$reduce_xnor" => "XNOR (all bits)",
        "$eq" | "$eqx" => "=",
        "$ne" | "$nex" => "!=",
        "$lt" => "<",
        "$le" => "<=",
        "$gt" => ">",
        "$ge" => ">=",
        "$shl" | "$sshl" => "<<",
        "$shr" | "$sshr" => ">>",
        "$shift" | "$shiftx" => "shift",
        "$mux" => "MUX",
        "$pmux" => "MUX (parallel)",
        "$bmux" => "MUX (binary)",
        "$demux" => "DEMUX",
        "$dff" => "DFF",
        "$dffe" => "DFF + enable",
        "$adff" => "DFF + async reset",
        "$adffe" => "DFF + async reset + enable",
        "$sdff" => "DFF + sync reset",
        "$sdffe" | "$sdffce" => "DFF + sync reset + enable",
        "$dffsr" | "$dffsre" => "DFF + set/reset",
        "$aldff" | "$aldffe" => "DFF + async load",
        "$dlatch" | "$adlatch" | "$dlatchsr" => "LATCH",
        "$mem" | "$mem_v2" => "RAM",
        "$memrd" | "$memrd_v2" => "RAM read",
        "$memwr" | "$memwr_v2" => "RAM write",
        "$meminit" | "$meminit_v2" => "RAM init",
        "$lut" => "LUT",
        "$tribuf" => "tristate",
        "$alu" => "ALU",
        "$macc" | "$macc_v2" => "multiply-add",
        other => return other.trim_start_matches('$').to_string(),
    };
    t.to_string()
}

/// `count`, `count[3]`, `count[7:4]` for these bits, from the module's net names.
fn net_label(nets: &[NetName], bits: &[Bit]) -> String {
    if bits.is_empty() {
        return String::new();
    }
    let mut best: Option<(usize, String)> = None;
    for n in nets {
        let Some(start) = n.bits.iter().position(|b| *b == bits[0]) else { continue };
        if n.bits.len() < start + bits.len() || n.bits[start..start + bits.len()] != *bits {
            continue;
        }
        let label = if bits.len() == n.bits.len() {
            n.name.clone()
        } else if bits.len() == 1 {
            format!("{}[{start}]", n.name)
        } else {
            format!("{}[{}:{start}]", n.name, start + bits.len() - 1)
        };
        // Prefer names people wrote, then whole signals, then short names.
        let score =
            (n.hidden as usize) * 10_000 + (bits.len() != n.bits.len()) as usize * 1000 + n.name.len();
        if best.as_ref().is_none_or(|(s, _)| score < *s) {
            best = Some((score, if n.hidden { String::new() } else { label }));
        }
    }
    best.map(|(_, l)| l).unwrap_or_default()
}

/// `1`, `0`, `4'b0011` (MSB first), `x`; long ones short: `32'bx` (all the same, as Verilog
/// extends it), `16'h00C8` (only 0 and 1, more than 8 bits).
fn const_label(bits: &[char]) -> String {
    let n = bits.len();
    if n == 1 {
        return bits[0].to_string();
    }
    if n > 4 && bits.iter().all(|&c| c == bits[0]) && bits[0] != '1' {
        return format!("{n}'b{}", bits[0]);
    }
    if n > 8 && bits.iter().all(|&c| c == '0' || c == '1') {
        let hex: String = bits
            .chunks(4)
            .rev()
            .map(|d| {
                let v = d.iter().enumerate().fold(0u32, |a, (i, &c)| a | ((c == '1') as u32) << i);
                char::from_digit(v, 16).unwrap().to_ascii_uppercase()
            })
            .collect();
        return format!("{n}'h{hex}");
    }
    let s: String = bits.iter().rev().collect();
    format!("{n}'b{s}")
}

fn text_width(s: &str, px: f32) -> f32 {
    s.chars().count() as f32 * px
}

/// Tops for items stacked in this order, item `i` taking `size[i]` (height plus gap):
/// as close as possible to `desired` in the least-squares sense without overlapping and
/// not above `min` (pool-adjacent-violators on the positions minus the stacked sizes).
fn pack(desired: &[f32], size: &[f32], min: f32) -> Vec<f32> {
    let mut offset = Vec::with_capacity(size.len());
    let mut acc = 0.0;
    for s in size {
        offset.push(acc);
        acc += s;
    }
    // z_i = y_i - offset_i must not decrease: isotonic regression of desired_i - offset_i.
    let mut blocks: Vec<(f32, usize)> = Vec::new(); // (mean, count)
    for (d, o) in desired.iter().zip(&offset) {
        blocks.push((d - o, 1));
        while blocks.len() > 1 && blocks[blocks.len() - 2].0 > blocks[blocks.len() - 1].0 {
            let (m2, c2) = blocks.pop().unwrap();
            let (m1, c1) = blocks.pop().unwrap();
            blocks.push(((m1 * c1 as f32 + m2 * c2 as f32) / (c1 + c2) as f32, c1 + c2));
        }
    }
    let mut out = Vec::with_capacity(desired.len());
    for (m, c) in blocks {
        for _ in 0..c {
            let i = out.len();
            out.push(m.max(min - offset[0]) + offset[i]);
        }
    }
    out
}

/// A `$pmux` (from `case` / `with … select`) as one data input per case next to the select
/// bit that picks it, then the default: `case 0`, `when 0`, `case 1`, `when 1`, …, `else`.
/// Yosys packs them into one wide B and one S.
fn split_pmux(ports: &[Port]) -> Vec<Port> {
    let get = |n: &str| ports.iter().find(|p| p.name == n);
    let (Some(a), Some(b), Some(sel)) = (get("A"), get("B"), get("S")) else { return ports.to_vec() };
    let w = a.bits.len();
    if w == 0 || b.bits.len() != w * sel.bits.len() {
        return ports.to_vec();
    }
    let mut out = Vec::new();
    for (i, s_bit) in sel.bits.iter().enumerate() {
        out.push(Port {
            name: format!("case {i}"),
            dir: Dir::Input,
            bits: b.bits[i * w..(i + 1) * w].to_vec(),
        });
        out.push(Port { name: format!("when {i}"), dir: Dir::Input, bits: vec![*s_bit] });
    }
    out.push(Port { name: "else".into(), dir: Dir::Input, bits: a.bits.clone() });
    out.extend(ports.iter().filter(|p| !matches!(p.name.as_str(), "A" | "B" | "S")).cloned());
    out
}

impl Schematic {
    /// Lay out `module` of `nl`.
    pub fn layout(nl: &Netlist, module: &str) -> Result<Self, String> {
        let m = nl.modules.get(module).ok_or_else(|| format!("no module {module} in the RTL netlist"))?;
        let mut nodes: Vec<Node> = Vec::new();
        // Which (node, output pin) drives each net bit.
        let mut driver: HashMap<u64, (usize, usize)> = HashMap::new(); // bit → (node, output pin)
                                                                       // Input pins to connect: (node, pin, bits).
        let mut sinks: Vec<(usize, usize, Vec<Bit>)> = Vec::new();
        // Bits with two drivers: (bit, first, second).
        let mut conflicts: Vec<(u64, PinRef, PinRef)> = Vec::new();
        // The bits of every output pin, in pin order.
        let mut out_pin_bits: HashMap<(usize, usize), Vec<Bit>> = HashMap::new();

        let width_text = |w: usize| if w == 1 { String::new() } else { format!("{w} bits") };
        for p in &m.ports {
            let i = nodes.len();
            let w = p.bits.len();
            let (kind, ins, outs) = match p.dir {
                Dir::Input => (NodeKind::Input, vec![], vec![p.name.clone()]),
                Dir::Output => (NodeKind::Output, vec![p.name.clone()], vec![]),
                Dir::Inout => (NodeKind::Inout, vec![p.name.clone()], vec![p.name.clone()]),
            };
            let pin =
                |n: &String| Pin { name: n.clone(), width: w, dy: 0.0, constant: None, net: String::new() };
            nodes.push(Node {
                kind,
                title: p.name.clone(),
                subtitle: width_text(w),
                detail: vec![
                    format!(
                        "{} port {}",
                        match p.dir {
                            Dir::Input => "input",
                            Dir::Output => "output",
                            Dir::Inout => "inout",
                        },
                        p.name
                    ),
                    format!("{w} bit{}", if w == 1 { "" } else { "s" }),
                ],
                module: None,
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
                inputs: ins.iter().map(pin).collect(),
                outputs: outs.iter().map(pin).collect(),
                layer: 0,
            });
            if p.dir != Dir::Output {
                out_pin_bits.insert((i, 0), p.bits.clone());
                for b in &p.bits {
                    if let Bit::Net(n) = b {
                        if let Some(prev) = driver.insert(*n, (i, 0)) {
                            conflicts.push((*n, prev, (i, 0)));
                        }
                    }
                }
            }
            if p.dir != Dir::Input {
                sinks.push((i, 0, p.bits.clone()));
            }
        }
        for c in &m.cells {
            let i = nodes.len();
            // A module of the design (Yosys names parameterised ones `$paramod…`), or a
            // black box such as a vendor primitive.
            let instance = nl.modules.contains_key(&c.kind) || !c.kind.starts_with('$');
            let mut inputs = Vec::new();
            let mut outputs = Vec::new();
            // Data inputs first in a sensible order (A, B, S; D, CLK, EN, …), as Yosys names them.
            let mut ports: Vec<&Port> = c.ports.iter().collect();
            let rank = |n: &str| match n {
                "A" => 0,
                "B" => 1,
                "C" => 2,
                "S" => 3,
                "D" => 4,
                "EN" => 5,
                "SRST" | "ARST" | "CLR" | "SET" => 6,
                "CLK" => 7,
                _ => 8,
            };
            if !instance {
                ports.sort_by_key(|p| rank(&p.name));
            }
            let mut ports: Vec<Port> = ports.into_iter().cloned().collect();
            if c.kind == "$pmux" {
                ports = split_pmux(&ports);
            } else if c.kind == "$mux" {
                // Y = S ? B : A: name the data inputs by the select value that picks them.
                for p in &mut ports {
                    match p.name.as_str() {
                        "A" => p.name = "0".into(),
                        "B" => p.name = "1".into(),
                        _ => {}
                    }
                }
            }
            for p in &ports {
                let pin = Pin {
                    name: p.name.clone(),
                    width: p.bits.len(),
                    dy: 0.0,
                    constant: None,
                    net: String::new(),
                };
                if p.dir != Dir::Input {
                    let k = outputs.len();
                    out_pin_bits.insert((i, k), p.bits.clone());
                    for b in &p.bits {
                        if let Bit::Net(n) = b {
                            if let Some(prev) = driver.insert(*n, (i, k)) {
                                conflicts.push((*n, prev, (i, k)));
                            }
                        }
                    }
                    outputs.push(pin.clone());
                }
                if p.dir != Dir::Output {
                    // An inout pin is both: it drives the net and reads it.
                    sinks.push((i, inputs.len(), p.bits.clone()));
                    inputs.push(pin);
                }
            }
            let width = c.params.iter().find(|(k, _)| k == "WIDTH" || k == "Y_WIDTH").map(|(_, v)| v.clone());
            let (title, subtitle) = if instance {
                (c.name.clone(), nl.name_of(&c.kind).to_string())
            } else {
                let sub = match &width {
                    Some(w) if w != "1" => format!("{w} bits"),
                    _ => String::new(),
                };
                (cell_title(&c.kind), sub)
            };
            let mut detail = Vec::new();
            if instance {
                detail.push(format!("instance {} of {}", c.name, nl.name_of(&c.kind)));
                if !nl.modules.contains_key(&c.kind) {
                    detail.push(
                        "black box: its contents are not part of the design (e.g. a vendor primitive)".into(),
                    );
                }
            } else {
                detail.push(format!("{} ({})", cell_title(&c.kind), c.kind));
                match c.kind.as_str() {
                    "$pmux" => detail.push(
                        "Y = the case whose `when` input is 1 (at most one is), or `else` when none is"
                            .into(),
                    ),
                    "$mux" => detail.push("Y = input 1 when S is 1, input 0 when S is 0".into()),
                    "$logic_not" => detail.push("1 when the input is all zeros".into()),
                    "$reduce_or" | "$reduce_bool" => detail.push("1 when any input bit is 1".into()),
                    "$reduce_and" => detail.push("1 when every input bit is 1".into()),
                    _ => {}
                }
                if !c.auto_name {
                    detail.push(format!("name: {}", c.name));
                }
            }
            for (k, v) in &c.params {
                detail.push(format!("{k} = {v}"));
            }
            if let Some(s) = &c.src {
                detail.push(format!("source: {s}"));
            }
            nodes.push(Node {
                kind: if instance { NodeKind::Instance } else { NodeKind::Cell },
                title,
                subtitle,
                detail,
                module: (instance && nl.modules.contains_key(&c.kind)).then(|| c.kind.clone()),
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
                inputs,
                outputs,
                layer: 0,
            });
        }

        // Wires: one per (driver pin, sink pin), with the bits it carries.
        let mut wires: Vec<Wire> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let pin_name = |nodes: &[Node], (n, p): (usize, usize), out: bool| {
            let nd = &nodes[n];
            let pin = if out { &nd.outputs[p].name } else { &nd.inputs[p].name };
            match nd.kind {
                NodeKind::Cell | NodeKind::Instance => format!("{}.{pin}", nd.title),
                _ => nd.title.clone(),
            }
        };
        for (node, pin, bits) in &sinks {
            // (driver pin, the bits, where they land in this pin).
            let mut groups: Vec<(PinRef, Vec<Bit>, Vec<usize>)> = Vec::new();
            let mut pattern: Vec<char> = Vec::with_capacity(bits.len());
            let (mut consts, mut undriven) = (0usize, 0usize);
            for (k, b) in bits.iter().enumerate() {
                match b {
                    Bit::Net(n) => match driver.get(n) {
                        // An inout pin reading its own net: no wire to itself.
                        Some(&(dn, _)) if dn == *node && nodes[*node].kind == NodeKind::Inout => {
                            pattern.push('_')
                        }
                        Some(&(dn, dp)) => {
                            pattern.push('_');
                            match groups.iter_mut().find(|(d, _, _)| *d == (dn, dp)) {
                                Some((_, v, at)) => {
                                    v.push(*b);
                                    at.push(k);
                                }
                                None => groups.push(((dn, dp), vec![*b], vec![k])),
                            }
                        }
                        None => {
                            pattern.push('?');
                            undriven += 1;
                        }
                    },
                    Bit::Const(c) => {
                        pattern.push(*c);
                        consts += 1;
                    }
                }
            }
            if consts + undriven > 0 {
                let label =
                    if consts == bits.len() { const_label(&pattern) } else { pattern.iter().rev().collect() };
                nodes[*node].inputs[*pin].constant = Some(label);
            }
            if undriven > 0 {
                warnings.push(format!(
                    "{}: {undriven} of its {} bit{} driven by nothing",
                    pin_name(&nodes, (*node, *pin), false),
                    bits.len(),
                    if bits.len() == 1 { " is" } else { "s are" }
                ));
            }
            let width = bits.len();
            // A source whose bits land apart or out of order (`{a[3:0], .., a[7:4]}`) is
            // drawn as one wire per run of bits that stay together, each with its own label.
            let mut runs: Vec<(PinRef, Vec<Bit>, Vec<usize>)> = Vec::new();
            for (d, bs, at) in groups {
                // Where each bit sits in the driver's pin.
                let src = out_pin_bits.get(&d);
                let pos = |b: &Bit| src.and_then(|v| v.iter().position(|x| x == b));
                let mut cur: (Vec<Bit>, Vec<usize>) = (Vec::new(), Vec::new());
                for (b, k) in bs.into_iter().zip(at) {
                    let together = match (cur.0.last(), cur.1.last()) {
                        (Some(lb), Some(&lk)) => {
                            let repeat = cur.0.iter().all(|x| *x == b); // `{24{r[7]}}`: sign extension
                            let next = cur.0.len() == 1 || cur.0[0] != cur.0[1];
                            lk + 1 == k
                                && (repeat
                                    || next && matches!((pos(lb), pos(&b)), (Some(x), Some(y)) if x + 1 == y))
                        }
                        _ => true,
                    };
                    if !together {
                        runs.push((d, std::mem::take(&mut cur.0), std::mem::take(&mut cur.1)));
                    }
                    cur.0.push(b);
                    cur.1.push(k);
                }
                runs.push((d, cur.0, cur.1));
            }
            for ((dn, dp), bs, at) in runs {
                let sink_bits = if at.len() == width {
                    String::new()
                } else if at.len() == 1 {
                    format!("[{}]", at[0])
                } else {
                    // Runs are contiguous where they land.
                    format!("[{}:{}]", at[at.len() - 1], at[0])
                };
                // One bit repeated (`r[7] ×24`), else the bits' own name.
                let label = if bs.len() > 1 && bs.iter().all(|b| *b == bs[0]) {
                    let one = net_label(&m.nets, &bs[..1]);
                    if one.is_empty() {
                        one
                    } else {
                        format!("{one} ×{}", bs.len())
                    }
                } else {
                    net_label(&m.nets, &bs)
                };
                wires.push(Wire {
                    from: (dn, dp),
                    to: (*node, *pin),
                    width: bs.len(),
                    label,
                    sink_bits,
                    feedback: false,
                    via: Vec::new(),
                    stub: false,
                    lanes: (0, 0, 0),
                });
            }
        }
        // Each output pin's own signal name, drawn once at the pin.
        for ((n, p), bits) in &out_pin_bits {
            nodes[*n].outputs[*p].net = net_label(&m.nets, bits);
        }
        let mut seen = std::collections::HashSet::new();
        for (bit, a, b) in conflicts {
            if a != b && seen.insert((a, b)) {
                warnings.push(format!(
                    "{} and {} both drive the same signal ({}): only one is drawn",
                    pin_name(&nodes, a, true),
                    pin_name(&nodes, b, true),
                    Some(net_label(&m.nets, &[Bit::Net(bit)]))
                        .filter(|l| !l.is_empty())
                        .unwrap_or_else(|| "unnamed".into())
                ));
            }
        }

        let mut s = Schematic {
            module: module.to_string(),
            nodes,
            wires,
            warnings,
            width: 0.0,
            height: 0.0,
            columns: Vec::new(),
            bands: Vec::new(),
            loop_x: Vec::new(),
        };
        s.place();
        Ok(s)
    }

    fn place(&mut self) {
        let n = self.nodes.len();
        let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (wi, w) in self.wires.iter().enumerate() {
            succ[w.from.0].push(wi);
        }
        // Break cycles: depth-first from the inputs, an edge to a node on the stack is feedback.
        let order: Vec<usize> = (0..n)
            .filter(|&i| self.nodes[i].kind == NodeKind::Input)
            .chain((0..n).filter(|&i| self.nodes[i].kind != NodeKind::Input))
            .collect();
        let mut state = vec![0u8; n]; // 0 new, 1 on stack, 2 done
        let mut discovered: Vec<usize> = Vec::with_capacity(n);
        for &root in &order {
            if state[root] != 0 {
                continue;
            }
            let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
            state[root] = 1;
            discovered.push(root);
            while let Some(&mut (v, ref mut k)) = stack.last_mut() {
                if *k < succ[v].len() {
                    let wi = succ[v][*k];
                    *k += 1;
                    let t = self.wires[wi].to.0;
                    match state[t] {
                        0 => {
                            state[t] = 1;
                            discovered.push(t);
                            stack.push((t, 0));
                        }
                        1 => self.wires[wi].feedback = true,
                        _ => {}
                    }
                } else {
                    state[v] = 2;
                    stack.pop();
                }
            }
        }
        // Columns: longest path over the forward wires; outputs in a last column of their own.
        let mut layer = vec![0usize; n];
        let mut indeg = vec![0usize; n];
        for w in self.wires.iter().filter(|w| !w.feedback) {
            indeg[w.to.0] += 1;
        }
        let mut queue: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
        for i in 0..n {
            if self.nodes[i].kind != NodeKind::Input {
                layer[i] = 1;
            }
        }
        while let Some(v) = queue.pop() {
            for &wi in &succ[v] {
                let w = &self.wires[wi];
                if w.feedback {
                    continue;
                }
                let t = w.to.0;
                layer[t] = layer[t].max(layer[v] + 1);
                indeg[t] -= 1;
                if indeg[t] == 0 {
                    queue.push(t);
                }
            }
        }
        let last = (0..n)
            .filter(|&i| !matches!(self.nodes[i].kind, NodeKind::Output | NodeKind::Inout))
            .map(|i| layer[i])
            .max()
            .unwrap_or(0)
            + 1;
        for i in 0..n {
            if matches!(self.nodes[i].kind, NodeKind::Output | NodeKind::Inout) {
                layer[i] = last;
            }
            self.nodes[i].layer = layer[i];
        }

        self.size_nodes();
        self.bands = self.choose_bands(&layer, last);
        self.choose_stubs(&layer);

        // Wires that skip columns get a waypoint in each column they cross, ordered and placed
        // like a small node, so they bend through the gaps instead of running over boxes.
        // Items 0..n are the nodes, n.. the waypoints.
        let mut item_layer: Vec<usize> = layer.clone();
        let mut chains: Vec<Vec<usize>> = vec![Vec::new(); self.wires.len()];
        // Edges between items: (from, its anchor offset, to, its anchor offset), the offsets
        // being pin heights (0 for waypoints).
        let mut edges: Vec<(usize, f32, usize, f32)> = Vec::new();
        for (wi, w) in self.wires.iter().enumerate() {
            if w.feedback || w.stub {
                continue;
            }
            let (a, b) = (w.from.0, w.to.0);
            let mut prev = (a, self.nodes[a].outputs[w.from.1].dy);
            for l in layer[a] + 1..layer[b] {
                let d = item_layer.len();
                item_layer.push(l);
                chains[wi].push(d);
                edges.push((prev.0, prev.1, d, 0.0));
                prev = (d, 0.0);
            }
            edges.push((prev.0, prev.1, b, self.nodes[b].inputs[w.to.1].dy));
        }
        let items = item_layer.len();
        let heights: Vec<f32> = self.nodes.iter().map(|nd| nd.h).collect();
        let item_h = |i: usize| if i < n { heights[i] } else { 6.0 };
        let mut preds: Vec<Vec<(usize, f32, f32)>> = vec![Vec::new(); items];
        let mut succs: Vec<Vec<(usize, f32, f32)>> = vec![Vec::new(); items];
        for &(u, du, v, dv) in &edges {
            preds[v].push((u, du, dv));
            succs[u].push((v, dv, du));
        }

        // Order within each column: discovery order, then barycenter sweeps (a neighbour's
        // pin height counts, so wires to a box's upper pins come from above).
        let mut cols: Vec<Vec<usize>> = vec![Vec::new(); last + 1];
        let mut seen = vec![false; items];
        for &v in &discovered {
            cols[layer[v]].push(v);
            seen[v] = true;
        }
        for v in 0..items {
            if !seen[v] {
                cols[item_layer[v]].push(v);
            }
        }
        let mut pos = vec![0f32; items];
        for c in &cols {
            for (k, &v) in c.iter().enumerate() {
                pos[v] = k as f32;
            }
        }
        // A column of nothing but module ports keeps them in declaration order (the order
        // nodes were made in); the logic arranges itself around them.
        let port_col: Vec<bool> = cols
            .iter()
            .map(|c| {
                !c.is_empty()
                    && c.iter().all(|&v| {
                        v < n
                            && matches!(
                                self.nodes[v].kind,
                                NodeKind::Input | NodeKind::Output | NodeKind::Inout
                            )
                    })
            })
            .collect();
        for (l, c) in cols.iter_mut().enumerate() {
            if port_col[l] {
                c.sort_unstable();
                for (k, &v) in c.iter().enumerate() {
                    pos[v] = k as f32;
                }
            }
        }
        let frac = |i: usize, dy: f32| if i < n { dy / item_h(i).max(1.0) - 0.5 } else { 0.0 };
        for sweep in 0..12 {
            let down = sweep % 2 == 0;
            let range: Vec<usize> = if down { (1..=last).collect() } else { (0..last).rev().collect() };
            for l in range.into_iter().filter(|&l| !port_col[l]) {
                let mut keyed: Vec<(f32, usize)> = cols[l]
                    .iter()
                    .map(|&v| {
                        let nb = if down { &preds[v] } else { &succs[v] };
                        let key = if nb.is_empty() {
                            pos[v]
                        } else {
                            nb.iter().map(|&(u, du, _)| pos[u] + frac(u, du)).sum::<f32>() / nb.len() as f32
                        };
                        (key, v)
                    })
                    .collect();
                keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
                cols[l] = keyed.into_iter().map(|(_, v)| v).collect();
                for (k, &v) in cols[l].iter().enumerate() {
                    pos[v] = k as f32;
                }
            }
        }

        // Columns left to right, each as wide as its widest box; the gap after it fits the
        // longest name at its outputs plus the longest text at the next column's inputs.
        let (src_w, sink_w) = self.label_widths(&cols, n);
        // Loop lanes, nested: narrower loops first (inner, higher).
        let mut loops: Vec<usize> =
            (0..self.wires.len()).filter(|&i| self.wires[i].feedback && !self.wires[i].stub).collect();
        let span = |w: &Wire| layer[w.from.0].abs_diff(layer[w.to.0]);
        loops.sort_by_key(|&i| (span(&self.wires[i]), i));
        let mut outs = vec![0usize; cols.len()];
        let mut ins = vec![0usize; cols.len()];
        let mut unders = vec![0usize; cols.len()]; // by band
        for &i in &loops {
            let (a, b) = (layer[self.wires[i].from.0], layer[self.wires[i].to.0]);
            let band = self.bands[a];
            self.wires[i].lanes = (outs[a], ins[b], unders[band]);
            outs[a] += 1;
            ins[b] += 1;
            unders[band] += 1;
        }
        let mut loop_x = Vec::with_capacity(cols.len());
        let mut col_x = Vec::with_capacity(cols.len());
        let mut col_w = Vec::with_capacity(cols.len());
        // The first column of each band leaves room for the text at its inputs.
        let lead = |l: usize| sink_w[l] + if ins[l] > 0 { 8.0 + ins[l] as f32 * LANE } else { 0.0 };
        let mut x = MARGIN + if cols.is_empty() { 0.0 } else { lead(0) };
        let mut right_edge: f32 = 0.0;
        for (l, col) in cols.iter().enumerate() {
            let w = col.iter().filter(|&&v| v < n).map(|&v| self.nodes[v].w).fold(0.0, f32::max).max(20.0);
            if l > 0 && self.bands[l] != self.bands[l - 1] {
                x = MARGIN + lead(l); // a new band starts at the left again
            }
            col_x.push(x);
            // The names at the outputs of a band's last column stick out to the right, and
            // its loops turn beyond them.
            let out_lanes = outs[l] as f32 * LANE;
            right_edge = right_edge.max(x + w + src_w[l] + 8.0 + out_lanes);
            col_w.push(w);
            let next = sink_w.get(l + 1).copied().unwrap_or(0.0);
            let in_next = ins.get(l + 1).copied().unwrap_or(0) as f32 * LANE;
            // Loops run between the names on each side of the gap.
            loop_x.push((x + w + src_w[l] + 8.0, x - sink_w[l] - 8.0));
            x += w + COL_GAP.max(src_w[l] + next + 50.0 + out_lanes + in_next);
        }

        // Heights: each column packed as close as possible to where its neighbours' pins
        // want it (least squares, keeping the order and the gaps), sweeping right and left a
        // few times so the columns settle against each other.
        let gap = |v: usize| if v < n { ROW_GAP } else { 8.0 };
        let mut iy = vec![0f32; items];
        for col in &cols {
            let mut y = MARGIN;
            for &v in col {
                iy[v] = y;
                y += item_h(v) + gap(v);
            }
        }
        for pass in 0..8 {
            let right = pass % 2 == 0;
            let order: Vec<usize> =
                if right { (0..cols.len()).collect() } else { (0..cols.len()).rev().collect() };
            for l in order {
                let col = &cols[l];
                let desired: Vec<f32> = col
                    .iter()
                    .map(|&v| {
                        // The first pass only looks left; later ones both ways.
                        let mut w: Vec<f32> = preds[v].iter().map(|&(u, du, dv)| iy[u] + du - dv).collect();
                        if pass > 0 {
                            w.extend(succs[v].iter().map(|&(t, dt, dv)| iy[t] + dt - dv));
                        }
                        if w.is_empty() {
                            iy[v]
                        } else {
                            w.iter().sum::<f32>() / w.len() as f32
                        }
                    })
                    .collect();
                let heights: Vec<f32> = col.iter().map(|&v| item_h(v) + gap(v)).collect();
                for (k, y) in pack(&desired, &heights, MARGIN).into_iter().enumerate() {
                    iy[col[k]] = y;
                }
            }
        }
        // Bands top to bottom, each starting below the one before; the first at the margin.
        let nbands = self.bands.iter().max().map_or(1, |b| b + 1);
        let mut bottom = MARGIN - BAND_GAP;
        for (b, &under) in unders.iter().enumerate().take(nbands) {
            let in_band: Vec<usize> = (0..items).filter(|&v| self.bands[item_layer[v]] == b).collect();
            let top = in_band.iter().map(|&v| iy[v]).fold(f32::INFINITY, f32::min);
            if !top.is_finite() {
                continue;
            }
            let shift = bottom + BAND_GAP - top;
            let mut low: f32 = 0.0;
            for &v in &in_band {
                iy[v] += shift;
                low = low.max(iy[v] + item_h(v));
            }
            // Room for the loops under the band.
            bottom = low + if nbands > 1 { 14.0 + 6.0 * under as f32 } else { 0.0 };
        }

        let mut ix = vec![0f32; items];
        let mut height: f32 = 0.0;
        for (l, col) in cols.iter().enumerate() {
            let (x, w) = (col_x[l], col_w[l]);
            for &v in col {
                height = height.max(iy[v] + item_h(v) + gap(v));
                if v < n {
                    let node = &mut self.nodes[v];
                    node.y = iy[v];
                    node.x = match node.kind {
                        NodeKind::Input => x + w - node.w,
                        NodeKind::Output | NodeKind::Inout => x,
                        _ => x + (w - node.w) / 2.0,
                    };
                    ix[v] = node.x;
                } else {
                    ix[v] = x + w / 2.0;
                }
            }
        }
        self.columns = col_x.iter().zip(&col_w).map(|(&x, &w)| (x, x + w)).collect();
        // A waypoint is a straight run across its column, at its height.
        for (wi, chain) in chains.iter().enumerate() {
            self.wires[wi].via = chain
                .iter()
                .flat_map(|&d| {
                    let (l, r) = self.columns[item_layer[d]];
                    [(l, iy[d] + 3.0), (r, iy[d] + 3.0)]
                })
                .collect();
        }
        self.width = right_edge + MARGIN;
        let any_loop = self.wires.iter().any(|w| w.feedback && !w.stub);
        // Feedback wires loop under the design.
        self.loop_x = loop_x;
        self.height = height
            + MARGIN
            + if any_loop { 14.0 + 6.0 * unders.iter().max().copied().unwrap_or(0) as f32 } else { 0.0 };
    }

    /// Per column: the widest output-pin name and the widest input-pin text (constant, stub
    /// tick, names), in layout units, as [`LABEL_PX`] wide characters.
    fn label_widths(&self, cols: &[Vec<usize>], n: usize) -> (Vec<f32>, Vec<f32>) {
        let mut src = vec![0f32; cols.len()];
        let mut sink = vec![0f32; cols.len()];
        for (l, col) in cols.iter().enumerate() {
            for &v in col.iter().filter(|&&v| v < n) {
                for p in 0..self.nodes[v].outputs.len() {
                    src[l] = src[l].max(text_width(&self.source_label(v, p), LABEL_PX) + 18.0);
                }
                for p in 0..self.nodes[v].inputs.len() {
                    sink[l] = sink[l].max(self.sink_text_width(v, p));
                }
            }
        }
        (src, sink)
    }

    /// How far the text at an input pin reaches to the left of it.
    pub fn sink_text_width(&self, node: usize, pin: usize) -> f32 {
        let mut w = 4.0;
        if self.wires.iter().any(|x| x.to == (node, pin) && x.stub) {
            w += 13.0;
        }
        if let Some(c) = &self.nodes[node].inputs[pin].constant {
            w += text_width(c, LABEL_PX) + 6.0;
        }
        let l = self.sink_label(node, pin);
        if !l.is_empty() {
            w += text_width(&l, LABEL_PX);
        }
        w
    }

    /// Mark the wires drawn as stubs (see [`Wire::stub`]) and make sure they have a name.
    /// The band of each column (see [`Schematic::bands`]): one band unless the design is far
    /// wider than tall, then as many as make it about 16:10, cut at equal widths.
    fn choose_bands(&self, layer: &[usize], last: usize) -> Vec<usize> {
        let ncols = last + 1;
        let mut col_w = vec![0f32; ncols];
        let mut col_h = vec![0f32; ncols];
        for (i, nd) in self.nodes.iter().enumerate() {
            col_w[layer[i]] = col_w[layer[i]].max(nd.w);
            col_h[layer[i]] += nd.h + ROW_GAP;
        }
        let widths: Vec<f32> = col_w.iter().map(|w| w + COL_GAP).collect();
        let total: f32 = widths.iter().sum();
        let tall = col_h.iter().copied().fold(0.0, f32::max).max(300.0);
        if ncols < 12 || total < 2.5 * tall {
            return vec![0; ncols];
        }
        let n = ((total / (1.6 * tall)).sqrt().round() as usize).clamp(1, ncols / 4);
        let per = total / n as f32;
        let mut acc = 0.0;
        widths
            .iter()
            .map(|w| {
                let b = ((acc + w / 2.0) / per) as usize;
                acc += w;
                b.min(n - 1)
            })
            .collect()
    }

    fn choose_stubs(&mut self, layer: &[usize]) {
        let mut fanout: HashMap<(usize, usize), usize> = HashMap::new();
        for w in &self.wires {
            *fanout.entry(w.from).or_default() += 1;
        }
        // Unnamed sources get a unique name (`MUX#3.Y`): several `MUX.Y` stubs would be
        // ambiguous. The number is also in the box's tooltip.
        let mut nth: HashMap<String, usize> = HashMap::new();
        let mut ids: HashMap<usize, usize> = HashMap::new();
        for (i, nd) in self.nodes.iter().enumerate() {
            if nd.kind == NodeKind::Cell {
                let k = nth.entry(nd.title.clone()).or_default();
                *k += 1;
                ids.insert(i, *k);
            }
        }
        let mut tagged: Vec<usize> = Vec::new();
        for w in &mut self.wires {
            let span = layer[w.from.0].abs_diff(layer[w.to.0]);
            let other_band = self.bands[layer[w.from.0]] != self.bands[layer[w.to.0]];
            // Part of a pin: named at the pin (see `sink_label`), so it needs a name.
            let partial = !w.sink_bits.is_empty();
            if span <= 1 && !other_band && !partial {
                continue;
            }
            let clock = self.nodes[w.to.0].inputs[w.to.1].name.eq_ignore_ascii_case("clk");
            // Register loops are what an RTL view is for: they stay drawn (under the boxes)
            // unless the net is a clock or goes to many places.
            w.stub = (span > 1 || other_band)
                && (other_band || clock || fanout[&w.from] >= 4 || (span > 6 && !w.feedback));
            if (w.stub || partial) && w.label.is_empty() {
                let d = &self.nodes[w.from.0];
                let pin = &d.outputs[w.from.1].name;
                let id = ids.get(&w.from.0).copied().unwrap_or(0);
                w.label = match d.kind {
                    // A cell with one output needs no pin name: `=#3`, `MUX#13`.
                    NodeKind::Cell if d.outputs.len() == 1 => format!("{}#{id}", d.title),
                    NodeKind::Cell => format!("{}#{id}.{pin}", d.title),
                    NodeKind::Instance => format!("{}.{pin}", d.title),
                    _ => d.title.clone(),
                };
                tagged.push(w.from.0);
            }
        }
        tagged.sort_unstable();
        tagged.dedup();
        for i in tagged {
            if let Some(k) = ids.get(&i) {
                let tag = format!("named {}#{k} where its wires arrive", self.nodes[i].title);
                self.nodes[i].detail.insert(1, tag);
            }
        }
    }

    fn size_nodes(&mut self) {
        for node in &mut self.nodes {
            let pins = node.inputs.len().max(node.outputs.len()).max(1);
            let label_w = |p: &Pin| text_width(&p.name, 6.5) + if p.width > 1 { 14.0 } else { 0.0 };
            let in_w = node.inputs.iter().map(label_w).fold(0.0, f32::max);
            let out_w = node.outputs.iter().map(label_w).fold(0.0, f32::max);
            let title_w = text_width(&node.title, 7.5).max(text_width(&node.subtitle, 6.0));
            let port = matches!(node.kind, NodeKind::Input | NodeKind::Output | NodeKind::Inout);
            node.w = if port {
                title_w.max(40.0) + 24.0
            } else {
                (in_w + out_w + 16.0).max(title_w + 20.0).max(70.0)
            };
            node.h = if port { HEADER } else { HEADER + pins as f32 * PIN_SPACING };
            let first = if port { HEADER / 2.0 } else { HEADER + PIN_SPACING / 2.0 };
            for (k, p) in node.inputs.iter_mut().enumerate() {
                p.dy = first + k as f32 * PIN_SPACING;
            }
            for (k, p) in node.outputs.iter_mut().enumerate() {
                p.dy = first + k as f32 * PIN_SPACING;
            }
        }
    }

    /// The points a forward wire passes through: its start pin, its waypoints, its end pin.
    ///
    /// Consecutive points are joined by curves with horizontal ends; points at the same height
    /// make straight runs (out of the start's column, across columns, into the end's column),
    /// so wires bend only in the gaps between columns.
    pub fn wire_points(&self, w: &Wire) -> Vec<(f32, f32)> {
        let ((x0, y0), (x1, y1)) = self.wire_ends(w);
        let mut pts = vec![(x0, y0)];
        if let Some(&(_, r)) = self.columns.get(self.nodes[w.from.0].layer) {
            if r > x0 + 0.5 {
                pts.push((r, y0));
            }
        }
        pts.extend(w.via.iter().copied());
        if let Some(&(l, _)) = self.columns.get(self.nodes[w.to.0].layer) {
            if l < x1 - 0.5 {
                pts.push((l, y1));
            }
        }
        pts.push((x1, y1));
        pts
    }

    /// The name drawn once at an output pin: its signal, else (when only stubs leave it) the
    /// stubs' name, plus the width of a bus.
    pub fn source_label(&self, node: usize, pin: usize) -> String {
        let nd = &self.nodes[node];
        let p = &nd.outputs[pin];
        // An input port's box already shows its name and width; but a stub leaving it says
        // where its signal reappears (and how often), or it would look unconnected.
        if matches!(nd.kind, NodeKind::Input | NodeKind::Inout) && (p.net.is_empty() || p.net == nd.title) {
            let stubs = self.wires.iter().filter(|w| w.from == (node, pin) && w.stub).count();
            return match stubs {
                0 => String::new(),
                1 => nd.title.clone(),
                k => format!("{} ×{k}", nd.title),
            };
        }
        let name = if p.net.is_empty() {
            self.wires
                .iter()
                .find(|w| w.from == (node, pin) && w.stub)
                .map(|w| w.label.clone())
                .unwrap_or_default()
        } else {
            p.net.clone()
        };
        match (name.is_empty(), p.width > 1) {
            (true, true) => format!("/{}", p.width),
            (false, true) => format!("{name} /{}", p.width),
            _ => name,
        }
    }

    /// The text at an input pin, from the top bit down: each stub's name, each bus slice's name,
    /// and where each wire lands when it fills only part of the pin (`[15:1]: lfsr[14:0], [0]: x`).
    pub fn sink_label(&self, node: usize, pin: usize) -> String {
        let mut parts: Vec<(usize, String)> = self
            .wires
            .iter()
            .filter(|w| {
                // A slice of a bus (`r[7]`) is named where it arrives: the source shows `r`.
                let slice = !w.label.is_empty() && w.label != self.nodes[w.from.0].outputs[w.from.1].net;
                // `led[3]` arriving at bit 3 of the output port `led` says nothing new.
                let own = self.nodes[node].kind == NodeKind::Output
                    && !w.stub
                    && w.label == format!("{}{}", self.nodes[node].title, w.sink_bits);
                w.to == (node, pin) && !own && (w.stub || slice || !w.sink_bits.is_empty())
            })
            .map(|w| {
                let top = w
                    .sink_bits
                    .trim_matches(['[', ']'])
                    .split(':')
                    .next()
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(0);
                let name = if w.label.is_empty() { "?" } else { w.label.as_str() };
                let text = if w.sink_bits.is_empty() {
                    name.to_string()
                } else {
                    format!("{}: {name}", w.sink_bits)
                };
                (top, text)
            })
            .collect();
        parts.sort_by_key(|p| std::cmp::Reverse(p.0));
        parts.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join(", ")
    }

    /// Screen-independent wire geometry: start and end points (pin positions).
    pub fn wire_ends(&self, w: &Wire) -> ((f32, f32), (f32, f32)) {
        let a = &self.nodes[w.from.0];
        let b = &self.nodes[w.to.0];
        ((a.x + a.w, a.y + a.outputs[w.from.1].dy), (b.x, b.y + b.inputs[w.to.1].dy))
    }

    /// The polyline of a feedback wire: out to the right, down below both nodes, back left,
    /// up into the input, in its own lanes ([`Wire::lanes`]).
    pub fn feedback_path(&self, w: &Wire) -> Vec<(f32, f32)> {
        let ((x0, y0), (x1, y1)) = self.wire_ends(w);
        // Turn outside the whole column of each end: a wider box may share it.
        let col = |layer: usize| {
            self.nodes
                .iter()
                .filter(|n| n.layer == layer)
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(l, r), n| (l.min(n.x), r.max(n.x + n.w)))
        };
        let right = col(self.nodes[w.from.0].layer).1.max(x0);
        let left = col(self.nodes[w.to.0].layer).0.min(x1);
        let (lo_out, lo_in, lo_under) = w.lanes;
        let lane_x = |l: usize| self.loop_x.get(l).copied();
        let out = lane_x(self.nodes[w.from.0].layer).map_or(right + 14.0, |(o, _)| o.max(right + 8.0))
            + LANE * lo_out as f32;
        let inn = lane_x(self.nodes[w.to.0].layer).map_or(left - 14.0, |(_, i)| i.min(left - 8.0))
            - LANE * lo_in as f32;
        // The return run goes under every box between the two ends.
        let (lo, hi) = (out.min(inn), out.max(inn));
        let lowest = self
            .nodes
            .iter()
            .filter(|n| n.x < hi && n.x + n.w > lo)
            .filter(|n| self.bands.get(n.layer) == self.bands.get(self.nodes[w.from.0].layer))
            .map(|n| n.y + n.h)
            .fold(y0.max(y1), f32::max);
        let below = lowest + 14.0 + 6.0 * lo_under as f32;
        vec![(x0, y0), (out, y0), (out, below), (inn, below), (inn, y1), (x1, y1)]
    }

    /// The schematic as a standalone SVG picture.
    pub fn to_svg(&self) -> String {
        let mut o = String::new();
        let _ = writeln!(
            o,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"0 0 {w:.0} {h:.0}\" \
             font-family=\"sans-serif\" font-size=\"11\">",
            w = self.width,
            h = self.height
        );
        let _ = writeln!(o, "<rect width=\"100%\" height=\"100%\" fill=\"#fafafa\"/>");
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        const WIRE: &str = "#4a6fa5";
        for w in self.wires.iter().filter(|w| !w.stub) {
            let sw = if w.width > 1 { 2.2 } else { 1.0 };
            let ((x0, _), (x1, _)) = self.wire_ends(w);
            let pts = if w.feedback || x1 <= x0 { self.feedback_path(w) } else { self.wire_points(w) };
            let mut d = format!("M{:.1},{:.1}", pts[0].0, pts[0].1);
            if w.feedback || x1 <= x0 {
                for q in &pts[1..] {
                    let _ = write!(d, " L{:.1},{:.1}", q.0, q.1);
                }
            } else {
                for seg in pts.windows(2) {
                    let ((ax, ay), (bx, by)) = (seg[0], seg[1]);
                    let mx = (ax + bx) / 2.0;
                    let _ = write!(d, " C{mx:.1},{ay:.1} {mx:.1},{by:.1} {bx:.1},{by:.1}");
                }
            }
            let title = if w.label.is_empty() { format!("{} bits", w.width) } else { w.label.clone() };
            let _ = writeln!(
                o,
                "<path d=\"{d}\" fill=\"none\" stroke=\"{WIRE}\" stroke-width=\"{sw}\" data-net=\"{}.{}\" data-to=\"{}\"><title>{}</title></path>",
                w.from.0,
                w.from.1,
                w.to.0,
                esc(&title)
            );
        }
        for (i, n) in self.nodes.iter().enumerate() {
            let (fill, stroke) = match n.kind {
                NodeKind::Input | NodeKind::Output | NodeKind::Inout => ("#e3f3e6", "#2e8b57"),
                NodeKind::Instance => ("#efe6f8", "#7b4fa8"),
                NodeKind::Cell => ("#ffffff", "#555555"),
            };
            let _ = writeln!(
                o,
                "<g data-node=\"{i}\"{}><title>{}</title><rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"4\" fill=\"{fill}\" stroke=\"{stroke}\"/>",
                n.module.as_ref().map(|m| format!(" data-module=\"{}\" data-via=\"{}\"", esc(m).replace('"', "&quot;"), esc(&n.title))).unwrap_or_default(),
                esc(&n.detail.join("\n")),
                n.x,
                n.y,
                n.w,
                n.h
            );
            let cx = n.x + n.w / 2.0;
            let _ = writeln!(
                o,
                "<text x=\"{cx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-weight=\"bold\">{}</text>",
                n.y + 14.0,
                esc(&n.title)
            );
            if !n.subtitle.is_empty() {
                let _ = writeln!(o, "<text x=\"{cx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-size=\"9\" fill=\"#666\">{}</text>", n.y + 26.0, esc(&n.subtitle));
            }
            let boxed = matches!(n.kind, NodeKind::Cell | NodeKind::Instance);
            for (pi, p) in n.inputs.iter().enumerate() {
                let (x, y) = (n.x, n.y + p.dy);
                if boxed {
                    let _ = writeln!(
                        o,
                        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"9\">{}</text>",
                        x + 4.0,
                        y + 3.0,
                        esc(&p.name)
                    );
                }
                // Right to left from the pin: the constant, then wire names / stubs.
                let mut right = x - 4.0;
                if let Some(w) = self.wires.iter().find(|w| w.to == (i, pi) && w.stub) {
                    // A stub: clicking it jumps to the other ends of its net (`data-net`).
                    let _ = writeln!(
                        o,
                        "<path class=\"stub\" d=\"M{x:.1},{y:.1} h-14\" stroke=\"{WIRE}\" fill=\"none\" data-net=\"{}.{}\" data-to=\"{i}\"><title>{} (click: go to the other end)</title></path>",
                        w.from.0,
                        w.from.1,
                        esc(&w.label)
                    );
                    right = x - 17.0;
                }
                if let Some(c) = &p.constant {
                    let _ = writeln!(o, "<text x=\"{right:.1}\" y=\"{:.1}\" font-size=\"9\" text-anchor=\"end\" fill=\"#b05000\">{}</text>", y + 3.0, esc(c));
                    right -= text_width(c, LABEL_PX) + 6.0;
                }
                let label = self.sink_label(i, pi);
                if !label.is_empty() {
                    let _ = writeln!(o, "<text x=\"{right:.1}\" y=\"{:.1}\" font-size=\"9\" text-anchor=\"end\" fill=\"{WIRE}\">{}</text>", y + 3.0, esc(&label));
                }
            }
            for (pi, p) in n.outputs.iter().enumerate() {
                let (x, y) = (n.x + n.w, n.y + p.dy);
                if boxed {
                    let _ = writeln!(
                        o,
                        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"9\" text-anchor=\"end\">{}</text>",
                        x - 4.0,
                        y + 3.0,
                        esc(&p.name)
                    );
                }
                if let Some(w) = self.wires.iter().find(|w| w.from == (i, pi) && w.stub) {
                    let _ = writeln!(
                        o,
                        "<path class=\"stub\" d=\"M{x:.1},{y:.1} h14\" stroke=\"{WIRE}\" fill=\"none\" data-net=\"{i}.{pi}\" data-src=\"1\"><title>{} (click: go to where it arrives)</title></path>",
                        esc(&w.label)
                    );
                }
                let label = self.source_label(i, pi);
                if !label.is_empty() {
                    let _ = writeln!(
                        o,
                        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"9\" fill=\"{WIRE}\">{}</text>",
                        x + 4.0,
                        y - 4.0,
                        esc(&label)
                    );
                }
            }
            let _ = writeln!(o, "</g>");
        }
        o.push_str("</svg>\n");
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_constants_are_short() {
        let c = |s: &str| const_label(&s.chars().rev().collect::<Vec<_>>());
        assert_eq!(c("10"), "2'b10");
        assert_eq!(c("xxxxxxxxx"), "9'bx");
        assert_eq!(c("000000000"), "9'b0");
        assert_eq!(c("11111111"), "8'b11111111");
        assert_eq!(c("0000000011001000"), "16'h00C8");
        assert_eq!(c("101010101"), "9'h155");
        assert_eq!(c("1x0"), "3'b1x0");
    }

    /// `top`: a counter instance and `led = sw(0) ? c : c xor sw`; the counter: a register
    /// fed back through an adder and an enable mux. Trimmed from `yosys prep` output.
    const NETLIST: &str = r#"{"modules": {
      "cnt": {"attributes": {}, "ports": {
          "clk": {"direction": "input", "bits": [2]}, "en": {"direction": "input", "bits": [3]},
          "q": {"direction": "output", "bits": [4, 5, 6, 7]}},
        "cells": {
          ":11": {"hide_name": 0, "type": "$add", "parameters": {"A_WIDTH": "00000000000000000000000000000100"},
            "port_directions": {"A": "input", "B": "input", "Y": "output"},
            "connections": {"A": [4, 5, 6, 7], "B": ["1"], "Y": [8, 9, 10, 11]}},
          ":16": {"hide_name": 0, "type": "$mux", "parameters": {"WIDTH": "00000000000000000000000000000100"},
            "port_directions": {"A": "input", "B": "input", "S": "input", "Y": "output"},
            "connections": {"A": [4, 5, 6, 7], "B": [8, 9, 10, 11], "S": [3], "Y": [12, 13, 14, 15]}},
          ":17": {"hide_name": 0, "type": "$dff", "parameters": {"WIDTH": "00000000000000000000000000000100"},
            "port_directions": {"CLK": "input", "D": "input", "Q": "output"},
            "connections": {"CLK": [2], "D": [12, 13, 14, 15], "Q": [4, 5, 6, 7]}}},
        "netnames": {"r": {"hide_name": 0, "bits": [4, 5, 6, 7]}, "q": {"hide_name": 0, "bits": [4, 5, 6, 7]}}},
      "top": {"attributes": {"top": "00000000000000000000000000000001"}, "ports": {
          "clk": {"direction": "input", "bits": [2]}, "btn": {"direction": "input", "bits": [3]},
          "sw": {"direction": "input", "bits": [4, 5, 6, 7]}, "led": {"direction": "output", "bits": [8, 9, 10, 11]}},
        "cells": {
          ":3": {"hide_name": 0, "type": "$mux", "parameters": {"WIDTH": "00000000000000000000000000000100"},
            "port_directions": {"A": "input", "B": "input", "S": "input", "Y": "output"},
            "connections": {"A": [12, 13, 14, 15], "B": [16, 17, 18, 19], "S": [4], "Y": [8, 9, 10, 11]}},
          ":4": {"hide_name": 0, "type": "$xor", "parameters": {},
            "port_directions": {"A": "input", "B": "input", "Y": "output"},
            "connections": {"A": [16, 17, 18, 19], "B": [4, 5, 6, 7], "Y": [12, 13, 14, 15]}},
          "u0": {"hide_name": 0, "type": "cnt", "parameters": {},
            "port_directions": {"clk": "input", "en": "input", "q": "output"},
            "connections": {"clk": [2], "en": [3], "q": [16, 17, 18, 19]}}},
        "netnames": {"c": {"hide_name": 0, "bits": [16, 17, 18, 19]}, "sw": {"hide_name": 0, "bits": [4, 5, 6, 7]},
          "$auto$x": {"hide_name": 1, "bits": [12, 13, 14, 15]}}}}}"#;

    fn overlaps(a: &Node, b: &Node) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    /// No forward wire runs over a box other than its own two ends (sampled on its curves).
    fn wires_avoid_boxes(s: &Schematic) {
        for w in s.wires.iter().filter(|w| w.feedback && !w.stub) {
            // Loops: straight runs, sampled along each one.
            for seg in s.feedback_path(w).windows(2) {
                let ((ax, ay), (bx, by)) = (seg[0], seg[1]);
                for j in 1..20 {
                    let t = j as f32 / 20.0;
                    let (x, y) = (ax + (bx - ax) * t, ay + (by - ay) * t);
                    for (i, n) in s.nodes.iter().enumerate() {
                        if i == w.from.0 || i == w.to.0 {
                            continue;
                        }
                        let inside =
                            x > n.x + 1.0 && x < n.x + n.w - 1.0 && y > n.y + 1.0 && y < n.y + n.h - 1.0;
                        assert!(!inside, "loop {} runs over {}", w.label, n.title);
                    }
                }
            }
        }
        for w in s.wires.iter().filter(|w| !w.feedback && !w.stub) {
            let pts = s.wire_points(w);
            for seg in pts.windows(2) {
                let ((ax, ay), (bx, by)) = (seg[0], seg[1]);
                for k in 1..20 {
                    let t = k as f32 / 20.0;
                    // The cubic with horizontal tangents used for drawing.
                    let u = 1.0 - t;
                    let x = ax * (u * u * u + 3.0 * u * u * t) + bx * (3.0 * u * t * t + t * t * t);
                    let y = ay * (u * u * u + 3.0 * u * u * t) + by * (3.0 * u * t * t + t * t * t);
                    for (i, n) in s.nodes.iter().enumerate() {
                        if i == w.from.0 || i == w.to.0 {
                            continue;
                        }
                        let inside =
                            x > n.x + 1.0 && x < n.x + n.w - 1.0 && y > n.y + 1.0 && y < n.y + n.h - 1.0;
                        assert!(!inside, "wire {} runs over {}", w.label, n.title);
                    }
                }
            }
        }
    }

    #[test]
    fn clocks_and_long_fanout_are_stubs() {
        // A shift register d0 → d1 → d2 → d3 on one clock.
        let mut cells = Vec::new();
        for i in 0..4 {
            cells.push(format!(
                r#""d{i}": {{"type": "$dff", "parameters": {{}}, "port_directions": {{"CLK": "input", "D": "input", "Q": "output"}},
                   "connections": {{"CLK": [2], "D": [{}], "Q": [{}]}}}}"#,
                10 + i,
                11 + i
            ));
        }
        let json = format!(
            r#"{{"modules": {{"sr": {{"attributes": {{"top": 1}}, "ports": {{
                 "clk": {{"direction": "input", "bits": [2]}}, "d": {{"direction": "input", "bits": [10]}},
                 "q": {{"direction": "output", "bits": [14]}}}},
               "cells": {{{}}}, "netnames": {{"clk": {{"hide_name": 0, "bits": [2]}}}}}}}}}}"#,
            cells.join(",")
        );
        let nl = Netlist::parse(&json).unwrap();
        let s = Schematic::layout(&nl, "sr").unwrap();
        for w in &s.wires {
            let to_clk = s.nodes[w.to.0].inputs[w.to.1].name == "CLK";
            let span = s.nodes[w.to.0].layer - s.nodes[w.from.0].layer;
            assert_eq!(w.stub, to_clk && span > 1, "{w:?}");
            if w.stub {
                assert_eq!(w.label, "clk");
                assert!(w.via.is_empty());
            }
        }
        assert_eq!(s.wires.iter().filter(|w| w.stub).count(), 3);
        assert!(s.sink_label(s.wires.iter().find(|w| w.stub).unwrap().to.0, 1).contains("clk"));
    }

    #[test]
    fn parameterised_verilog_modules_are_submodules() {
        let json = r#"{"modules": {
          "$paramod\\pwm\\W=s32'00000000000000000000000000001000": {"attributes": {}, "ports": {
              "clk": {"direction": "input", "bits": [2]}, "out": {"direction": "output", "bits": [3]}},
            "cells": {}, "netnames": {}},
          "top": {"attributes": {"top": 1}, "ports": {
              "clk": {"direction": "input", "bits": [2]}, "led": {"direction": "output", "bits": [3]}},
            "cells": {"p": {"type": "$paramod\\pwm\\W=s32'00000000000000000000000000001000",
              "port_directions": {"clk": "input", "out": "output"}, "connections": {"clk": [2], "out": [3]}}},
            "netnames": {}}}}"#;
        let nl = Netlist::parse(json).unwrap();
        let s = Schematic::layout(&nl, "top").unwrap();
        let p = s.nodes.iter().find(|n| n.title == "p").unwrap();
        assert_eq!(p.kind, NodeKind::Instance);
        assert_eq!(p.subtitle, "pwm (W=8)");
        assert!(p.module.is_some());
    }

    #[test]
    fn readable_module_names() {
        assert_eq!(
            display_name("$paramod\\debounce\\N=s32'00000000000000000000000000001100", &[]),
            "debounce (N=12)"
        );
        assert_eq!(display_name("$paramod\\pwm\\W=32'1000\\INV=s4'1111", &[]), "pwm (W=8, INV=-1)");
        let ents: Vec<EntityNames> = vec![
            ("counter".into(), vec!["MAX".into(), "W".into()]),
            ("my_Bus".into(), vec![]),
            ("uart".into(), vec![]),
        ];
        assert_eq!(display_name("counter_Brtl_524_10", &ents), "counter (MAX=524, W=10)");
        // Generic names unknown: the values only.
        assert_eq!(display_name("uart_Brtl_434", &ents), "uart (434)");
        assert_eq!(display_name("pattern_Brtl", &[("pattern".into(), vec![])]), "pattern");
        // Not an entity of the design: left alone.
        assert_eq!(display_name("my_Bus", &ents), "my_Bus");
        assert_eq!(display_name("top", &ents), "top");
    }

    #[test]
    fn packing_keeps_order_and_gaps() {
        // Both want the same place: they share it around it.
        assert_eq!(pack(&[100.0, 100.0], &[20.0, 20.0], 0.0), vec![90.0, 110.0]);
        // Far enough apart: each gets its place.
        assert_eq!(pack(&[0.0, 100.0], &[20.0, 20.0], 0.0), vec![0.0, 100.0]);
        // Never above the margin.
        assert_eq!(pack(&[-50.0, -50.0], &[20.0, 20.0], 10.0), vec![10.0, 30.0]);
    }

    #[test]
    fn parses_hierarchy_and_params() {
        let nl = Netlist::parse(NETLIST).unwrap();
        assert_eq!(nl.top, "top");
        assert_eq!(nl.modules.len(), 2);
        let cnt = &nl.modules["cnt"];
        let add = cnt.cells.iter().find(|c| c.kind == "$add").unwrap();
        assert_eq!(add.params, vec![("A_WIDTH".into(), "4".into())]);
        assert!(add.auto_name);
    }

    #[test]
    fn top_schematic() {
        let nl = Netlist::parse(NETLIST).unwrap();
        let s = Schematic::layout(&nl, "top").unwrap();
        let find = |t: &str| s.nodes.iter().position(|n| n.title == t).unwrap();
        let (u0, mux, xor, led, sw) = (find("u0"), find("MUX"), find("XOR"), find("led"), find("sw"));
        assert_eq!(s.nodes[u0].module.as_deref(), Some("cnt"));
        // Flow: inputs → counter → xor → mux → led.
        assert!(s.nodes[sw].layer < s.nodes[u0].layer);
        assert!(s.nodes[u0].layer < s.nodes[xor].layer);
        assert!(s.nodes[xor].layer < s.nodes[mux].layer);
        assert!(s.nodes[mux].layer < s.nodes[led].layer);
        // The select is one bit of sw, labelled as such; the counter output carries its name.
        let sel = s.wires.iter().find(|w| w.to.0 == mux && s.nodes[mux].inputs[w.to.1].name == "S").unwrap();
        assert_eq!((sel.from.0, sel.width, sel.label.as_str()), (sw, 1, "sw[0]"));
        assert!(s.wires.iter().any(|w| w.from.0 == u0 && w.label == "c" && w.width == 4));
        assert!(s.wires.iter().all(|w| !w.feedback));
        for (i, a) in s.nodes.iter().enumerate() {
            for b in &s.nodes[i + 1..] {
                assert!(!overlaps(a, b), "{} overlaps {}", a.title, b.title);
            }
        }
        assert!(s.to_svg().contains("u0"));
        wires_avoid_boxes(&s);
    }

    #[test]
    fn register_loop_is_feedback() {
        let nl = Netlist::parse(NETLIST).unwrap();
        let s = Schematic::layout(&nl, "cnt").unwrap();
        let add = s.nodes.iter().position(|n| n.title == "+").unwrap();
        // B of the adder is the constant 1.
        assert_eq!(
            s.nodes[add].inputs.iter().find(|p| p.name == "B").unwrap().constant.as_deref(),
            Some("1")
        );
        // dff → add → mux → dff: exactly one wire of the loop goes backwards.
        let back: Vec<&Wire> = s.wires.iter().filter(|w| w.feedback).collect();
        assert_eq!(back.len(), 1, "{:?}", s.wires);
        for w in &s.wires {
            let forward = s.nodes[w.from.0].layer < s.nodes[w.to.0].layer;
            assert_eq!(forward, !w.feedback, "{w:?}");
        }
        // q → mux skips the adder's column: it bends around the adder.
        let skip = s
            .wires
            .iter()
            .find(|w| s.nodes[w.to.0].title == "MUX" && s.nodes[w.from.0].title == "DFF")
            .unwrap();
        assert_eq!(skip.via.len(), 2, "one straight run across the column");
        wires_avoid_boxes(&s);
    }
}
