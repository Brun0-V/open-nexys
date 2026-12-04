//! Gate-level simulation of *any* Spartan-3E bitstream (ours or ISE's).
//!
//! Starting from the output pins (and optional flip-flop probes), the logic cone is
//! rebuilt from configuration bits only: routing is followed through the switches that
//! are on, and each bel is modelled from its attributes:
//!
//! * slices: LUTs, carry logic (CYINIT/CY0/CYSEL, XOR outputs), F5 and FX wide muxes,
//!   flip-flops (CE/SR/REV, INIT/SRVAL), LUT RAM (16/32/64-deep, single and dual port,
//!   per Project Combine's CLB description) and SRL16 shift registers;
//! * IOBs: input registers, tristate outputs, bidirectional pads;
//! * block RAMs (all port widths and write modes) and multipliers (with or without
//!   registers);
//! * DCMs: `LOCKED` reads as 1, clock outputs are not followed (single-clock model).
//!
//! Every routed connection becomes a [`Node::Wire`] carrying the switches it passes, so
//! the same graph serves the timing analysis. Evaluation uses a precomputed topological
//! order, so millions of cycles are practical.

use std::collections::HashMap;

use prjcombine_interconnect::coord::BelCoord;
use prjcombine_interconnect::db::BelKind;
use prjcombine_virtex2::bitstream::Bitstream;
use prjcombine_virtex2::expanded::ExpandedDevice;

use super::sim::Reader;

mod turbo;
use crate::graph::{NodeId, RoutingGraph};
pub use turbo::{Turbo, TurboStats};

/// Reference to a node value, optionally inverted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ref {
    pub node: u32,
    pub inv: bool,
}

/// A three-valued pad output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Out3 {
    Zero,
    One,
    Z,
}

impl Out3 {
    pub fn from_bool(b: bool) -> Self {
        if b { Out3::One } else { Out3::Zero }
    }
}

impl std::fmt::Display for Out3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Out3::Zero => "0",
            Out3::One => "1",
            Out3::Z => "Z",
        })
    }
}

/// What a node is, for timing: intrinsic delay class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Lut,
    Carry,
    Xor,
    WideMux,
    LutRam,
    Pad,
    Other,
}

#[derive(Debug, Clone)]
pub enum Node {
    Const(bool),
    Input(usize),
    Lut {
        table: u16,
        ins: [Ref; 4],
    },
    /// `sel ? a : b`
    Mux {
        sel: Ref,
        a: Ref,
        b: Ref,
        kind: Kind,
    },
    Xor(Ref, Ref),
    And(Ref, Ref),
    /// A routed connection: the value of `src`, through `pips` switches (wire names kept
    /// for the timing model).
    Wire {
        src: Ref,
        pips: Vec<u32>,
    },
    Ff {
        d: Ref,
        ce: Ref,
        sr: Ref,
        rev: Ref,
        srval: bool,
        init: bool,
    },
    /// SRL16 shift register LUT: output is tap `addr`; shifts `d` in when `we`.
    Srl {
        init: u16,
        addr: [Ref; 4],
        d: Ref,
        we: Ref,
    },
    /// LUT RAM read port: memory `mem`, read address `addr`.
    Ram {
        mem: usize,
        addr: [Ref; 4],
    },
    /// Output bit of a block RAM (a latch, updated at the clock edge).
    BramOut {
        bram: usize,
        port: usize,
        bit: usize,
    },
    /// Output bit of a multiplier.
    MultOut {
        mult: usize,
        bit: usize,
    },
    /// Bidirectional pad as seen from the fabric: driven value when enabled, else the
    /// external input.
    Pad {
        input: usize,
        o: Ref,
        t: Ref,
    },
    /// Placeholder while a sequential element's inputs are being built.
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Out {
    X,
    Y,
    Xq,
    Yq,
    Cout,
    Iq1,
    F5,
    Fx,
}

/// A LUT RAM (16 bits) and its write port.
#[derive(Debug, Clone)]
struct LutMem {
    init: u16,
    waddr: [Ref; 4],
    d: Ref,
    we: Vec<Ref>,
}

#[derive(Debug, Clone)]
struct BramPort {
    width: usize,
    addr: Vec<Ref>,
    di: Vec<Ref>,
    dip: Vec<Ref>,
    we: Ref,
    en: Ref,
    rst: Ref,
    init: Vec<bool>,
    srval: Vec<bool>,
    mode: String,
}

#[derive(Debug, Clone)]
struct Bram {
    data: Vec<bool>,
    datap: Vec<bool>,
    ports: Vec<BramPort>,
}

#[derive(Debug, Clone)]
struct Mult {
    a: Vec<Ref>,
    b: Vec<Ref>,
    areg: bool,
    breg: bool,
    preg: bool,
    cea: Ref,
    ceb: Ref,
    cep: Ref,
    rsta: Ref,
    rstb: Ref,
    rstp: Ref,
}

pub struct Circuit {
    pub nodes: Vec<Node>,
    pub order: Vec<u32>,
    ffs: Vec<u32>,
    srls: Vec<u32>,
    mems: Vec<LutMem>,
    brams: Vec<Bram>,
    mults: Vec<Mult>,
    pub inputs: Vec<String>,
    /// (port, data, output enable: `None` = always driven).
    pub outputs: Vec<(String, Ref, Option<Ref>)>,
    /// Flip-flop probes, in the order requested.
    pub probes: Vec<Ref>,
    /// Intrinsic delay class of each node.
    pub kinds: Vec<Kind>,
}

struct Builder<'a> {
    edev: &'a ExpandedDevice<'a>,
    g: &'a RoutingGraph,
    rd: Reader<'a>,
    /// Routing node -> (bel, output pin name) for every bel output in the device.
    drivers: HashMap<NodeId, (BelCoord, String)>,
    /// IOI bel -> input port index.
    ports: HashMap<BelCoord, usize>,
    nodes: Vec<Node>,
    kinds: Vec<Kind>,
    memo: HashMap<(BelCoord, Out), Ref>,
    lut_memo: HashMap<(BelCoord, usize), Ref>,
    mems: Vec<LutMem>,
    /// Pending LUT RAM write ports (filled after the cone is built).
    mem_todo: Vec<(usize, BelCoord, usize)>,
    brams: Vec<Bram>,
    bram_of: HashMap<BelCoord, usize>,
    mults: Vec<Mult>,
    mult_of: HashMap<BelCoord, usize>,
    pads: HashMap<BelCoord, Ref>,
    k0: Ref,
    k1: Ref,
    /// Current recursion path (bel, pin), to report loops instead of overflowing.
    stack: Vec<(BelCoord, String)>,
}

fn split_pin(pin: &str) -> (&str, usize) {
    match pin.find('[') {
        Some(i) => (&pin[..i], pin[i + 1..pin.len() - 1].parse().unwrap_or(0)),
        None => (pin, 0),
    }
}

