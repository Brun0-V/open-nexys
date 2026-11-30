//! Functional check of a generated bitstream.
//!
//! [`NetlistSim`] simulates the Yosys netlist (Xilinx library primitives) a bitstream was
//! made from; [`super::gatesim::Circuit`] simulates the bitstream itself, rebuilt from its
//! configuration bits. Running both cycle by cycle with the same inputs and comparing
//! outputs and flip-flops checks packing, placement bookkeeping, routing and bit
//! generation end to end.
//!
//! Both use the same single-clock, cycle-based model: every clock domain ticks together,
//! asynchronous set/reset acts like synchronous, DCM clock outputs and global buffer
//! outputs read as 0 when used as data, and `LOCKED` reads as 1.

use std::collections::HashMap;

use prjcombine_interconnect::coord::BelCoord;
use prjcombine_interconnect::db::{BelAttribute, BelAttributeType, BelInfo, BelInput, BelKind};
use prjcombine_virtex2::bitstream::Bitstream;
use prjcombine_virtex2::expanded::ExpandedDevice;

use super::gatesim::Out3;
use super::netlist::{Bit, Cell, Netlist, PortDir};
use super::pack::{addr_bits, ramb16_widths, width_split};
use crate::graph::tile_bit;

pub(crate) struct Reader<'a> {
    pub edev: &'a ExpandedDevice<'a>,
    pub bs: &'a Bitstream,
}

fn split_pin(pin: &str) -> (&str, Option<usize>) {
    match pin.find('[') {
        Some(i) => (&pin[..i], pin[i + 1..pin.len() - 1].parse().ok()),
        None => (pin, None),
    }
}

impl Reader<'_> {
    fn bel(
        &self,
        bel: BelCoord,
    ) -> (
        &prjcombine_interconnect::db::Bel,
        &prjcombine_interconnect::db::BelClass,
        Vec<prjcombine_virtex2::bitstream::BitRect>,
    ) {
        let db = self.edev.egrid.db;
        let tcrd = self.edev.egrid.bel_tile(bel);
        let tcls = &db.tile_classes[self.edev.egrid[tcrd].class];
        let BelInfo::Bel(b) = &tcls.bels[bel.slot] else { unreachable!() };
        let BelKind::Class(c) = db.bel_slots[bel.slot].kind else { unreachable!() };
        (b, &db.bel_classes[c], self.edev.tile_bits(tcrd).into_values().collect())
    }

    pub(crate) fn has_attr(&self, bel: BelCoord, name: &str) -> bool {
        let (b, class, _) = self.bel(bel);
        class
            .attributes
            .iter()
            .find(|(_, a)| a.name == name)
            .is_some_and(|(aid, _)| b.attributes.get(aid).is_some())
    }

    pub(crate) fn bits(&self, bel: BelCoord, name: &str) -> u64 {
        self.bitvec(bel, name).iter().take(64).enumerate().fold(0, |acc, (i, &b)| acc | ((b as u64) << i))
    }

    pub(crate) fn bitvec(&self, bel: BelCoord, name: &str) -> Vec<bool> {
        let (b, class, rects) = self.bel(bel);
        let Some((aid, _)) = class.attributes.iter().find(|(_, a)| a.name == name) else { return Vec::new() };
        match b.attributes.get(aid) {
            Some(BelAttribute::BitVec(bits)) => bits
                .iter()
                .map(|pb| tile_bit(&rects, pb.bit).map(|p| self.bs.get_bit(p)).unwrap_or(false) ^ pb.inv)
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn enum_val(&self, bel: BelCoord, name: &str) -> String {
        let db = self.edev.egrid.db;
        let (b, class, rects) = self.bel(bel);
        let Some((aid, ca)) = class.attributes.iter().find(|(_, a)| a.name == name) else {
            return String::new();
        };
        let Some(BelAttribute::Enum(e)) = b.attributes.get(aid) else { return String::new() };
        let BelAttributeType::Enum(ecls) = ca.typ else { return String::new() };
        let v: Vec<bool> = e
            .bits
            .iter()
            .map(|&tb| tile_bit(&rects, tb).map(|p| self.bs.get_bit(p)).unwrap_or(false))
            .collect();
        e.values
            .iter()
            .find(|(_, pat)| pat.iter().eq(v.iter().copied()))
            .map(|(vid, _)| db.enum_classes[ecls].values[vid].clone())
            .unwrap_or_default()
    }

    pub(crate) fn input_inverted(&self, bel: BelCoord, pin: &str) -> bool {
        let (b, class, rects) = self.bel(bel);
        let (pname, pidx) = split_pin(pin);
        let Some((id, ..)) = class.inputs.iter().find(|(_, n, idx, ..)| {
            *n == pname
                && match (idx, pidx) {
                    (prjcombine_entity::bundle_map::EntityBundleItemIndex::Single, None) => true,
                    (prjcombine_entity::bundle_map::EntityBundleItemIndex::Array { index, .. }, Some(i)) => {
                        *index == i
                    }
                    _ => false,
                }
        }) else {
            return false;
        };
        match b.inputs.get(id) {
            Some(BelInput::Invertible(_, pb)) => {
                tile_bit(&rects, pb.bit).map(|p| self.bs.get_bit(p)).unwrap_or(false) ^ pb.inv
            }
            Some(BelInput::Fixed(p)) => p.inv,
            None => false,
        }
    }
}

// ----------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum S {
    N(usize),
    K(bool),
}

