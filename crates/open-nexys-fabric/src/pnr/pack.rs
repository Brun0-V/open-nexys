//! Packing: Xilinx primitives from Yosys → Spartan-3E slices, IOs and clocks.
//!
//! Supported primitives: `LUT1`..`LUT4`, `INV`, `BUF`, the `FD*` flip-flop family
//! (sync/async set/reset, clock enable), `IBUF`, `OBUF`, `BUFG`. Run Yosys'
//! `synth_xilinx -family xc3se` with `-nocarry -nowidelut -nobram -nolutram
//! -nosrl -nodsp` so that nothing else appears.

use std::collections::{BTreeMap, HashMap};

use super::netlist::{Bit, Cell, Netlist, PortDir};

pub type NetId = u32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lut {
    /// Nets on LUT pins 1..4 (`F1..F4` / `G1..G4`); `None` = unused.
    pub pins: [Option<NetId>; 4],
    /// Truth table indexed by `pin1 | pin2<<1 | pin3<<2 | pin4<<3`, independent of
    /// unused pins.
    pub table: u16,
    pub out: NetId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ff {
    /// `None` when D comes straight from the LUT of the same half.
    pub d: Option<NetId>,
    pub q: NetId,
    pub init: bool,
    pub srval: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ctrl {
    pub clk: NetId,
    pub ce: Option<NetId>,
    pub sr: Option<NetId>,
    pub sync: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Half {
    pub lut: Option<Lut>,
    pub ff: Option<Ff>,
}

impl Half {
    /// Does the LUT output need to leave the slice (other sinks than its own FF)?
    pub fn lut_out_routed(&self, sinks: &HashMap<NetId, usize>) -> Option<NetId> {
        let lut = self.lut.as_ref()?;
        let own = usize::from(self.ff.as_ref().is_some_and(|f| f.d.is_none()));
        (sinks.get(&lut.out).copied().unwrap_or(0) > own).then_some(lut.out)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Slice {
    pub name: String,
    /// [F/X half, G/Y half]
    pub halves: [Option<Half>; 2],
    pub ctrl: Option<Ctrl>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoKind {
    Input,
    Output,
}

#[derive(Debug, Clone)]
pub struct Io {
    pub port: String,
    pub kind: IoKind,
    pub net: NetId,
}

#[derive(Debug, Clone)]
pub struct Clock {
    /// Input port feeding the BUFG (must be on a global clock pin).
    pub port: String,
    pub net: NetId,
}

#[derive(Debug, Default)]
pub struct Packed {
    pub slices: Vec<Slice>,
    pub ios: Vec<Io>,
    pub clocks: Vec<Clock>,
    /// Number of sinks per net (cell inputs + output ports).
    pub sinks: HashMap<NetId, usize>,
    pub net_names: BTreeMap<u32, String>,
}

struct Ctx {
    next_net: NetId,
}

impl Ctx {
    fn fresh(&mut self) -> NetId {
        self.next_net += 1;
        self.next_net
    }
}

fn net_of(b: Bit, what: &str) -> Result<NetId, String> {
    match b {
        Bit::Net(n) => Ok(n),
        Bit::Const(_) => Err(format!("{what} is tied to a constant, which is not supported yet")),
        Bit::Undef => Err(format!("{what} is unconnected")),
    }
}

/// Build the 16-entry table of a k-input LUT, folding constant inputs into it.
fn lut_table(init: u64, inputs: &[Bit]) -> u16 {
    let mut table = 0u16;
    for i in 0..16u32 {
        let mut idx = 0u64;
        for (k, b) in inputs.iter().enumerate() {
            let v = match b {
                Bit::Const(c) => *c,
                _ => (i >> k) & 1 == 1,
            };
            idx |= (v as u64) << k;
        }
        if (init >> idx) & 1 == 1 {
            table |= 1 << i;
        }
    }
    table
}

fn make_lut(inputs: &[Bit], init: u64, out: NetId) -> Lut {
    let mut pins = [None; 4];
    for (k, b) in inputs.iter().enumerate() {
        if let Bit::Net(n) = b {
            pins[k] = Some(*n);
        }
    }
    Lut { pins, table: lut_table(init, inputs), out }
}

pub fn pack(nl: &Netlist) -> Result<Packed, String> {
    let mut ctx = Ctx {
        next_net: nl
            .cells
            .iter()
            .flat_map(|c| c.conns.values().flatten())
            .chain(nl.ports.iter().map(|p| &p.bit))
            .filter_map(|b| if let Bit::Net(n) = b { Some(*n) } else { None })
            .max()
            .unwrap_or(0),
    };
    let mut p = Packed { net_names: nl.net_names.clone(), ..Default::default() };

    let port_of_net: HashMap<NetId, &str> = nl
        .ports
        .iter()
        .filter_map(|pb| if let Bit::Net(n) = pb.bit { Some((n, pb.name.as_str())) } else { None })
        .collect();

    // --- IO buffers and clocks -------------------------------------------------------
    let mut ibuf_of_net: HashMap<NetId, &Cell> = HashMap::new();
    for c in nl.cells.iter().filter(|c| c.typ == "IBUF" || c.typ == "IBUFG") {
        let o = net_of(c.pin("O"), &format!("{}.O", c.name))?;
        ibuf_of_net.insert(o, c);
    }
    let mut clock_ibufs: Vec<NetId> = Vec::new();
    for c in nl.cells.iter().filter(|c| c.typ == "BUFG" || c.typ == "BUFGP") {
        let i = net_of(c.pin("I"), &format!("{}.I", c.name))?;
        let o = net_of(c.pin("O"), &format!("{}.O", c.name))?;
        let port = if let Some(ib) = ibuf_of_net.get(&i) {
            let pi = net_of(ib.pin("I"), &format!("{}.I", ib.name))?;
            clock_ibufs.push(i);
            port_of_net.get(&pi).copied()
        } else {
            port_of_net.get(&i).copied()
        };
        let port = port.ok_or_else(|| {
            format!(
                "clock buffer {} is not fed by an input pin; only pin-driven clocks are supported",
                c.name
            )
        })?;
        p.clocks.push(Clock { port: port.to_string(), net: o });
    }

    // --- sink counts -----------------------------------------------------------------
    let mut sinks: HashMap<NetId, usize> = HashMap::new();
    for c in &nl.cells {
        for (pin, bits) in &c.conns {
            let is_output = matches!(pin.as_str(), "O" | "Q");
            if is_output {
                continue;
            }
            for b in bits {
                if let Bit::Net(n) = b {
                    *sinks.entry(*n).or_default() += 1;
                }
            }
        }
    }
    for c in &clock_ibufs {
        // IBUF -> BUFG uses the dedicated clock pad path, not general routing.
        if sinks.get(c).copied().unwrap_or(0) > 1 {
            return Err("a clock input also drives logic directly; not supported yet".into());
        }
        sinks.remove(c);
    }

    for c in nl.cells.iter().filter(|c| c.typ == "IBUF" || c.typ == "IBUFG") {
        let o = net_of(c.pin("O"), &format!("{}.O", c.name))?;
        if clock_ibufs.contains(&o) {
            continue;
        }
        let i = net_of(c.pin("I"), &format!("{}.I", c.name))?;
        let port =
            port_of_net.get(&i).ok_or_else(|| format!("{} is not connected to a top-level port", c.name))?;
        p.ios.push(Io { port: port.to_string(), kind: IoKind::Input, net: o });
    }

    // --- logic -----------------------------------------------------------------------
    let mut luts: Vec<Lut> = Vec::new();
    let mut ffs: Vec<(Ff, Ctrl)> = Vec::new();
    let mut unsupported: BTreeMap<String, usize> = BTreeMap::new();

    for c in nl.cells.iter().filter(|c| c.typ == "OBUF") {
        let o = net_of(c.pin("O"), &format!("{}.O", c.name))?;
        let port =
            port_of_net.get(&o).ok_or_else(|| format!("{} is not connected to a top-level port", c.name))?;
        let net = match c.pin("I") {
            Bit::Net(n) => n,
            Bit::Const(v) => {
                let n = ctx.fresh();
                luts.push(Lut { pins: [None; 4], table: if v { 0xffff } else { 0 }, out: n });
                *sinks.entry(n).or_default() += 1;
                n
            }
            Bit::Undef => return Err(format!("{}.I is unconnected", c.name)),
        };
        p.ios.push(Io { port: port.to_string(), kind: IoKind::Output, net });
    }

    for c in &nl.cells {
        let t = c.typ.as_str();
        match t {
            "IBUF" | "IBUFG" | "OBUF" | "BUFG" | "BUFGP" => {}
            // Hierarchy markers left by `flatten`.
            "$scopeinfo" => {}
            "LUT1" | "LUT2" | "LUT3" | "LUT4" => {
                let k = (t.as_bytes()[3] - b'0') as usize;
                let inputs: Vec<Bit> = (0..k).map(|i| c.pin(&format!("I{i}"))).collect();
                let out = net_of(c.pin("O"), &format!("{}.O", c.name))?;
                luts.push(make_lut(&inputs, c.param("INIT"), out));
            }
            "INV" | "BUF" => {
                let out = net_of(c.pin("O"), &format!("{}.O", c.name))?;
                let init = if t == "INV" { 0b01 } else { 0b10 };
                luts.push(make_lut(&[c.pin("I")], init, out));
            }
            "VCC" | "GND" => {
                let out = net_of(c.pin(if t == "VCC" { "P" } else { "G" }), &c.name)?;
                luts.push(Lut { pins: [None; 4], table: if t == "VCC" { 0xffff } else { 0 }, out });
            }
            _ if t.starts_with("FD") => {
                let (sr_pin, sync, srval) = match t {
                    "FD" | "FDE" => (None, true, false),
                    "FDR" | "FDRE" => (Some("R"), true, false),
                    "FDS" | "FDSE" => (Some("S"), true, true),
                    "FDC" | "FDCE" => (Some("CLR"), false, false),
                    "FDP" | "FDPE" => (Some("PRE"), false, true),
                    _ => {
                        *unsupported.entry(t.to_string()).or_default() += 1;
                        continue;
                    }
                };
                let clk = net_of(c.pin("C"), &format!("{}.C", c.name))?;
                let ce = match c.pin("CE") {
                    Bit::Net(n) => Some(n),
                    Bit::Const(true) | Bit::Undef => None,
                    Bit::Const(false) => return Err(format!("{}: clock enable tied to 0", c.name)),
                };
                let sr = match sr_pin.map(|s| c.pin(s)) {
                    Some(Bit::Net(n)) => Some(n),
                    Some(Bit::Const(true)) => return Err(format!("{}: set/reset tied to 1", c.name)),
                    _ => None,
                };
                let q = net_of(c.pin("Q"), &format!("{}.Q", c.name))?;
                let d = match c.pin("D") {
                    Bit::Net(n) => n,
                    Bit::Const(v) => {
                        let n = ctx.fresh();
                        luts.push(Lut { pins: [None; 4], table: if v { 0xffff } else { 0 }, out: n });
                        *sinks.entry(n).or_default() += 1;
                        n
                    }
                    Bit::Undef => return Err(format!("{}.D is unconnected", c.name)),
                };
                let init = c.params.get("INIT").copied().unwrap_or(srval as u64) & 1 == 1;
                ffs.push((
                    Ff { d: Some(d), q, init, srval },
                    Ctrl { clk, ce, sr, sync: sync || sr.is_none() },
                ));
            }
            _ => *unsupported.entry(t.to_string()).or_default() += 1,
        }
    }
    if !unsupported.is_empty() {
        let list: Vec<String> = unsupported.iter().map(|(t, n)| format!("{t} x{n}")).collect();
        let mut hint = String::from(" Build this design with the ISE backend for now.");
        if unsupported.keys().any(|t| t.starts_with("DCM")) {
            hint.push_str(" (DCM clock generators are not supported by the open backend yet.)");
        }
        if unsupported.keys().any(|t| t.starts_with("RAMB")) {
            hint.push_str(
                " (Instantiated block RAMs are not supported yet; inferred memories are built from logic.)",
            );
        }
        return Err(format!(
            "the open backend cannot place these primitives yet: {}.{hint}",
            list.join(", ")
        ));
    }

    // --- pair FFs with the LUT that drives their D input --------------------------------
    let mut lut_by_out: HashMap<NetId, usize> = luts.iter().enumerate().map(|(i, l)| (l.out, i)).collect();
    let mut halves: Vec<(Half, Option<Ctrl>)> = Vec::new();
    for (mut ff, ctrl) in ffs {
        let d = ff.d.unwrap();
        let lut = lut_by_out.remove(&d).map(|i| luts[i].clone());
        if lut.is_some() {
            ff.d = None;
            // The LUT -> FF connection is internal to the slice.
            if let Some(s) = sinks.get_mut(&d) {
                *s -= 1;
            }
        }
        halves.push((Half { lut, ff: Some(ff) }, Some(ctrl)));
    }
    let mut lone: Vec<usize> = lut_by_out.into_values().collect();
    lone.sort();
    for i in lone {
        halves.push((Half { lut: Some(luts[i].clone()), ff: None }, None));
    }
    // Restore the sink count of LUT outputs used internally, for `lut_out_routed`.
    for (h, _) in &halves {
        if let (Some(l), Some(f)) = (&h.lut, &h.ff) {
            if f.d.is_none() {
                *sinks.entry(l.out).or_default() += 1;
            }
        }
    }

    // --- halves -> slices (FF halves must share clock/CE/SR) ---------------------------
    let mut by_ctrl: BTreeMap<Ctrl, Vec<Half>> = BTreeMap::new();
    let mut lut_only: Vec<Half> = Vec::new();
    for (h, ctrl) in halves {
        match ctrl {
            Some(c) => by_ctrl.entry(c).or_default().push(h),
            None => lut_only.push(h),
        }
    }
    for (ctrl, hs) in by_ctrl {
        let mut it = hs.into_iter();
        while let Some(a) = it.next() {
            let b = it.next();
            let n = p.slices.len();
            p.slices.push(Slice { name: format!("slice{n}"), halves: [Some(a), b], ctrl: Some(ctrl) });
        }
    }
    // Fill the free G halves first, then make LUT-only slices.
    let mut lut_only = lut_only.into_iter();
    for s in p.slices.iter_mut() {
        if s.halves[1].is_none() {
            if let Some(h) = lut_only.next() {
                s.halves[1] = Some(h);
            }
        }
    }
    let rest: Vec<Half> = lut_only.collect();
    for pair in rest.chunks(2) {
        let n = p.slices.len();
        p.slices.push(Slice {
            name: format!("slice{n}"),
            halves: [Some(pair[0].clone()), pair.get(1).cloned()],
            ctrl: None,
        });
    }

    // Output ports count as sinks.
    for io in &p.ios {
        if io.kind == IoKind::Output {
            *sinks.entry(io.net).or_default() += 1;
        }
    }
    p.sinks = sinks;
    let _ = PortDir::Input;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lut_tables() {
        // LUT2 XOR on pins 1,2 -> 0110 repeated.
        assert_eq!(lut_table(0b0110, &[Bit::Net(1), Bit::Net(2)]), 0x6666);
        // INV of pin 1.
        assert_eq!(lut_table(0b01, &[Bit::Net(1)]), 0x5555);
        // LUT2 AND with I1 tied to 1 -> identity on pin 1.
        assert_eq!(lut_table(0b1000, &[Bit::Net(1), Bit::Const(true)]), 0xaaaa);
    }
}