impl Builder<'_> {
    fn push(&mut self, n: Node) -> Ref {
        self.push_kind(n, Kind::Other)
    }

    fn push_kind(&mut self, n: Node, k: Kind) -> Ref {
        self.nodes.push(n);
        self.kinds.push(k);
        Ref { node: self.nodes.len() as u32 - 1, inv: false }
    }

    fn slot_name(&self, bel: BelCoord) -> &str {
        &self.edev.egrid.db.bel_slots[bel.slot].name
    }

    fn slice(&self, cell: prjcombine_interconnect::coord::CellCoord, i: usize) -> BelCoord {
        let db = self.edev.egrid.db;
        let slot = db.bel_slots.iter().find(|(_, s)| s.name == format!("SLICE[{i}]")).unwrap().0;
        BelCoord { cell, slot }
    }

    fn slice_idx(&self, bel: BelCoord) -> usize {
        self.slot_name(bel)[6..7].parse().unwrap_or(0)
    }

    /// SLICEM in LUT-write mode (distributed RAM / SRL16): the slice-wide bit that the
    /// database calls `FF_SR_ENABLE` is cleared, SR becomes the write enable and the
    /// flip-flops ignore it.
    fn write_mode(&self, bel: BelCoord) -> bool {
        self.rd.has_attr(bel, "FF_SR_ENABLE") && self.rd.bits(bel, "FF_SR_ENABLE") == 0
    }

    /// Previous slice in the carry chain (determined from ISE designs: 0 -> 2 -> 0 above,
    /// 1 -> 3 -> 1 above).
    fn carry_prev(&self, bel: BelCoord) -> Option<BelCoord> {
        let idx = self.slice_idx(bel);
        match idx {
            2 => Some(self.slice(bel.cell, 0)),
            3 => Some(self.slice(bel.cell, 1)),
            0 | 1 => {
                let below = self.edev.egrid.cell_delta(bel.cell, 0, -1)?;
                let b = self.slice(below, idx + 2);
                self.edev.egrid.has_bel(b).then_some(b)
            }
            _ => None,
        }
    }

    /// Follow routing back from a bel input pin.
    fn pin(&mut self, bel: BelCoord, pin: &str) -> Result<Ref, String> {
        if self.stack.len() > 20_000 {
            let tail: Vec<String> = self
                .stack
                .iter()
                .rev()
                .take(12)
                .map(|(b, p)| format!("{}.{p}", b.to_string(self.edev.egrid.db)))
                .collect();
            return Err(format!("logic loop while reading the bitstream: {}", tail.join(" <- ")));
        }
        self.stack.push((bel, pin.to_string()));
        let r = self.pin_inner(bel, pin);
        self.stack.pop();
        r
    }

    fn pin_inner(&mut self, bel: BelCoord, pin: &str) -> Result<Ref, String> {
        let db = self.edev.egrid.db;
        let BelKind::Class(c) = db.bel_slots[bel.slot].kind else { unreachable!() };
        let class = &db.bel_classes[c];
        let (pname, pidx) = split_pin(pin);
        let (id, ..) = class
            .inputs
            .iter()
            .find(|(_, n, idx, ..)| {
                *n == pname
                    && match idx {
                        prjcombine_entity::bundle_map::EntityBundleItemIndex::Single => true,
                        prjcombine_entity::bundle_map::EntityBundleItemIndex::Array { index, .. } => {
                            *index == pidx
                        }
                    }
            })
            .ok_or_else(|| format!("no pin {pin}"))?;
        let w = self.edev.egrid.get_bel_input(bel, id).wire;
        let Some(start) = self.g.lookup(self.edev, w) else { return Ok(self.k1) };
        let mut cur = start;
        let mut inv = self.rd.input_inverted(bel, pin);
        let mut pips: Vec<u32> = Vec::new();
        for _ in 0..300 {
            if let Some((src, out)) = self.drivers.get(&cur).cloned() {
                let mut r = self.output(src, &out)?;
                r.inv ^= inv;
                if pips.is_empty() {
                    return Ok(r);
                }
                pips.reverse();
                return Ok(self.push(Node::Wire { src: r, pips }));
            }
            let fanin = &self.g.fanin[cur as usize];
            let bs = self.rd.bs;
            let on: Vec<u32> = fanin.iter().copied().filter(|&e| self.g.edge_on(bs, e)).collect();
            let e = match on.as_slice() {
                [e] => *e,
                [] => {
                    if let [e] = fanin.as_slice() {
                        if self.g.edges[*e as usize].proginv {
                            if !self.g.config_matches(bs, *e) {
                                inv = !inv;
                            }
                            cur = self.g.edges[*e as usize].from;
                            continue;
                        }
                    }
                    let quiet: Vec<u32> =
                        fanin.iter().copied().filter(|&e| self.g.config_matches(bs, e)).collect();
                    match quiet.as_slice() {
                        [e] => *e,
                        _ => return Ok(if inv { self.k0 } else { self.k1 }), // mux pull-up
                    }
                }
                _ => return Err(format!("{} has several drivers", self.g.name(self.edev, cur))),
            };
            if !self.g.is_permanent(e) {
                pips.push(e);
            }
            let from = self.g.edges[e as usize].from;
            if self.g.name(self.edev, from).ends_with("PULLUP") {
                return Ok(if inv { self.k0 } else { self.k1 });
            }
            cur = from;
        }
        Err("routing trace did not terminate".into())
    }

    fn output(&mut self, bel: BelCoord, pin: &str) -> Result<Ref, String> {
        let name = self.slot_name(bel).to_string();
        if name.starts_with("SLICE") {
            let out = match pin {
                "X" => Out::X,
                "Y" => Out::Y,
                "XQ" => Out::Xq,
                "YQ" => Out::Yq,
                // Carry outputs: XB = carry after the F stage, YB = carry out.
                "XB" | "YB" => {
                    let (attr, want) = if pin == "XB" { ("XBMUX", "FCY") } else { ("YBMUX", "GCY") };
                    let v = self.rd.enum_val(bel, attr);
                    if !(v.is_empty() || v == want) {
                        return Err(format!("{attr}={v} (cascaded shift register) is not supported"));
                    }
                    let (_, cyf, cout) = self.carry_cached(bel)?;
                    return Ok(if pin == "XB" { cyf } else { cout });
                }
                _ => return Err(format!("slice output {pin} is not supported")),
            };
            self.slice_out(bel, out)
        } else if name.starts_with("IOI") {
            match pin {
                "I" => self.pad_in(bel),
                "IQ1" => self.iob_ff(bel),
                _ => Err(format!("IOI output {pin} is not supported")),
            }
        } else if name == "BRAM" {
            let (pname, bit) = split_pin(pin);
            let b = self.bram(bel)?;
            let (port, bit) = match pname {
                "DOA" => (0, bit),
                "DOB" => (1, bit),
                "DOPA" => (0, 32 + bit),
                "DOPB" => (1, 32 + bit),
                _ => return Err(format!("block RAM output {pin} is not supported")),
            };
            let kind = Kind::Other;
            Ok(self.push_kind(Node::BramOut { bram: b, port, bit }, kind))
        } else if name == "MULT" {
            let (pname, bit) = split_pin(pin);
            if pname != "P" {
                return Err(format!("multiplier output {pin} is not supported"));
            }
            let m = self.mult(bel)?;
            Ok(self.push(Node::MultOut { mult: m, bit }))
        } else if name == "DCM" {
            // Single-clock model: the DCM is locked; its clocks are not followed.
            Ok(if pin == "LOCKED" { self.k1 } else { self.k0 })
        } else if name.starts_with("BUFGMUX") {
            Ok(self.k0)
        } else {
            Err(format!("unsupported source bel {name}"))
        }
    }

    fn pad_in(&mut self, bel: BelCoord) -> Result<Ref, String> {
        if let Some(&r) = self.pads.get(&bel) {
            return Ok(r);
        }
        let i = *self
            .ports
            .get(&bel)
            .ok_or_else(|| format!("{}: pad input without a port", self.slot_name(bel)))?;
        // A pad whose output driver is configured reads back its own value when enabled.
        let mux_t = self.rd.enum_val(bel, "MUX_T");
        let r = if mux_t == "T1" && self.rd.enum_val(bel, "MUX_O") == "O1" {
            let p = self.push_kind(Node::Pending, Kind::Pad);
            self.pads.insert(bel, p);
            let o = self.pin(bel, "O1")?;
            let t = self.pin(bel, "T1")?;
            self.nodes[p.node as usize] = Node::Pad { input: i, o, t };
            p
        } else {
            let p = self.push_kind(Node::Input(i), Kind::Pad);
            self.pads.insert(bel, p);
            p
        };
        Ok(r)
    }

    fn iob_ff(&mut self, bel: BelCoord) -> Result<Ref, String> {
        if let Some(&r) = self.memo.get(&(bel, Out::Iq1)) {
            return Ok(r);
        }
        if self.rd.enum_val(bel, "MUX_FFI") != "IBUF" {
            return Err("IOB input register not fed by the pad".into());
        }
        let ff = self.push(Node::Pending);
        self.memo.insert((bel, Out::Iq1), ff);
        let d = self.pad_in(bel)?;
        let ce = self.pin(bel, "ICE")?;
        let init = self.rd.bits(bel, "FFI1_INIT") == 1;
        let srval = self.rd.bits(bel, "FFI1_SRVAL") == 1;
        self.nodes[ff.node as usize] = Node::Ff { d, ce, sr: self.k0, rev: self.k0, srval, init };
        Ok(ff)
    }

    fn lut(&mut self, bel: BelCoord, k: usize) -> Result<Ref, String> {
        if let Some(&r) = self.lut_memo.get(&(bel, k)) {
            return Ok(r);
        }
        let l = ["F", "G"][k];
        let table = self.rd.bits(bel, l) as u16;
        let mut ins = [self.k1; 4];
        for (i, slot) in ins.iter_mut().enumerate() {
            *slot = self.pin(bel, &format!("{l}{}", i + 1))?;
        }
        if self.write_mode(bel) {
            let shift = self.rd.bits(bel, &format!("{l}_SHIFT_ENABLE")) == 1;
            let ram = self.rd.bits(bel, &format!("{l}_RAM_ENABLE")) == 1;
            if shift {
                let (mux, alt_pin) = if k == 0 { ("DIF_MUX", "BX") } else { ("DIG_MUX", "BY") };
                if self.rd.enum_val(bel, mux) != alt_pin {
                    return Err(format!(
                        "{mux}={} (cascaded SRL) is not supported",
                        self.rd.enum_val(bel, mux)
                    ));
                }
                let d = self.pin(bel, alt_pin)?;
                let we = self.pin(bel, "SR")?;
                let r = self.push_kind(Node::Srl { init: table, addr: ins, d, we }, Kind::LutRam);
                self.lut_memo.insert((bel, k), r);
                return Ok(r);
            } else if ram {
                let mem = self.mems.len();
                self.mems.push(LutMem { init: table, waddr: [self.k0; 4], d: self.k0, we: Vec::new() });
                let r = self.push_kind(Node::Ram { mem, addr: ins }, Kind::LutRam);
                self.lut_memo.insert((bel, k), r);
                // The write port is built later (it may loop back through this LUT).
                self.mem_todo.push((mem, bel, k));
                return Ok(r);
            }
        }
        let r = self.push_kind(Node::Lut { table, ins }, Kind::Lut);
        self.lut_memo.insert((bel, k), r);
        Ok(r)
    }

    /// Data input of the G LUT in write mode (`DIG`).
    fn dig(&mut self, bel: BelCoord) -> Result<Ref, String> {
        match self.rd.enum_val(bel, "DIG_MUX").as_str() {
            "ALT" => {
                // SLICE0.ALTDIG = SLICE2.DIG.
                if self.slice_idx(bel) != 0 {
                    return Err("DIG_MUX=ALT is only defined for SLICE0".into());
                }
                let s2 = self.slice(bel.cell, 2);
                self.dig(s2)
            }
            _ => self.pin(bel, "BY"),
        }
    }

    fn build_mem_port(&mut self, mem: usize, bel: BelCoord, k: usize) -> Result<(), String> {
        let mut waddr = [self.k1; 4];
        for (i, slot) in waddr.iter_mut().enumerate() {
            *slot = self.pin(bel, &format!("G{}", i + 1))?;
        }
        let d = if k == 1 {
            self.dig(bel)?
        } else {
            match self.rd.enum_val(bel, "DIF_MUX").as_str() {
                "ALT" => self.dig(bel)?,
                _ => self.pin(bel, "BX")?,
            }
        };
        let mut we = vec![self.pin(bel, "SR")?];
        if self.rd.bits(bel, "SLICEWE0USED") == 1 {
            let mut bx = self.pin(bel, "BX")?;
            if k == 1 {
                bx.inv = !bx.inv;
            }
            we.push(bx);
        }
        let idx = self.slice_idx(bel);
        if idx == 0 || idx == 2 {
            let s0 = self.slice(bel.cell, 0);
            if self.rd.has_attr(s0, "SLICEWE1USED") && self.rd.bits(s0, "SLICEWE1USED") == 1 {
                let mut by = self.pin(s0, "BY")?;
                if idx == 2 {
                    by.inv = !by.inv;
                }
                we.push(by);
            }
        }
        self.mems[mem].waddr = waddr;
        self.mems[mem].d = d;
        self.mems[mem].we = we;
        Ok(())
    }

    /// Carry into the slice, carry between the F and G stages, carry out.
    fn carry(&mut self, bel: BelCoord) -> Result<(Ref, Ref, Ref), String> {
        let cin = if self.rd.enum_val(bel, "CYINIT") == "CIN" {
            match self.carry_prev(bel) {
                Some(p) => self.slice_out(p, Out::Cout)?,
                None => self.k0,
            }
        } else {
            self.pin(bel, "BX")?
        };
        let f = self.lut(bel, 0)?;
        let g = self.lut(bel, 1)?;
        let di = |b: &mut Self, attr: &str, k: usize| -> Result<Ref, String> {
            let (x, i1, i2) = if k == 0 { ("BX", "F1", "F2") } else { ("BY", "G1", "G2") };
            Ok(match b.rd.enum_val(bel, attr).as_str() {
                "CONST_1" => b.k1,
                "BX" | "BY" => b.pin(bel, x)?,
                "F1" | "G1" => b.pin(bel, i1)?,
                "F2" | "G2" => b.pin(bel, i2)?,
                "PROD" => {
                    let (a, c) = (b.pin(bel, i1)?, b.pin(bel, i2)?);
                    b.push(Node::And(a, c))
                }
                _ => b.k0, // CONST_0 / default
            })
        };
        // A stage with CYSEL = 1 passes the carry through; its data input is not used.
        let cyf = if self.rd.enum_val(bel, "CYSELF") == "F" {
            let di_f = di(self, "CY0F", 0)?;
            self.push_kind(Node::Mux { sel: f, a: cin, b: di_f, kind: Kind::Carry }, Kind::Carry)
        } else {
            cin
        };
        let cout = if self.rd.enum_val(bel, "CYSELG") == "G" {
            let di_g = di(self, "CY0G", 1)?;
            self.push_kind(Node::Mux { sel: g, a: cyf, b: di_g, kind: Kind::Carry }, Kind::Carry)
        } else {
            cyf
        };
        Ok((cin, cyf, cout))
    }

    fn f5(&mut self, bel: BelCoord) -> Result<Ref, String> {
        if let Some(&r) = self.memo.get(&(bel, Out::F5)) {
            return Ok(r);
        }
        let (f, g) = (self.lut(bel, 0)?, self.lut(bel, 1)?);
        let bx = self.pin(bel, "BX")?;
        let r = self.push_kind(Node::Mux { sel: bx, a: f, b: g, kind: Kind::WideMux }, Kind::WideMux);
        self.memo.insert((bel, Out::F5), r);
        Ok(r)
    }

    /// `FX = BY ? FXINA : FXINB` (Project Combine, Spartan-3 CLB).
    fn fx(&mut self, bel: BelCoord) -> Result<Ref, String> {
        if let Some(&r) = self.memo.get(&(bel, Out::Fx)) {
            return Ok(r);
        }
        let (a, b) = match self.slice_idx(bel) {
            0 => (self.f5(bel)?, self.f5(self.slice(bel.cell, 2))?),
            1 => (self.f5(bel)?, self.f5(self.slice(bel.cell, 3))?),
            2 => (self.fx(self.slice(bel.cell, 0))?, self.fx(self.slice(bel.cell, 1))?),
            _ => return Err("MUXF8 (FX of SLICE3) is not supported".into()),
        };
        let by = self.pin(bel, "BY")?;
        let r = self.push_kind(Node::Mux { sel: by, a, b, kind: Kind::WideMux }, Kind::WideMux);
        self.memo.insert((bel, Out::Fx), r);
        Ok(r)
    }

    fn comb(&mut self, bel: BelCoord, k: usize) -> Result<Ref, String> {
        let (attr, plain) = if k == 0 { ("FXMUX", "F") } else { ("GYMUX", "G") };
        let v = self.rd.enum_val(bel, attr);
        if v.is_empty() || v == plain {
            return self.lut(bel, k);
        }
        match v.as_str() {
            "F5" => self.f5(bel),
            "FX" => self.fx(bel),
            "FXOR" => {
                let f = self.lut(bel, 0)?;
                let (cin, ..) = self.carry_cached(bel)?;
                Ok(self.push_kind(Node::Xor(f, cin), Kind::Xor))
            }
            "GXOR" => {
                let g = self.lut(bel, 1)?;
                let (_, cyf, _) = self.carry_cached(bel)?;
                Ok(self.push_kind(Node::Xor(g, cyf), Kind::Xor))
            }
            other => Err(format!("{attr}={other} is not supported")),
        }
    }

    fn carry_cached(&mut self, bel: BelCoord) -> Result<(Ref, Ref, Ref), String> {
        // Memoised through the Cout entry plus a side table.
        if let (Some(&cin), Some(&cyf), Some(&cout)) =
            (self.lut_memo.get(&(bel, 10)), self.lut_memo.get(&(bel, 11)), self.memo.get(&(bel, Out::Cout)))
        {
            return Ok((cin, cyf, cout));
        }
        let (cin, cyf, cout) = self.carry(bel)?;
        self.lut_memo.insert((bel, 10), cin);
        self.lut_memo.insert((bel, 11), cyf);
        self.memo.insert((bel, Out::Cout), cout);
        Ok((cin, cyf, cout))
    }

    fn slice_out(&mut self, bel: BelCoord, out: Out) -> Result<Ref, String> {
        if out == Out::Cout {
            return Ok(self.carry_cached(bel)?.2);
        }
        if let Some(&r) = self.memo.get(&(bel, out)) {
            return Ok(r);
        }
        match out {
            Out::X | Out::Y => {
                let r = self.comb(bel, if out == Out::X { 0 } else { 1 })?;
                self.memo.insert((bel, out), r);
                Ok(r)
            }
            Out::Xq | Out::Yq => {
                let k = if out == Out::Xq { 0 } else { 1 };
                let ff = self.push(Node::Pending);
                self.memo.insert((bel, out), ff);
                let (dmux, xy, bxy, init, srval) = if k == 0 {
                    ("DXMUX", "X", "BX", "FFX_INIT", "FFX_SRVAL")
                } else {
                    ("DYMUX", "Y", "BY", "FFY_INIT", "FFY_SRVAL")
                };
                let d =
                    if self.rd.enum_val(bel, dmux) == xy { self.comb(bel, k)? } else { self.pin(bel, bxy)? };
                let ce = self.pin(bel, "CE")?;
                let sr = if self.write_mode(bel) { self.k0 } else { self.pin(bel, "SR")? };
                let rev =
                    if self.rd.bits(bel, "FF_REV_ENABLE") == 1 { self.pin(bel, "BY")? } else { self.k0 };
                let node = Node::Ff {
                    d,
                    ce,
                    sr,
                    rev,
                    srval: self.rd.bits(bel, srval) == 1,
                    init: self.rd.bits(bel, init) == 1,
                };
                self.nodes[ff.node as usize] = node;
                Ok(ff)
            }
            _ => unreachable!(),
        }
    }

    fn bram(&mut self, bel: BelCoord) -> Result<usize, String> {
        if let Some(&b) = self.bram_of.get(&bel) {
            return Ok(b);
        }
        let idx = self.brams.len();
        self.bram_of.insert(bel, idx);
        let data = self.rd.bitvec(bel, "DATA");
        let datap = self.rd.bitvec(bel, "DATAP");
        self.brams.push(Bram { data, datap, ports: Vec::new() });
        let mut ports = Vec::new();
        for p in ["A", "B"] {
            let width = match self.rd.enum_val(bel, &format!("DATA_WIDTH_{p}")).as_str() {
                "_1" => 1,
                "_2" => 2,
                "_4" => 4,
                "_9" => 9,
                "_18" => 18,
                "_36" => 36,
                _ => 1,
            };
            let (d, pb) = super::pack::width_split(width);
            let ab = super::pack::addr_bits(width);
            let mut addr = Vec::new();
            for j in 0..ab {
                addr.push(self.pin(bel, &format!("ADDR{p}[{}]", j + 14 - ab))?);
            }
            let mut di = Vec::new();
            for j in 0..d {
                di.push(self.pin(bel, &format!("DI{p}[{j}]"))?);
            }
            let mut dip = Vec::new();
            for j in 0..pb {
                dip.push(self.pin(bel, &format!("DIP{p}[{j}]"))?);
            }
            let we = self.pin(bel, &format!("WE{p}[0]"))?;
            let en = self.pin(bel, &format!("EN{p}"))?;
            let rst = self.pin(bel, &format!("RST{p}"))?;
            let init = self.rd.bitvec(bel, &format!("INIT_{p}"));
            let srval = self.rd.bitvec(bel, &format!("SRVAL_{p}"));
            let mode = self.rd.enum_val(bel, &format!("WRITE_MODE_{p}"));
            ports.push(BramPort { width, addr, di, dip, we, en, rst, init, srval, mode });
        }
        self.brams[idx].ports = ports;
        Ok(idx)
    }

    fn mult(&mut self, bel: BelCoord) -> Result<usize, String> {
        if let Some(&m) = self.mult_of.get(&bel) {
            return Ok(m);
        }
        let idx = self.mults.len();
        self.mult_of.insert(bel, idx);
        if self.rd.enum_val(bel, "B_INPUT") == "CASCADE" {
            return Err("multiplier cascade input is not supported".into());
        }
        let k0 = self.k0;
        self.mults.push(Mult {
            a: Vec::new(),
            b: Vec::new(),
            areg: false,
            breg: false,
            preg: false,
            cea: k0,
            ceb: k0,
            cep: k0,
            rsta: k0,
            rstb: k0,
            rstp: k0,
        });
        let mut a = Vec::new();
        let mut b = Vec::new();
        for j in 0..18 {
            a.push(self.pin(bel, &format!("A[{j}]"))?);
            b.push(self.pin(bel, &format!("B[{j}]"))?);
        }
        let areg = self.rd.bits(bel, "AREG") == 1;
        let breg = self.rd.bits(bel, "BREG") == 1;
        let preg = self.rd.bits(bel, "PREG") == 1;
        let mut m = Mult { a, b, areg, breg, preg, cea: k0, ceb: k0, cep: k0, rsta: k0, rstb: k0, rstp: k0 };
        if areg || breg || preg {
            m.cea = self.pin(bel, "CEA")?;
            m.ceb = self.pin(bel, "CEB")?;
            m.cep = self.pin(bel, "CEP")?;
            m.rsta = self.pin(bel, "RSTA")?;
            m.rstb = self.pin(bel, "RSTB")?;
            m.rstp = self.pin(bel, "RSTP")?;
        }
        self.mults[idx] = m;
        Ok(idx)
    }
}

