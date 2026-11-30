//! Reader for Yosys' JSON netlist format (`write_json`).

use std::collections::BTreeMap;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Bit {
    Net(u32),
    Const(bool),
    /// `x` / `z`: undriven.
    Undef,
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub name: String,
    pub typ: String,
    pub params: BTreeMap<String, u64>,
    /// Parameters as written by Yosys (binary strings for wide values such as `INIT_00`).
    pub params_raw: BTreeMap<String, String>,
    pub conns: BTreeMap<String, Vec<Bit>>,
}

impl Cell {
    pub fn pin(&self, name: &str) -> Bit {
        self.conns.get(name).and_then(|v| v.first().copied()).unwrap_or(Bit::Undef)
    }
    pub fn param(&self, name: &str) -> u64 {
        self.params.get(name).copied().unwrap_or(0)
    }
    /// All bits of a pin (empty when unconnected).
    pub fn pins(&self, name: &str) -> Vec<Bit> {
        self.conns.get(name).cloned().unwrap_or_default()
    }
    /// A parameter as bits, LSB first, `width` long (missing bits are 0).
    pub fn param_bits(&self, name: &str, width: usize) -> Vec<bool> {
        let mut out = vec![false; width];
        if let Some(s) = self.params_raw.get(name) {
            if s.chars().all(|c| matches!(c, '0' | '1' | 'x' | 'z')) {
                for (i, c) in s.chars().rev().enumerate().take(width) {
                    out[i] = c == '1';
                }
            } else if let Ok(v) = s.trim().parse::<u64>() {
                for (i, b) in out.iter_mut().enumerate().take(64) {
                    *b = (v >> i) & 1 == 1;
                }
            }
        }
        out
    }
    /// A string parameter (`"WRITE_FIRST"`), upper-cased; Yosys stores strings verbatim.
    pub fn param_str(&self, name: &str) -> Option<String> {
        let s = self.params_raw.get(name)?;
        if !s.is_empty()
            && s.chars().all(|c| matches!(c, '0' | '1' | 'x' | 'z'))
            && s.len() >= 8
            && s.len() % 8 == 0
        {
            // A string that GHDL/Yosys encoded as bits (8 per character).
            let bytes: Vec<u8> = s
                .as_bytes()
                .chunks(8)
                .map(|ch| ch.iter().fold(0u8, |a, &c| (a << 1) | (c == b'1') as u8))
                .collect();
            if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
                return Some(String::from_utf8_lossy(&bytes).trim().to_ascii_uppercase());
            }
        }
        Some(s.trim().to_ascii_uppercase())
    }
    /// A real-valued parameter (`CLKIN_PERIOD = "20.0"`).
    pub fn param_f64(&self, name: &str) -> Option<f64> {
        let s = self.param_str(name)?;
        s.parse::<f64>().ok().or_else(|| self.params.get(name).map(|&v| v as f64))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortDir {
    Input,
    Output,
    InOut,
}

#[derive(Debug, Clone)]
pub struct PortBit {
    /// Name as used in UCF files: `clk`, `led<3>`.
    pub name: String,
    pub dir: PortDir,
    pub bit: Bit,
}

#[derive(Debug, Clone)]
pub struct Netlist {
    pub top: String,
    pub cells: Vec<Cell>,
    pub ports: Vec<PortBit>,
    /// Human-readable names for nets, from `netnames`.
    pub net_names: BTreeMap<u32, String>,
}

fn parse_bits(v: &Value) -> Vec<Bit> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|b| match b {
                    Value::Number(n) => Bit::Net(n.as_u64().unwrap_or(0) as u32),
                    Value::String(s) if s == "0" => Bit::Const(false),
                    Value::String(s) if s == "1" => Bit::Const(true),
                    _ => Bit::Undef,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Yosys writes parameters either as numbers or as binary strings (MSB first).
fn parse_param(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) if s.chars().all(|c| matches!(c, '0' | '1' | 'x' | 'z')) => {
            s.chars().fold(0u64, |acc, c| (acc << 1) | (c == '1') as u64)
        }
        Value::String(s) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

pub fn parse_yosys_json(text: &str, top: Option<&str>) -> Result<Netlist, String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("bad Yosys JSON: {e}"))?;
    let modules = root.get("modules").and_then(Value::as_object).ok_or("no modules in netlist")?;
    let (top_name, module) = match top {
        Some(t) => modules
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(t))
            .ok_or_else(|| format!("module {t} not in netlist"))?,
        None => modules
            .iter()
            .find(|(_, m)| {
                m.get("attributes").and_then(|a| a.get("top")).is_some_and(|v| parse_param(v) == 1)
            })
            .or_else(|| modules.iter().next())
            .ok_or("empty netlist")?,
    };

    let mut ports = Vec::new();
    if let Some(ps) = module.get("ports").and_then(Value::as_object) {
        for (name, p) in ps {
            let dir = match p.get("direction").and_then(Value::as_str) {
                Some("input") => PortDir::Input,
                Some("output") => PortDir::Output,
                _ => PortDir::InOut,
            };
            let bits = parse_bits(&p["bits"]);
            let offset = p.get("offset").map(parse_param).unwrap_or(0) as usize;
            let upto = p.get("upto").map(parse_param).unwrap_or(0) == 1;
            let n = bits.len();
            for (i, bit) in bits.into_iter().enumerate() {
                let name = if n == 1 && offset == 0 {
                    name.clone()
                } else {
                    let idx = if upto { offset + n - 1 - i } else { offset + i };
                    format!("{name}<{idx}>")
                };
                ports.push(PortBit { name, dir, bit });
            }
        }
    }

    let mut cells = Vec::new();
    if let Some(cs) = module.get("cells").and_then(Value::as_object) {
        for (name, c) in cs {
            let typ = c.get("type").and_then(Value::as_str).unwrap_or("").to_string();
            let pobj = c.get("parameters").and_then(Value::as_object);
            let params = pobj
                .map(|o| o.iter().map(|(k, v)| (k.clone(), parse_param(v))).collect())
                .unwrap_or_default();
            let params_raw = pobj
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| {
                            let s = match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            (k.clone(), s)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let conns = c
                .get("connections")
                .and_then(Value::as_object)
                .map(|o| o.iter().map(|(k, v)| (k.clone(), parse_bits(v))).collect())
                .unwrap_or_default();
            cells.push(Cell { name: name.clone(), typ, params, params_raw, conns });
        }
    }

    let mut net_names = BTreeMap::new();
    if let Some(ns) = module.get("netnames").and_then(Value::as_object) {
        for (name, n) in ns {
            let hidden = n.get("hide_name").map(parse_param).unwrap_or(0) == 1;
            let bits = parse_bits(&n["bits"]);
            for (i, b) in bits.iter().enumerate() {
                if let Bit::Net(id) = b {
                    let label = if bits.len() == 1 { name.clone() } else { format!("{name}[{i}]") };
                    if !hidden || !net_names.contains_key(id) {
                        net_names.insert(*id, label);
                    }
                }
            }
        }
    }
    Ok(Netlist { top: top_name.clone(), cells, ports, net_names })
}