fn s(b: Bit) -> S {
    match b {
        Bit::Net(n) => S::N(n as usize),
        Bit::Const(c) => S::K(c),
        Bit::Undef => S::K(false),
    }
}

/// A combinational evaluator.
#[derive(Debug, Clone)]
enum Ev {
    Lut {
        ins: Vec<S>,
        init: u64,
        out: usize,
    },
    /// `s ? a : b`
    Mux {
        sel: S,
        a: S,
        b: S,
        out: usize,
    },
    Xor(S, S, usize),
    And(S, S, usize),
    Copy(S, usize),
    Const(bool, usize),
    /// Read of LUT RAM / shift register `mem` at `addr`.
    MemRead {
        mem: usize,
        addr: Vec<S>,
        out: usize,
    },
    /// Multiplier output (all bits).
    Mult {
        m: usize,
        outs: Vec<Option<usize>>,
    },
    /// Bidirectional pad as seen from the fabric.
    Pad {
        input: Option<usize>,
        t: S,
        i: S,
        out: usize,
    },
}

impl Ev {
    fn inputs(&self, mults: &[MultCell]) -> Vec<S> {
        match self {
            Ev::Lut { ins, .. } => ins.clone(),
            Ev::Mux { sel, a, b, .. } => vec![*sel, *a, *b],
            Ev::Xor(a, b, _) | Ev::And(a, b, _) => vec![*a, *b],
            Ev::Copy(a, _) => vec![*a],
            Ev::Const(..) => Vec::new(),
            Ev::MemRead { addr, .. } => addr.clone(),
            Ev::Mult { m, .. } => {
                let c = &mults[*m];
                let mut v = Vec::new();
                if !c.preg {
                    if !c.areg {
                        v.extend(&c.a);
                    }
                    if !c.breg {
                        v.extend(&c.b);
                    }
                }
                v
            }
            Ev::Pad { t, i, .. } => vec![*t, *i],
        }
    }
    fn outputs(&self) -> Vec<usize> {
        match self {
            Ev::Lut { out, .. }
            | Ev::Mux { out, .. }
            | Ev::Xor(_, _, out)
            | Ev::And(_, _, out)
            | Ev::Copy(_, out)
            | Ev::Const(_, out)
            | Ev::MemRead { out, .. }
            | Ev::Pad { out, .. } => vec![*out],
            Ev::Mult { outs, .. } => outs.iter().flatten().copied().collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct FfCell {
    d: S,
    ce: S,
    sr: Option<S>,
    srval: bool,
    q: usize,
    init: bool,
}

#[derive(Debug, Clone)]
enum MemKind {
    /// LUT RAM: write `d` at `waddr` when `we`.
    Ram { waddr: Vec<S>, d: S, we: S },
    /// Shift register: shift `d` in when `ce`.
    Srl { d: S, ce: S },
}

#[derive(Debug, Clone)]
struct MemCell {
    init: u64,
    kind: MemKind,
}

#[derive(Debug, Clone)]
struct BramPortCell {
    width: usize,
    addr: Vec<S>,
    di: Vec<S>,
    dip: Vec<S>,
    do_: Vec<Option<usize>>,
    dop: Vec<Option<usize>>,
    we: S,
    en: S,
    ssr: S,
    init: Vec<bool>,
    srval: Vec<bool>,
    mode: String,
}

#[derive(Debug, Clone)]
struct BramCell {
    data: Vec<bool>,
    datap: Vec<bool>,
    ports: Vec<BramPortCell>,
}

#[derive(Debug, Clone)]
struct MultCell {
    a: Vec<S>,
    b: Vec<S>,
    areg: bool,
    breg: bool,
    preg: bool,
    cea: S,
    ceb: S,
    cep: S,
    rsta: S,
    rstb: S,
    rstp: S,
}

/// Reference simulation of the Yosys netlist (Xilinx primitives).
pub struct NetlistSim<'a> {
    nl: &'a Netlist,
    evs: Vec<Ev>,
    ffs: Vec<FfCell>,
    mems: Vec<MemCell>,
    brams: Vec<BramCell>,
    mults: Vec<MultCell>,
    nnets: usize,
    /// Bidirectional ports: port name → index of the `Pad` evaluator's input slot.
    pad_ports: Vec<(String, usize)>,
}

fn sext18(x: u64) -> i64 {
    let x = (x & 0x3ffff) as i64;
    if x & 0x20000 != 0 { x - 0x40000 } else { x }
}

fn init_bits(c: &Cell, name: &str, width: usize) -> u64 {
    let v = c.param_bits(name, width);
    v.iter().enumerate().fold(0u64, |a, (i, &b)| a | ((b as u64) << i))
}

impl<'a> NetlistSim<'a> {
    pub fn new(nl: &'a Netlist) -> Result<Self, String> {
        let nnets = nl
            .cells
            .iter()
            .flat_map(|c| c.conns.values().flatten())
            .chain(nl.ports.iter().map(|p| &p.bit))
            .filter_map(|b| if let Bit::Net(n) = b { Some(*n as usize) } else { None })
            .max()
            .unwrap_or(0)
            + 1;
        let mut sim = NetlistSim {
            nl,
            evs: Vec::new(),
            ffs: Vec::new(),
            mems: Vec::new(),
            brams: Vec::new(),
            mults: Vec::new(),
            nnets,
            pad_ports: Vec::new(),
        };
        let out = |b: Bit| -> Option<usize> {
            match b {
                Bit::Net(n) => Some(n as usize),
                _ => None,
            }
        };
        let port_of_net: HashMap<u32, &str> = nl
            .ports
            .iter()
            .filter_map(|p| if let Bit::Net(n) = p.bit { Some((n, p.name.as_str())) } else { None })
            .collect();
        for c in &nl.cells {
            let t = c.typ.as_str();
            let o = out(c.pin("O"));
            match t {
                "LUT1" | "LUT2" | "LUT3" | "LUT4" | "LUT5" | "LUT6" => {
                    let k = (t.as_bytes()[3] - b'0') as usize;
                    let ins = (0..k).map(|j| s(c.pin(&format!("I{j}")))).collect();
                    if let Some(o) = o {
                        sim.evs.push(Ev::Lut { ins, init: c.param("INIT"), out: o });
                    }
                }
                "INV" => {
                    if let Some(o) = o {
                        sim.evs.push(Ev::Lut { ins: vec![s(c.pin("I"))], init: 0b01, out: o });
                    }
                }
                "BUF" | "IBUF" | "IBUFG" | "OBUF" => {
                    if let Some(o) = o {
                        sim.evs.push(Ev::Copy(s(c.pin("I")), o));
                    }
                }
                // Clock buffers: their outputs only clock things in this model.
                "BUFG" | "BUFGP" => {
                    if let Some(o) = o {
                        sim.evs.push(Ev::Const(false, o));
                    }
                }
                "OBUFT" => {}
                "IOBUF" => {
                    if let Some(o) = out(c.pin("O")) {
                        let port = match c.pin("IO") {
                            Bit::Net(n) => port_of_net.get(&n).map(|s| s.to_string()),
                            _ => None,
                        }
                        .ok_or_else(|| format!("{}: IO not connected to a port", c.name))?;
                        let slot = sim.pad_ports.len();
                        sim.pad_ports.push((port, slot));
                        sim.evs.push(Ev::Pad {
                            input: Some(slot),
                            t: s(c.pin("T")),
                            i: s(c.pin("I")),
                            out: o,
                        });
                    }
                }
                "VCC" => {
                    if let Some(p) = out(c.pin("P")) {
                        sim.evs.push(Ev::Const(true, p));
                    }
                }
                "GND" => {
                    if let Some(g) = out(c.pin("G")) {
                        sim.evs.push(Ev::Const(false, g));
                    }
                }
                "MUXCY" | "MUXCY_L" => {
                    if let Some(o) = out(c.pin(if t == "MUXCY" { "O" } else { "LO" })) {
                        sim.evs.push(Ev::Mux {
                            sel: s(c.pin("S")),
                            a: s(c.pin("CI")),
                            b: s(c.pin("DI")),
                            out: o,
                        });
                    }
                }
                "XORCY" | "XORCY_L" => {
                    if let Some(o) = out(c.pin(if t == "XORCY" { "O" } else { "LO" })) {
                        sim.evs.push(Ev::Xor(s(c.pin("LI")), s(c.pin("CI")), o));
                    }
                }
                "MULT_AND" => {
                    if let Some(o) = out(c.pin("LO")) {
                        sim.evs.push(Ev::And(s(c.pin("I0")), s(c.pin("I1")), o));
                    }
                }
                "MUXF5" | "MUXF6" | "MUXF7" | "MUXF8" => {
                    if let Some(o) = o {
                        sim.evs.push(Ev::Mux {
                            sel: s(c.pin("S")),
                            a: s(c.pin("I1")),
                            b: s(c.pin("I0")),
                            out: o,
                        });
                    }
                }
                _ if t.starts_with("FD") => {
                    let (srpin, srval) = match t {
                        "FD" | "FDE" => ("", false),
                        "FDRE" | "FDR" => ("R", false),
                        "FDSE" | "FDS" => ("S", true),
                        "FDCE" | "FDC" => ("CLR", false),
                        "FDPE" | "FDP" => ("PRE", true),
                        _ => return Err(format!("{}: {t} is not simulated", c.name)),
                    };
                    let Some(q) = out(c.pin("Q")) else { continue };
                    let ce = match c.pin("CE") {
                        Bit::Undef => S::K(true),
                        b => s(b),
                    };
                    let sr = if srpin.is_empty() { None } else { Some(s(c.pin(srpin))) };
                    sim.ffs.push(FfCell {
                        d: s(c.pin("D")),
                        ce,
                        sr,
                        srval,
                        q,
                        init: c.param("INIT") & 1 == 1,
                    });
                }
                "RAM16X1S" | "RAM32X1S" | "RAM64X1S" => {
                    let ab = match t {
                        "RAM16X1S" => 4,
                        "RAM32X1S" => 5,
                        _ => 6,
                    };
                    let addr: Vec<S> = (0..ab).map(|j| s(c.pin(&format!("A{j}")))).collect();
                    let m = sim.mems.len();
                    sim.mems.push(MemCell {
                        init: init_bits(c, "INIT", 1 << ab),
                        kind: MemKind::Ram { waddr: addr.clone(), d: s(c.pin("D")), we: s(c.pin("WE")) },
                    });
                    if let Some(o) = o {
                        sim.evs.push(Ev::MemRead { mem: m, addr, out: o });
                    }
                }
                "RAM16X1D" => {
                    let a: Vec<S> = (0..4).map(|j| s(c.pin(&format!("A{j}")))).collect();
                    let dpra: Vec<S> = (0..4).map(|j| s(c.pin(&format!("DPRA{j}")))).collect();
                    let m = sim.mems.len();
                    sim.mems.push(MemCell {
                        init: init_bits(c, "INIT", 16),
                        kind: MemKind::Ram { waddr: a.clone(), d: s(c.pin("D")), we: s(c.pin("WE")) },
                    });
                    if let Some(o) = out(c.pin("SPO")) {
                        sim.evs.push(Ev::MemRead { mem: m, addr: a, out: o });
                    }
                    if let Some(o) = out(c.pin("DPO")) {
                        sim.evs.push(Ev::MemRead { mem: m, addr: dpra, out: o });
                    }
                }
                "SRL16" | "SRL16E" => {
                    let a: Vec<S> = (0..4).map(|j| s(c.pin(&format!("A{j}")))).collect();
                    let ce = if t == "SRL16" { S::K(true) } else { s(c.pin("CE")) };
                    let m = sim.mems.len();
                    sim.mems.push(MemCell {
                        init: init_bits(c, "INIT", 16),
                        kind: MemKind::Srl { d: s(c.pin("D")), ce },
                    });
                    if let Some(q) = out(c.pin("Q")) {
                        sim.evs.push(Ev::MemRead { mem: m, addr: a, out: q });
                    }
                }
                _ if t.starts_with("RAMB16_S") => {
                    let (wa, wb) =
                        ramb16_widths(t).ok_or_else(|| format!("{}: unknown block RAM", c.name))?;
                    let dual = wb.is_some();
                    let mut ports = Vec::new();
                    let list: Vec<(&str, usize)> =
                        if dual { vec![("A", wa), ("B", wb.unwrap())] } else { vec![("", wa)] };
                    for (lib, w) in list {
                        let (d, pb) = width_split(w);
                        let ab = addr_bits(w);
                        let pins = |n: &str, k: usize| -> Vec<S> {
                            let v = c.pins(n);
                            (0..k).map(|j| v.get(j).map_or(S::K(false), |b| s(*b))).collect()
                        };
                        let outs = |n: &str, k: usize| -> Vec<Option<usize>> {
                            let v = c.pins(n);
                            (0..k).map(|j| v.get(j).and_then(|b| out(*b))).collect()
                        };
                        let pin_or = |n: &str, def: bool| match c.pin(n) {
                            Bit::Undef => S::K(def),
                            b => s(b),
                        };
                        let suffix = if dual { format!("_{lib}") } else { String::new() };
                        let p36 = |name: &str| {
                            let v = c.param_bits(name, d + pb);
                            let mut o = vec![false; 36];
                            o[..d].copy_from_slice(&v[..d]);
                            o[32..32 + pb].copy_from_slice(&v[d..]);
                            o
                        };
                        ports.push(BramPortCell {
                            width: w,
                            addr: pins(&format!("ADDR{lib}"), ab),
                            di: pins(&format!("DI{lib}"), d),
                            dip: pins(&format!("DIP{lib}"), pb),
                            do_: outs(&format!("DO{lib}"), d),
                            dop: outs(&format!("DOP{lib}"), pb),
                            we: pin_or(&format!("WE{lib}"), false),
                            en: pin_or(&format!("EN{lib}"), true),
                            ssr: pin_or(&format!("SSR{lib}"), false),
                            init: p36(&format!("INIT{suffix}")),
                            srval: p36(&format!("SRVAL{suffix}")),
                            mode: c
                                .param_str(&format!("WRITE_MODE{suffix}"))
                                .unwrap_or_else(|| "WRITE_FIRST".into()),
                        });
                    }
                    let mut data = vec![false; 16384];
                    for blk in 0..64 {
                        data[blk * 256..blk * 256 + 256]
                            .copy_from_slice(&c.param_bits(&format!("INIT_{blk:02X}"), 256));
                    }
                    let mut datap = vec![false; 2048];
                    for blk in 0..8 {
                        datap[blk * 256..blk * 256 + 256]
                            .copy_from_slice(&c.param_bits(&format!("INITP_{blk:02X}"), 256));
                    }
                    sim.brams.push(BramCell { data, datap, ports });
                }
                "MULT18X18" | "MULT18X18S" | "MULT18X18SIO" => {
                    let pins18 = |n: &str| -> Vec<S> {
                        let v = c.pins(n);
                        (0..18).map(|j| v.get(j).map_or(S::K(false), |b| s(*b))).collect()
                    };
                    let pin_or = |n: &str, def: bool| match c.pin(n) {
                        Bit::Undef => S::K(def),
                        b => s(b),
                    };
                    let (areg, breg, preg) = match t {
                        "MULT18X18" => (false, false, false),
                        "MULT18X18S" => (false, false, true),
                        _ => (c.param("AREG") & 1 == 1, c.param("BREG") & 1 == 1, c.param("PREG") & 1 == 1),
                    };
                    let (cep, rstp) = if t == "MULT18X18S" {
                        (pin_or("CE", true), pin_or("R", false))
                    } else {
                        (pin_or("CEP", true), pin_or("RSTP", false))
                    };
                    let m = sim.mults.len();
                    sim.mults.push(MultCell {
                        a: pins18("A"),
                        b: pins18("B"),
                        areg,
                        breg,
                        preg,
                        cea: pin_or("CEA", true),
                        ceb: pin_or("CEB", true),
                        cep,
                        rsta: pin_or("RSTA", false),
                        rstb: pin_or("RSTB", false),
                        rstp,
                    });
                    let p = c.pins("P");
                    sim.evs.push(Ev::Mult {
                        m,
                        outs: (0..36).map(|j| p.get(j).and_then(|b| out(*b))).collect(),
                    });
                }
                "DCM_SP" | "DCM" => {
                    for (pin, b) in &c.conns {
                        for bit in b {
                            if let Bit::Net(n) = bit {
                                if super::dcm::DLL_OUTPUTS.contains(&pin.as_str())
                                    || super::dcm::DFS_OUTPUTS.contains(&pin.as_str())
                                    || pin == "LOCKED"
                                {
                                    sim.evs.push(Ev::Const(pin == "LOCKED", *n as usize));
                                } else if matches!(pin.as_str(), "PSDONE" | "STATUS") {
                                    sim.evs.push(Ev::Const(false, *n as usize));
                                }
                            }
                        }
                    }
                }
                "$scopeinfo" => {}
                _ => return Err(format!("{}: {t} is not simulated", c.name)),
            }
        }
        // Topological order of the evaluators.
        let mut producer: HashMap<usize, usize> = HashMap::new();
        for (i, e) in sim.evs.iter().enumerate() {
            for o in e.outputs() {
                producer.insert(o, i);
            }
        }
        let n = sim.evs.len();
        let mut state = vec![0u8; n];
        let mut order = Vec::with_capacity(n);
        for start in 0..n {
            if state[start] != 0 {
                continue;
            }
            let mut stack = vec![(start, false)];
            while let Some((e, expanded)) = stack.pop() {
                if expanded {
                    state[e] = 2;
                    order.push(e);
                    continue;
                }
                match state[e] {
                    2 => continue,
                    1 => return Err("combinational loop in the netlist".into()),
                    _ => {}
                }
                state[e] = 1;
                stack.push((e, true));
                for i in sim.evs[e].inputs(&sim.mults) {
                    if let S::N(net) = i {
                        if let Some(&p) = producer.get(&net) {
                            if state[p] == 0 {
                                stack.push((p, false));
                            } else if state[p] == 1 {
                                return Err("combinational loop in the netlist".into());
                            }
                        }
                    }
                }
            }
        }
        sim.evs = order.into_iter().map(|i| sim.evs[i].clone()).collect();
        Ok(sim)
    }

    /// Simulate `cycles` cycles with `stim[cycle][input]` on the ports named in `inputs`.
    /// Returns, per cycle: the `outputs` (three-valued) and the values of `sample` nets,
    /// both taken before the clock edge.
    pub fn run(
        &mut self,
        inputs: &[String],
        outputs: &[String],
        sample: &[u32],
        cycles: usize,
        stim: &[Vec<bool>],
    ) -> Vec<(Vec<Out3>, Vec<bool>)> {
        let nl = self.nl;
        let mut v = vec![false; self.nnets];
        let get = |v: &[bool], x: S| match x {
            S::N(n) => v[n],
            S::K(c) => c,
        };
        for f in &self.ffs {
            v[f.q] = f.init;
        }
        let mut mem: Vec<u64> = self.mems.iter().map(|m| m.init).collect();
        let mut bdata: Vec<(Vec<bool>, Vec<bool>)> =
            self.brams.iter().map(|b| (b.data.clone(), b.datap.clone())).collect();
        let mut bout: Vec<Vec<Vec<bool>>> =
            self.brams.iter().map(|b| b.ports.iter().map(|p| p.init.clone()).collect()).collect();
        let mut mregs: Vec<(i64, i64, i64)> = vec![(0, 0, 0); self.mults.len()];
        // Input ports (plain nets) and bidirectional pads.
        let in_nets: Vec<Option<usize>> = inputs
            .iter()
            .map(|name| {
                nl.ports
                    .iter()
                    .find(|p| p.name == *name && p.dir == PortDir::Input)
                    .and_then(|p| if let Bit::Net(n) = p.bit { Some(n as usize) } else { None })
            })
            .collect();
        let pad_in: Vec<Option<usize>> =
            self.pad_ports.iter().map(|(port, _)| inputs.iter().position(|n| n == port)).collect();
        // Outputs: (data, enable) by the buffer driving the port.
        let out_desc: Vec<(S, Option<S>)> = outputs
            .iter()
            .map(|name| {
                let pbit = nl.ports.iter().find(|p| p.name == *name).map(|p| p.bit).unwrap_or(Bit::Undef);
                for c in &nl.cells {
                    match c.typ.as_str() {
                        "OBUF" if c.pin("O") == pbit => return (s(c.pin("I")), None),
                        "OBUFT" if c.pin("O") == pbit => return (s(c.pin("I")), Some(s(c.pin("T")))),
                        "IOBUF" if c.pin("IO") == pbit => return (s(c.pin("I")), Some(s(c.pin("T")))),
                        _ => {}
                    }
                }
                (s(pbit), None)
            })
            .collect();
        let mut trace = Vec::with_capacity(cycles);
        for row in stim.iter().take(cycles) {
            for (i, n) in in_nets.iter().enumerate() {
                if let Some(n) = n {
                    v[*n] = row[i];
                }
            }
            // Block RAM outputs are state: refresh their nets before the logic they feed.
            for (bi, b) in self.brams.iter().enumerate() {
                for (pi, p) in b.ports.iter().enumerate() {
                    let (d, _) = width_split(p.width);
                    for (j, o) in p.do_.iter().enumerate() {
                        if let Some(o) = o {
                            v[*o] = bout[bi][pi][j];
                        }
                    }
                    for (j, o) in p.dop.iter().enumerate() {
                        if let Some(o) = o {
                            v[*o] = bout[bi][pi][32 + j];
                        }
                    }
                    let _ = d;
                }
            }
            for e in &self.evs {
                match e {
                    Ev::Lut { ins, init, out } => {
                        let idx =
                            ins.iter().enumerate().fold(0u64, |a, (j, x)| a | ((get(&v, *x) as u64) << j));
                        v[*out] = (init >> idx) & 1 == 1;
                    }
                    Ev::Mux { sel, a, b, out } => {
                        v[*out] = if get(&v, *sel) { get(&v, *a) } else { get(&v, *b) }
                    }
                    Ev::Xor(a, b, out) => v[*out] = get(&v, *a) ^ get(&v, *b),
                    Ev::And(a, b, out) => v[*out] = get(&v, *a) & get(&v, *b),
                    Ev::Copy(a, out) => v[*out] = get(&v, *a),
                    Ev::Const(c, out) => v[*out] = *c,
                    Ev::MemRead { mem: m, addr, out } => {
                        let idx =
                            addr.iter().enumerate().fold(0u64, |a, (j, x)| a | ((get(&v, *x) as u64) << j));
                        v[*out] = (mem[*m] >> idx) & 1 == 1;
                    }
                    Ev::Mult { m, outs } => {
                        let c = &self.mults[*m];
                        let (ra, rb, rp) = mregs[*m];
                        let word = |xs: &[S], v: &[bool]| {
                            xs.iter().enumerate().fold(0u64, |a, (j, x)| a | ((get(v, *x) as u64) << j))
                        };
                        let p = if c.preg {
                            rp
                        } else {
                            let a = if c.areg { ra } else { sext18(word(&c.a, &v)) };
                            let b = if c.breg { rb } else { sext18(word(&c.b, &v)) };
                            a * b
                        };
                        for (j, o) in outs.iter().enumerate() {
                            if let Some(o) = o {
                                v[*o] = (p >> j) & 1 == 1;
                            }
                        }
                    }
                    Ev::Pad { input, t, i, out } => {
                        v[*out] = if get(&v, *t) {
                            input.and_then(|slot| pad_in[slot]).is_some_and(|k| row[k])
                        } else {
                            get(&v, *i)
                        };
                    }
                }
            }
            let outs: Vec<Out3> = out_desc
                .iter()
                .map(|(d, t)| match t {
                    Some(t) if get(&v, *t) => Out3::Z,
                    _ => Out3::from_bool(get(&v, *d)),
                })
                .collect();
            trace.push((outs, sample.iter().map(|&n| v[n as usize]).collect()));

            // --- clock edge ---------------------------------------------------------------
            let next: Vec<(usize, bool)> = self
                .ffs
                .iter()
                .map(|f| {
                    let cur = v[f.q];
                    let val = if f.sr.is_some_and(|x| get(&v, x)) {
                        f.srval
                    } else if get(&v, f.ce) {
                        get(&v, f.d)
                    } else {
                        cur
                    };
                    (f.q, val)
                })
                .collect();
            for (i, m) in self.mems.iter().enumerate() {
                match &m.kind {
                    MemKind::Ram { waddr, d, we } => {
                        if get(&v, *we) {
                            let a = waddr
                                .iter()
                                .enumerate()
                                .fold(0u64, |acc, (j, x)| acc | ((get(&v, *x) as u64) << j));
                            if get(&v, *d) {
                                mem[i] |= 1 << a;
                            } else {
                                mem[i] &= !(1 << a);
                            }
                        }
                    }
                    MemKind::Srl { d, ce } => {
                        if get(&v, *ce) {
                            mem[i] = ((mem[i] << 1) | get(&v, *d) as u64) & 0xffff;
                        }
                    }
                }
            }
            for (bi, b) in self.brams.iter().enumerate() {
                let mut writes = Vec::new();
                for (pi, p) in b.ports.iter().enumerate() {
                    if !get(&v, p.en) {
                        continue;
                    }
                    let (d, pb) = width_split(p.width);
                    let addr =
                        p.addr.iter().enumerate().fold(0usize, |a, (j, x)| a | ((get(&v, *x) as usize) << j));
                    let (data, datap) = &bdata[bi];
                    let mut out = vec![false; 36];
                    for j in 0..d {
                        out[j] = data[addr * d + j];
                    }
                    for j in 0..pb {
                        out[32 + j] = datap[addr * pb + j];
                    }
                    let we = get(&v, p.we);
                    let din: Vec<bool> = p.di.iter().map(|x| get(&v, *x)).collect();
                    let dinp: Vec<bool> = p.dip.iter().map(|x| get(&v, *x)).collect();
                    if get(&v, p.ssr) {
                        bout[bi][pi] = p.srval.clone();
                    } else if we {
                        match p.mode.as_str() {
                            "READ_FIRST" => bout[bi][pi] = out,
                            "NO_CHANGE" => {}
                            _ => {
                                let mut o = vec![false; 36];
                                o[..d].copy_from_slice(&din);
                                o[32..32 + pb].copy_from_slice(&dinp);
                                bout[bi][pi] = o;
                            }
                        }
                    } else {
                        bout[bi][pi] = out;
                    }
                    if we {
                        writes.push((addr, p.width, din, dinp));
                    }
                }
                let (data, datap) = &mut bdata[bi];
                for (addr, w, din, dinp) in writes {
                    let (d, pb) = width_split(w);
                    for j in 0..d {
                        data[addr * d + j] = din[j];
                    }
                    for j in 0..pb {
                        datap[addr * pb + j] = dinp[j];
                    }
                }
            }
            for (mi, c) in self.mults.iter().enumerate() {
                let (ra, rb, rp) = mregs[mi];
                let word =
                    |xs: &[S]| xs.iter().enumerate().fold(0u64, |a, (j, x)| a | ((get(&v, *x) as u64) << j));
                let a_now = sext18(word(&c.a));
                let b_now = sext18(word(&c.b));
                let a_q = if c.areg { ra } else { a_now };
                let b_q = if c.breg { rb } else { b_now };
                let reg = |cur: i64, d: i64, ce: S, rst: S| {
                    if get(&v, rst) {
                        0
                    } else if get(&v, ce) {
                        d
                    } else {
                        cur
                    }
                };
                let na = if c.areg { reg(ra, a_now, c.cea, c.rsta) } else { 0 };
                let nb = if c.breg { reg(rb, b_now, c.ceb, c.rstb) } else { 0 };
                let np = if c.preg { reg(rp, a_q * b_q, c.cep, c.rstp) } else { 0 };
                mregs[mi] = (na, nb, np);
            }
            for (q, val) in next {
                v[q] = val;
            }
        }
        trace
    }
}