/// Timing endpoint kinds (what setup time applies).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    FfD,
    FfCe,
    FfSr,
    RamData,
    RamAddr,
    RamWe,
    BramAddr,
    BramData,
    BramCtrl,
    MultIn,
}

impl Circuit {
    /// Every input of a sequential element, with the kind of setup it has.
    pub fn endpoints(&self) -> Vec<(Ref, Endpoint)> {
        let mut out = Vec::new();
        for &f in &self.ffs {
            if let Node::Ff { d, ce, sr, rev, .. } = self.nodes[f as usize] {
                out.push((d, Endpoint::FfD));
                out.push((ce, Endpoint::FfCe));
                out.push((sr, Endpoint::FfSr));
                out.push((rev, Endpoint::FfSr));
            }
        }
        for &n in &self.srls {
            if let Node::Srl { d, we, .. } = self.nodes[n as usize] {
                out.push((d, Endpoint::RamData));
                out.push((we, Endpoint::RamWe));
            }
        }
        for m in &self.mems {
            out.push((m.d, Endpoint::RamData));
            out.extend(m.waddr.iter().map(|r| (*r, Endpoint::RamAddr)));
            out.extend(m.we.iter().map(|r| (*r, Endpoint::RamWe)));
        }
        for b in &self.brams {
            for p in &b.ports {
                out.extend(p.addr.iter().map(|r| (*r, Endpoint::BramAddr)));
                out.extend(p.di.iter().chain(&p.dip).map(|r| (*r, Endpoint::BramData)));
                out.extend([p.we, p.en, p.rst].iter().map(|r| (*r, Endpoint::BramCtrl)));
            }
        }
        for m in &self.mults {
            if m.areg || m.preg {
                out.extend(m.a.iter().map(|r| (*r, Endpoint::MultIn)));
            }
            if m.breg || m.preg {
                out.extend(m.b.iter().map(|r| (*r, Endpoint::MultIn)));
            }
        }
        out
    }

    /// Unregistered inputs of multiplier `m`.
    pub fn mult_inputs(&self, m: usize) -> Vec<Ref> {
        let x = &self.mults[m];
        let mut v = Vec::new();
        if !x.areg {
            v.extend(&x.a);
        }
        if !x.breg {
            v.extend(&x.b);
        }
        v
    }

    /// Multiplier `m` flags: (input registered, output registered).
    pub fn mult_regs(&self, m: usize) -> (bool, bool) {
        let x = &self.mults[m];
        (x.areg || x.breg, x.preg)
    }
}

/// Called before every clock edge with (cycle, outputs, flip-flop probes).
pub type Sampler<'a> = dyn FnMut(usize, &[Out3], &[bool]) + 'a;

/// A running simulation of a [`Circuit`]: set `ins`, call [`Circuit::step`], read `outs`.
pub struct Session {
    st: SimState,
    next: Vec<bool>,
    sched: Sched,
    /// Nodes to evaluate, by level; `queued` keeps each in at most once.
    buckets: Vec<Vec<u32>>,
    queued: Vec<bool>,
    /// The lowest and highest levels with scheduled nodes.
    low: usize,
    high: usize,
    /// The inputs the logic last settled with.
    applied: Vec<bool>,
    /// Nothing evaluated yet: the first [`Circuit::eval`] settles every node.
    fresh: bool,
    /// Flip-flops to clock at the next edge (all of them at the first).
    ff_dirty: Vec<u32>,
    ff_queued: Vec<bool>,
    all_ffs: bool,
    /// Per flip-flop: how often it changed (counted only when not empty, for [`Turbo`]).
    toggles: Vec<u32>,
    /// Per node: set `watch_hit` when it changes (checked only when not empty, for [`Turbo`]).
    watch: Vec<bool>,
    watch_hit: bool,
    /// Input pad values, in the order of [`Circuit::inputs`].
    pub ins: Vec<bool>,
    /// Output pad values before the last clock edge, in the order of [`Circuit::outputs`].
    pub outs: Vec<Out3>,
    /// Flip-flop probe values before the last clock edge.
    pub probes: Vec<bool>,
}

impl Session {
    fn schedule(&mut self, n: u32) {
        if !std::mem::replace(&mut self.queued[n as usize], true) {
            let l = self.sched.level[n as usize] as usize;
            self.buckets[l].push(n);
            self.low = self.low.min(l);
            self.high = self.high.max(l);
        }
    }

    /// Schedule what reads node `n`, which just changed: its combinational readers, and
    /// the flip-flops it feeds for the next edge.
    fn schedule_readers(&mut self, n: u32) {
        let (a, b) = (self.sched.fan_start[n as usize], self.sched.fan_start[n as usize + 1]);
        for j in a..b {
            let r = self.sched.fan[j as usize];
            self.schedule(r);
        }
        let (a, b) = (self.sched.ff_fan_start[n as usize], self.sched.ff_fan_start[n as usize + 1]);
        for j in a..b {
            let f = self.sched.ff_fan[j as usize];
            if !std::mem::replace(&mut self.ff_queued[f as usize], true) {
                self.ff_dirty.push(f);
            }
        }
    }

    /// Set flip-flop `j` (an index into the circuit's flip-flops, node `f`) and clock it at
    /// the next edge: a forced value need not be what its inputs make it.
    fn force_ff(&mut self, j: u32, f: u32, val: bool) {
        if self.st.v[f as usize] != val {
            self.st.v[f as usize] = val;
            self.schedule_readers(f);
        }
        if !std::mem::replace(&mut self.ff_queued[j as usize], true) {
            self.ff_dirty.push(j);
        }
    }
}

/// What the event-driven evaluation needs, derived once from the circuit.
struct Sched {
    /// Topological depth of each combinational node (sources: 0).
    level: Vec<u32>,
    /// Combinational readers of node `n`: `fan[fan_start[n]..fan_start[n + 1]]`.
    fan_start: Vec<u32>,
    fan: Vec<u32>,
    /// Nodes that read state outside the node values (shift registers, LUT RAM, block RAM
    /// and multiplier outputs): evaluated every cycle.
    always: Vec<u32>,
    /// Per input: the nodes that read it directly (its `Input` node, bidirectional pads).
    readers: Vec<Vec<u32>>,
    /// The inputs something reads.
    read_inputs: Vec<usize>,
    /// Flip-flops (indexes into `Circuit::ffs`) reading node `n`:
    /// `ff_fan[ff_fan_start[n]..ff_fan_start[n + 1]]`.
    ff_fan_start: Vec<u32>,
    ff_fan: Vec<u32>,
}

/// Mutable simulation state.
struct SimState {
    v: Vec<bool>,
    srl: HashMap<u32, u16>,
    mem: Vec<u16>,
    bram_data: Vec<(Vec<bool>, Vec<bool>)>,
    bram_out: Vec<[Vec<bool>; 2]>,
    /// Multiplier registers: (A, B, P).
    mult_regs: Vec<(i64, i64, i64)>,
}

fn word(v: &[bool], refs: &[Ref]) -> u64 {
    refs.iter().enumerate().fold(0u64, |a, (j, r)| a | (((v[r.node as usize] ^ r.inv) as u64) << j))
}

fn sext18(x: u64) -> i64 {
    let x = (x & 0x3ffff) as i64;
    if x & 0x20000 != 0 { x - 0x40000 } else { x }
}

impl Circuit {
    /// Rebuild the logic driving `outputs` from `bs`. `inputs`/`outputs`: (port, IOI bel).
    pub fn extract(
        edev: &ExpandedDevice,
        g: &RoutingGraph,
        bs: &Bitstream,
        inputs: &[(String, BelCoord)],
        outputs: &[(String, BelCoord)],
    ) -> Result<Circuit, String> {
        Self::extract_full(edev, g, bs, inputs, outputs, &[])
    }

    /// Like [`Circuit::extract`], also following the given flip-flops (slice bel, 0 = XQ /
    /// 1 = YQ) so that their state can be sampled.
    pub fn extract_full(
        edev: &ExpandedDevice,
        g: &RoutingGraph,
        bs: &Bitstream,
        inputs: &[(String, BelCoord)],
        outputs: &[(String, BelCoord)],
        probes: &[(BelCoord, u8)],
    ) -> Result<Circuit, String> {
        // Logic cones are followed recursively; deep ones (long carry chains feeding
        // multipliers feeding adders...) need more than the default stack.
        std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(1 << 30)
                .spawn_scoped(s, || Self::extract_inner(edev, g, bs, inputs, outputs, probes))
                .map_err(|e| format!("cannot start the bitstream simulator: {e}"))?
                .join()
                .map_err(|_| "the bitstream simulator crashed".to_string())?
        })
    }

    fn extract_inner(
        edev: &ExpandedDevice,
        g: &RoutingGraph,
        bs: &Bitstream,
        inputs: &[(String, BelCoord)],
        outputs: &[(String, BelCoord)],
        probes: &[(BelCoord, u8)],
    ) -> Result<Circuit, String> {
        let db = edev.egrid.db;
        let mut drivers = HashMap::new();
        for (tcrd, tile) in edev.egrid.tiles() {
            let tcls = &db.tile_classes[tile.class];
            for (slot, _) in &tcls.bels {
                let name = db.bel_slots[slot].name.as_str();
                let bel = BelCoord { cell: tcrd.cell, slot };
                let BelKind::Class(c) = db.bel_slots[slot].kind else { continue };
                let pins: Vec<String> = if name.starts_with("SLICE") {
                    ["X", "Y", "XQ", "YQ", "XB", "YB"].iter().map(|s| s.to_string()).collect()
                } else if name.starts_with("IOI") {
                    ["I", "IQ1", "IQ2"].iter().map(|s| s.to_string()).collect()
                } else if matches!(name, "BRAM" | "MULT" | "DCM") || name.starts_with("BUFGMUX") {
                    db.bel_classes[c]
                        .outputs
                        .iter()
                        .map(|(_, n, idx, ..)| match idx {
                            prjcombine_entity::bundle_map::EntityBundleItemIndex::Single => n.to_string(),
                            prjcombine_entity::bundle_map::EntityBundleItemIndex::Array { index, .. } => {
                                format!("{n}[{index}]")
                            }
                        })
                        .collect()
                } else {
                    continue;
                };
                for p in pins {
                    for w in super::output_wires(edev, bel, &p).unwrap_or_default() {
                        if let Some(n) = g.lookup(edev, w) {
                            drivers.insert(n, (bel, p.clone()));
                        }
                    }
                }
            }
        }
        let mut b = Builder {
            edev,
            g,
            rd: Reader { edev, bs },
            drivers,
            ports: inputs.iter().enumerate().map(|(i, (_, bel))| (*bel, i)).collect(),
            nodes: Vec::new(),
            kinds: Vec::new(),
            memo: HashMap::new(),
            lut_memo: HashMap::new(),
            mems: Vec::new(),
            mem_todo: Vec::new(),
            brams: Vec::new(),
            bram_of: HashMap::new(),
            mults: Vec::new(),
            mult_of: HashMap::new(),
            pads: HashMap::new(),
            stack: Vec::new(),
            k0: Ref { node: 0, inv: false },
            k1: Ref { node: 1, inv: false },
        };
        b.push(Node::Const(false));
        b.push(Node::Const(true));
        let mut outs = Vec::new();
        for (name, bel) in outputs {
            match b.rd.enum_val(*bel, "MUX_O").as_str() {
                "O1" => {}
                // A pad the design does not drive (unused, or an input): always Z.
                "" | "NONE" => {
                    outs.push((name.clone(), b.k0, Some(b.k1)));
                    continue;
                }
                v => {
                    return Err(format!(
                        "output `{name}`: only unregistered IOB outputs are supported (MUX_O {v})"
                    ));
                }
            }
            let o = b.pin(*bel, "O1")?;
            let t = match b.rd.enum_val(*bel, "MUX_T").as_str() {
                "T1" => {
                    let t = b.pin(*bel, "T1")?;
                    // Constant "always driven" is the common case: no enable.
                    if t == b.k0 { None } else { Some(t) }
                }
                _ => None,
            };
            outs.push((name.clone(), o, t));
        }
        let mut probe_refs = Vec::new();
        for &(bel, k) in probes {
            probe_refs.push(b.slice_out(bel, if k == 0 { Out::Xq } else { Out::Yq })?);
        }
        // Write ports of LUT RAMs (may add more RAMs while being built).
        while let Some((mem, bel, k)) = b.mem_todo.pop() {
            b.build_mem_port(mem, bel, k)?;
        }
        let nodes = b.nodes;
        // Topological order of combinational nodes (sequential elements and inputs are
        // sources).
        let mut order = Vec::new();
        let mut state = vec![0u8; nodes.len()]; // 0 new, 1 visiting, 2 done
        let mults = b.mults;
        let deps = |n: &Node| -> Vec<u32> {
            match n {
                Node::Lut { ins, .. } => ins.iter().map(|r| r.node).collect(),
                Node::Srl { addr, .. } | Node::Ram { addr, .. } => addr.iter().map(|r| r.node).collect(),
                Node::Mux { sel, a, b, .. } => vec![sel.node, a.node, b.node],
                Node::Xor(a, b) | Node::And(a, b) => vec![a.node, b.node],
                Node::Wire { src, .. } => vec![src.node],
                Node::Pad { o, t, .. } => vec![o.node, t.node],
                Node::MultOut { mult, .. } => {
                    let m = &mults[*mult];
                    let mut d = Vec::new();
                    if !m.preg {
                        if !m.areg {
                            d.extend(m.a.iter().map(|r| r.node));
                        }
                        if !m.breg {
                            d.extend(m.b.iter().map(|r| r.node));
                        }
                    }
                    d
                }
                _ => Vec::new(),
            }
        };
        for start in 0..nodes.len() as u32 {
            if state[start as usize] != 0 {
                continue;
            }
            let mut stack = vec![(start, false)];
            while let Some((n, expanded)) = stack.pop() {
                if expanded {
                    state[n as usize] = 2;
                    order.push(n);
                    continue;
                }
                match state[n as usize] {
                    2 => continue,
                    1 => return Err("combinational loop in the bitstream".into()),
                    _ => {}
                }
                state[n as usize] = 1;
                stack.push((n, true));
                for d in deps(&nodes[n as usize]) {
                    if state[d as usize] == 0 {
                        stack.push((d, false));
                    } else if state[d as usize] == 1 {
                        return Err("combinational loop in the bitstream".into());
                    }
                }
            }
        }
        let ffs = (0..nodes.len() as u32).filter(|&i| matches!(nodes[i as usize], Node::Ff { .. })).collect();
        let srls =
            (0..nodes.len() as u32).filter(|&i| matches!(nodes[i as usize], Node::Srl { .. })).collect();
        if nodes.iter().any(|n| matches!(n, Node::Pending)) {
            return Err("internal: unfinished sequential element".into());
        }
        Ok(Circuit {
            nodes,
            order,
            ffs,
            srls,
            mems: b.mems,
            brams: b.brams,
            mults,
            inputs: inputs.iter().map(|(n, _)| n.clone()).collect(),
            outputs: outs,
            probes: probe_refs,
            kinds: b.kinds,
        })
    }

    pub fn stats(&self) -> (usize, usize) {
        (self.nodes.len(), self.ffs.len())
    }

    /// Whether the logic reads input `i` (an input given to [`Circuit::extract`] that the
    /// design does not use is never read).
    pub fn reads_input(&self, i: usize) -> bool {
        self.nodes.iter().any(|n| matches!(n, Node::Input(k) | Node::Pad { input: k, .. } if *k == i))
    }

    pub fn output_names(&self) -> Vec<String> {
        self.outputs.iter().map(|o| o.0.clone()).collect()
    }

    /// Run `cycles` cycles. `stim(cycle, &mut inputs)` updates input values; `sample` is
    /// called with the output values before every clock edge.
    pub fn run(
        &self,
        cycles: usize,
        stim: &mut dyn FnMut(usize, &mut [bool]),
        sample: &mut dyn FnMut(usize, &[bool]),
    ) {
        let mut bools = Vec::new();
        self.run_full(cycles, stim, &mut |c, outs, _| {
            bools.clear();
            bools.extend(outs.iter().map(|o| *o == Out3::One));
            sample(c, &bools);
        });
    }

    /// Run with three-valued outputs and flip-flop probe values.
    pub fn run_full(&self, cycles: usize, stim: &mut dyn FnMut(usize, &mut [bool]), sample: &mut Sampler) {
        let mut s = self.session();
        for cyc in 0..cycles {
            stim(cyc, &mut s.ins);
            self.eval(&mut s);
            sample(cyc, &s.outs, &s.probes);
            self.edge(&mut s);
        }
    }

    /// A fresh simulation (flip-flops, RAMs and shift registers at their initial values),
    /// to be driven one cycle at a time with [`Circuit::step`].
    pub fn session(&self) -> Session {
        let mut st = SimState {
            v: vec![false; self.nodes.len()],
            srl: self
                .srls
                .iter()
                .map(|&n| (n, if let Node::Srl { init, .. } = self.nodes[n as usize] { init } else { 0 }))
                .collect(),
            mem: self.mems.iter().map(|m| m.init).collect(),
            bram_data: self.brams.iter().map(|b| (b.data.clone(), b.datap.clone())).collect(),
            bram_out: self.brams.iter().map(|b| [b.ports[0].init.clone(), b.ports[1].init.clone()]).collect(),
            mult_regs: vec![(0, 0, 0); self.mults.len()],
        };
        st.v[1] = true;
        for &f in &self.ffs {
            if let Node::Ff { init, .. } = self.nodes[f as usize] {
                st.v[f as usize] = init;
            }
        }
        let sched = self.sched();
        Session {
            st,
            next: vec![false; self.ffs.len()],
            buckets: vec![Vec::new(); sched.level.iter().copied().max().unwrap_or(0) as usize + 1],
            queued: vec![false; self.nodes.len()],
            low: usize::MAX,
            high: 0,
            applied: vec![false; self.inputs.len()],
            fresh: true,
            ff_dirty: Vec::new(),
            ff_queued: vec![false; self.ffs.len()],
            all_ffs: true,
            toggles: Vec::new(),
            watch: Vec::new(),
            watch_hit: false,
            sched,
            ins: vec![false; self.inputs.len()],
            outs: vec![Out3::Zero; self.outputs.len()],
            probes: vec![false; self.probes.len()],
        }
    }

    /// One clock cycle: settle the logic from `s.ins` (outputs and probes are then the values
    /// just before the edge), then clock every flip-flop and memory.
    pub fn step(&self, s: &mut Session) {
        self.eval(s);
        self.edge(s);
    }

    /// The clock edge alone, after [`Circuit::eval`] (whose outputs are then the values
    /// before it).
    pub fn step_edge(&self, s: &mut Session) {
        self.edge(s);
    }

    /// The clock edge: flip-flops and memories take their next values, and the readers of
    /// every flip-flop that changed are scheduled.
    ///
    /// A flip-flop whose inputs have not changed since the last edge keeps its value (its
    /// next value is either a constant of those inputs or its own), so only the flip-flops
    /// reading a node that changed are clocked.
    fn edge(&self, s: &mut Session) {
        let mut dirty = std::mem::take(&mut s.ff_dirty);
        if s.all_ffs {
            s.all_ffs = false;
            dirty.clear();
            dirty.extend(0..self.ffs.len() as u32);
        }
        self.clock_edge(&mut s.st, &mut s.next, &dirty);
        for &j in &dirty {
            s.ff_queued[j as usize] = false;
        }
        for &j in &dirty {
            let f = self.ffs[j as usize];
            let val = s.next[j as usize];
            if s.st.v[f as usize] != val {
                s.st.v[f as usize] = val;
                s.schedule_readers(f);
                if let Some(t) = s.toggles.get_mut(j as usize) {
                    *t += 1;
                }
            }
        }
        dirty.clear();
        // Flip-flops reading flip-flops that just changed were queued in `s.ff_dirty`.
        if s.ff_dirty.is_empty() {
            s.ff_dirty = dirty;
        }
    }

    /// Combinational readers of each node, levels, and the nodes evaluated every cycle.
    fn sched(&self) -> Sched {
        let n = self.nodes.len();
        let mut level = vec![0u32; n];
        let mut count = vec![0u32; n + 1];
        let mut always = Vec::new();
        let mut readers = vec![Vec::new(); self.inputs.len()];
        let comb = |x: &Node| !matches!(x, Node::Ff { .. } | Node::Pending);
        for &i in &self.order {
            let node = &self.nodes[i as usize];
            if !comb(node) {
                continue;
            }
            let deps = self.deps(node);
            level[i as usize] = 1 + deps.iter().map(|&d| level[d as usize]).max().unwrap_or(0);
            for &d in &deps {
                count[d as usize] += 1;
            }
            match node {
                Node::Srl { .. } | Node::Ram { .. } | Node::BramOut { .. } | Node::MultOut { .. } => {
                    always.push(i)
                }
                Node::Input(k) | Node::Pad { input: k, .. } => readers[*k].push(i),
                _ => {}
            }
        }
        let mut fan_start = vec![0u32; n + 1];
        for i in 0..n {
            fan_start[i + 1] = fan_start[i] + count[i];
        }
        let mut fill = fan_start.clone();
        let mut fan = vec![0u32; fan_start[n] as usize];
        for &i in &self.order {
            if comb(&self.nodes[i as usize]) {
                for d in self.deps(&self.nodes[i as usize]) {
                    fan[fill[d as usize] as usize] = i;
                    fill[d as usize] += 1;
                }
            }
        }
        let mut ff_count = vec![0u32; n + 1];
        let ff_deps = |f: u32| match self.nodes[f as usize] {
            Node::Ff { d, ce, sr, rev, .. } => vec![d.node, ce.node, sr.node, rev.node],
            _ => Vec::new(),
        };
        for &f in &self.ffs {
            for d in ff_deps(f) {
                ff_count[d as usize] += 1;
            }
        }
        let mut ff_fan_start = vec![0u32; n + 1];
        for i in 0..n {
            ff_fan_start[i + 1] = ff_fan_start[i] + ff_count[i];
        }
        let mut fill = ff_fan_start.clone();
        let mut ff_fan = vec![0u32; ff_fan_start[n] as usize];
        for (j, &f) in self.ffs.iter().enumerate() {
            for d in ff_deps(f) {
                ff_fan[fill[d as usize] as usize] = j as u32;
                fill[d as usize] += 1;
            }
        }
        let read_inputs = (0..readers.len()).filter(|&k| !readers[k].is_empty()).collect();
        Sched { level, fan_start, fan, always, readers, read_inputs, ff_fan_start, ff_fan }
    }

    /// Nodes whose values `node` reads (as in the topological sort).
    fn deps(&self, node: &Node) -> Vec<u32> {
        match node {
            Node::Lut { ins, .. } => ins.iter().map(|r| r.node).collect(),
            Node::Srl { addr, .. } | Node::Ram { addr, .. } => addr.iter().map(|r| r.node).collect(),
            Node::Mux { sel, a, b, .. } => vec![sel.node, a.node, b.node],
            Node::Xor(a, b) | Node::And(a, b) => vec![a.node, b.node],
            Node::Wire { src, .. } => vec![src.node],
            Node::Pad { o, t, .. } => vec![o.node, t.node],
            Node::MultOut { mult, .. } => {
                let m = &self.mults[*mult];
                let mut d = Vec::new();
                if !m.preg {
                    if !m.areg {
                        d.extend(m.a.iter().map(|r| r.node));
                    }
                    if !m.breg {
                        d.extend(m.b.iter().map(|r| r.node));
                    }
                }
                d
            }
            _ => Vec::new(),
        }
    }

    /// Settle the combinational logic and update `s.outs` / `s.probes`, without a clock edge.
    /// Only the nodes whose inputs changed since the last call are evaluated again.
    pub fn eval(&self, s: &mut Session) {
        let get = |v: &[bool], r: Ref| v[r.node as usize] ^ r.inv;
        if s.fresh {
            s.fresh = false;
            s.applied.copy_from_slice(&s.ins);
            for &n in &self.order {
                if let Some(val) = self.node_value(n, &s.st, &s.ins) {
                    s.st.v[n as usize] = val;
                }
            }
        } else {
            for i in 0..s.sched.read_inputs.len() {
                let k = s.sched.read_inputs[i];
                if s.ins[k] != s.applied[k] {
                    s.applied[k] = s.ins[k];
                    for j in 0..s.sched.readers[k].len() {
                        let n = s.sched.readers[k][j];
                        s.schedule(n);
                    }
                }
            }
            for j in 0..s.sched.always.len() {
                let n = s.sched.always[j];
                s.schedule(n);
            }
            // Readers sit on higher levels than what they read: one pass, low to high.
            let mut lvl = s.low;
            while lvl <= s.high {
                if s.buckets[lvl].is_empty() {
                    lvl += 1;
                    continue;
                }
                let mut bucket = std::mem::take(&mut s.buckets[lvl]);
                for &n in &bucket {
                    s.queued[n as usize] = false;
                    let Some(val) = self.node_value(n, &s.st, &s.ins) else { continue };
                    if s.st.v[n as usize] != val {
                        s.st.v[n as usize] = val;
                        s.schedule_readers(n);
                        if s.watch.get(n as usize) == Some(&true) {
                            s.watch_hit = true;
                        }
                    }
                }
                bucket.clear();
                s.buckets[lvl] = bucket;
                lvl += 1;
            }
            (s.low, s.high) = (usize::MAX, 0);
        }
        for (o, (_, r, t)) in s.outs.iter_mut().zip(&self.outputs) {
            *o = match t {
                Some(t) if get(&s.st.v, *t) => Out3::Z,
                _ => Out3::from_bool(get(&s.st.v, *r)),
            };
        }
        for (p, r) in s.probes.iter_mut().zip(&self.probes) {
            *p = get(&s.st.v, *r);
        }
    }

    /// The value of combinational node `n` from the current state (`None`: a flip-flop).
    fn node_value(&self, n: u32, st: &SimState, ins: &[bool]) -> Option<bool> {
        let get = |v: &[bool], r: Ref| v[r.node as usize] ^ r.inv;
        let v = &st.v;
        Some(match &self.nodes[n as usize] {
            Node::Input(i) => ins[*i],
            Node::Lut { table, ins: pins } => {
                let idx = word(v, pins) as usize;
                (table >> idx) & 1 == 1
            }
            Node::Mux { sel, a, b, .. } => {
                if get(v, *sel) {
                    get(v, *a)
                } else {
                    get(v, *b)
                }
            }
            Node::Srl { addr, .. } => {
                let idx = word(v, addr) as usize;
                (st.srl[&n] >> idx) & 1 == 1
            }
            Node::Ram { mem, addr } => {
                let idx = word(v, addr) as usize;
                (st.mem[*mem] >> idx) & 1 == 1
            }
            Node::Xor(a, b) => get(v, *a) ^ get(v, *b),
            Node::And(a, b) => get(v, *a) & get(v, *b),
            Node::Wire { src, .. } => get(v, *src),
            Node::Pad { input, o, t } => {
                if get(v, *t) {
                    ins[*input]
                } else {
                    get(v, *o)
                }
            }
            Node::BramOut { bram, port, bit } => {
                let w = &st.bram_out[*bram][*port];
                w[*bit]
            }
            Node::MultOut { mult, bit } => {
                let m = &self.mults[*mult];
                let (ra, rb, rp) = st.mult_regs[*mult];
                let p = if m.preg {
                    rp
                } else {
                    let a = if m.areg { ra } else { sext18(word(v, &m.a)) };
                    let b = if m.breg { rb } else { sext18(word(v, &m.b)) };
                    a * b
                };
                (p >> bit) & 1 == 1
            }
            Node::Const(c) => *c,
            Node::Ff { .. } | Node::Pending => return None,
        })
    }

    /// The next values of flip-flops `ffs` (indexes into `self.ffs`), then the memories'
    /// writes, all from the values before the edge.
    fn clock_edge(&self, st: &mut SimState, next: &mut [bool], ffs: &[u32]) {
        let get = |v: &[bool], r: Ref| v[r.node as usize] ^ r.inv;
        for &j in ffs {
            let f = self.ffs[j as usize];
            if let Node::Ff { d, ce, sr, rev, srval, .. } = self.nodes[f as usize] {
                let cur = st.v[f as usize];
                next[j as usize] = if get(&st.v, sr) {
                    srval
                } else if get(&st.v, rev) {
                    !srval
                } else if get(&st.v, ce) {
                    get(&st.v, d)
                } else {
                    cur
                };
            }
        }
        for &n in &self.srls {
            if let Node::Srl { d, we, .. } = self.nodes[n as usize] {
                if get(&st.v, we) {
                    let s = st.srl.get_mut(&n).unwrap();
                    *s = (*s << 1) | get(&st.v, d) as u16;
                }
            }
        }
        // LUT RAM writes (all computed from pre-edge values).
        let writes: Vec<(usize, usize, bool)> = self
            .mems
            .iter()
            .enumerate()
            .filter(|(_, m)| m.we.iter().all(|r| get(&st.v, *r)) && !m.we.is_empty())
            .map(|(i, m)| (i, word(&st.v, &m.waddr) as usize, get(&st.v, m.d)))
            .collect();
        for (i, a, d) in writes {
            if d {
                st.mem[i] |= 1 << a;
            } else {
                st.mem[i] &= !(1 << a);
            }
        }
        // Block RAMs: both ports read the pre-edge contents, then port A writes, then B.
        for (bi, b) in self.brams.iter().enumerate() {
            let mut new_out = st.bram_out[bi].clone();
            let mut writes: Vec<(usize, usize, Vec<bool>, Vec<bool>)> = Vec::new();
            for (pi, p) in b.ports.iter().enumerate() {
                if !get(&st.v, p.en) {
                    continue;
                }
                let (d, pb) = super::pack::width_split(p.width);
                let addr = word(&st.v, &p.addr) as usize;
                let (data, datap) = &st.bram_data[bi];
                let mut out = vec![false; 36];
                for j in 0..d {
                    out[j] = data[addr * d + j];
                }
                for j in 0..pb {
                    out[32 + j] = datap[addr * pb + j];
                }
                let we = get(&st.v, p.we);
                let din: Vec<bool> = p.di.iter().map(|r| get(&st.v, *r)).collect();
                let dinp: Vec<bool> = p.dip.iter().map(|r| get(&st.v, *r)).collect();
                if get(&st.v, p.rst) {
                    new_out[pi] = p.srval.clone();
                } else if we {
                    match p.mode.as_str() {
                        "READ_FIRST" => new_out[pi] = out,
                        "NO_CHANGE" => {}
                        _ => {
                            let mut o = vec![false; 36];
                            o[..d].copy_from_slice(&din);
                            o[32..32 + pb].copy_from_slice(&dinp);
                            new_out[pi] = o;
                        }
                    }
                } else {
                    new_out[pi] = out;
                }
                if we {
                    writes.push((addr, p.width, din, dinp));
                }
            }
            let (data, datap) = &mut st.bram_data[bi];
            for (addr, w, din, dinp) in writes {
                let (d, pb) = super::pack::width_split(w);
                for j in 0..d {
                    data[addr * d + j] = din[j];
                }
                for j in 0..pb {
                    datap[addr * pb + j] = dinp[j];
                }
            }
            st.bram_out[bi] = new_out;
        }
        // Multiplier registers.
        for (mi, m) in self.mults.iter().enumerate() {
            let (ra, rb, rp) = st.mult_regs[mi];
            let a_now = sext18(word(&st.v, &m.a));
            let b_now = sext18(word(&st.v, &m.b));
            let a_q = if m.areg { ra } else { a_now };
            let b_q = if m.breg { rb } else { b_now };
            let reg = |cur: i64, d: i64, ce: Ref, rst: Ref| {
                if get(&st.v, rst) {
                    0
                } else if get(&st.v, ce) {
                    d
                } else {
                    cur
                }
            };
            let na = if m.areg { reg(ra, a_now, m.cea, m.rsta) } else { 0 };
            let nb = if m.breg { reg(rb, b_now, m.ceb, m.rstb) } else { 0 };
            let np = if m.preg { reg(rp, a_q * b_q, m.cep, m.rstp) } else { 0 };
            st.mult_regs[mi] = (na, nb, np);
        }
    }
}

/// Find the IOI bel of a package pin.
pub fn pad_bel(
    fabric: &crate::Fabric,
    edev: &ExpandedDevice,
    device: &str,
    package: &str,
    pin: &str,
) -> Result<BelCoord, String> {
    let (dev, _) = fabric.device(device).map_err(|e| e.to_string())?;
    let bond = dev.bonds.get(package).map(|(_, b)| *b).ok_or("unknown package")?;
    let pads =
        fabric.db.bonds[bond].pins.get(&pin.to_ascii_uppercase()).ok_or_else(|| format!("no pin {pin}"))?;
    pads.iter()
        .find(|p| edev.egrid.db.bel_slots[p.bel.slot].name.starts_with("IOI"))
        .map(|p| p.bel)
        .ok_or_else(|| format!("{pin} is not a user IO"))
}
