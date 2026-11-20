//! Functional check of a generated bitstream.
//!
//! [`BitCircuit::extract`] rebuilds the circuit *from configuration bits only*:
//! LUT tables and flip-flop modes from slice attributes, and every slice/IO input
//! traced back through the switches that are turned on. [`NetlistSim`] simulates the
//! Yosys netlist the bitstream was made from. Running both cycle by cycle with the
//! same inputs and comparing outputs checks packing, placement bookkeeping, routing and
//! bit generation end to end.

use std::collections::{BTreeMap, HashMap};

use prjcombine_interconnect::coord::BelCoord;
use prjcombine_interconnect::db::{BelAttribute, BelAttributeType, BelInfo, BelInput, BelKind};
use prjcombine_virtex2::bitstream::Bitstream;
use prjcombine_virtex2::expanded::ExpandedDevice;

use super::netlist::{Bit, Netlist};
use crate::graph::{NodeId, RoutingGraph, tile_bit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Src {
    Const(bool),
    Port(usize),
    /// Slice index, output: 0 = X, 1 = Y, 2 = XQ, 3 = YQ.
    Slice(usize, u8),
    Clock,
}

#[derive(Debug, Clone, Copy)]
pub struct Pin {
    pub src: Src,
    pub inv: bool,
}

#[derive(Debug, Clone)]
struct SimSlice {
    lut: [u16; 2],
    lut_in: [[Pin; 4]; 2],
    /// D from LUT (true) or from BX/BY.
    d_from_lut: [bool; 2],
    bxy: [Pin; 2],
    init: [bool; 2],
    srval: [bool; 2],
    ce: Pin,
    sr: Pin,
    has_ff: [bool; 2],
}

/// Output values per cycle, by port name.
pub type OutputTrace = Vec<BTreeMap<String, bool>>;

pub struct BitCircuit {
    slices: Vec<SimSlice>,
    pub inputs: Vec<String>,
    pub outputs: Vec<(String, Pin)>,
}

pub(crate) struct Reader<'a> {
    pub edev: &'a ExpandedDevice<'a>,
    pub bs: &'a Bitstream,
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
        let (b, class, rects) = self.bel(bel);
        let Some((aid, _)) = class.attributes.iter().find(|(_, a)| a.name == name) else { return 0 };
        match b.attributes.get(aid) {
            Some(BelAttribute::BitVec(bits)) => bits.iter().enumerate().fold(0, |acc, (i, pb)| {
                let raw = tile_bit(&rects, pb.bit).map(|p| self.bs.get_bit(p)).unwrap_or(false);
                acc | (((raw ^ pb.inv) as u64) << i)
            }),
            _ => 0,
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
        let Some((id, ..)) = class.inputs.iter().find(|(_, n, ..)| *n == pin) else { return false };
        match b.inputs.get(id) {
            Some(BelInput::Invertible(_, pb)) => {
                tile_bit(&rects, pb.bit).map(|p| self.bs.get_bit(p)).unwrap_or(false) ^ pb.inv
            }
            Some(BelInput::Fixed(p)) => p.inv,
            None => false,
        }
    }
}

impl BitCircuit {
    /// `slices`: the slice sites to read; `ports`: (port name, IOI bel, is_output); `clock_pads`
    /// IOI bels whose CLKPAD is the clock.
    pub fn extract(
        edev: &ExpandedDevice,
        g: &RoutingGraph,
        bs: &Bitstream,
        slices: &[BelCoord],
        ports: &[(String, BelCoord, bool)],
    ) -> Result<Self, String> {
        let rd = Reader { edev, bs };
        let mut src_of: HashMap<NodeId, Src> = HashMap::new();
        let out_wires = |bel: BelCoord, pin: &str| -> Vec<NodeId> {
            super::output_wires(edev, bel, pin)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|w| g.lookup(edev, w))
                .collect()
        };
        for (i, &bel) in slices.iter().enumerate() {
            for (k, pin) in ["X", "Y", "XQ", "YQ"].iter().enumerate() {
                for n in out_wires(bel, pin) {
                    src_of.insert(n, Src::Slice(i, k as u8));
                }
            }
        }
        let mut inputs = Vec::new();
        for (name, bel, is_out) in ports {
            if !is_out {
                for n in out_wires(*bel, "I") {
                    src_of.insert(n, Src::Port(inputs.len()));
                }
                for n in out_wires(*bel, "CLKPAD") {
                    src_of.insert(n, Src::Clock);
                }
                inputs.push(name.clone());
            }
        }
        // Trace a pin back to its source through the switches that are on.
        let trace = |start: NodeId| -> Result<Pin, String> {
            let mut cur = start;
            let mut inv = false;
            for _ in 0..200 {
                if let Some(&s) = src_of.get(&cur) {
                    return Ok(Pin { src: s, inv });
                }
                let fanin = &g.fanin[cur as usize];
                let matches = |e: u32| g.config_matches(bs, e);
                let on: Vec<u32> = fanin.iter().copied().filter(|&e| g.edge_on(bs, e)).collect();
                let e = match on.as_slice() {
                    [e] => *e,
                    [] => {
                        // A lone programmable inverter decides polarity either way.
                        if let [e] = fanin.as_slice() {
                            if g.edges[*e as usize].proginv {
                                if !matches(*e) {
                                    inv = !inv;
                                }
                                cur = g.edges[*e as usize].from;
                                continue;
                            }
                        }
                        let quiet: Vec<u32> = fanin.iter().copied().filter(|&e| matches(e)).collect();
                        match quiet.as_slice() {
                            [e] => *e,
                            // Unconfigured interconnect input: the mux pull-up.
                            _ => return Ok(Pin { src: Src::Const(true), inv }),
                        }
                    }
                    _ => return Err(format!("{} has several drivers", g.name(edev, cur))),
                };
                cur = g.edges[e as usize].from;
            }
            Err(format!("trace from {} did not terminate", g.name(edev, start)))
        };
        let pin_of = |bel: BelCoord, pin: &str| -> Result<Pin, String> {
            let db = edev.egrid.db;
            let BelKind::Class(c) = db.bel_slots[bel.slot].kind else { unreachable!() };
            let class = &db.bel_classes[c];
            let (id, ..) = class.inputs.iter().find(|(_, n, ..)| *n == pin).ok_or("no pin")?;
            let w = edev.egrid.get_bel_input(bel, id).wire;
            let n = g.lookup(edev, w).ok_or("pin not in graph")?;
            let mut p = trace(n)?;
            p.inv ^= rd.input_inverted(bel, pin);
            Ok(p)
        };

        let mut out = Vec::new();
        for &bel in slices {
            let mut s = SimSlice {
                lut: [rd.bits(bel, "F") as u16, rd.bits(bel, "G") as u16],
                lut_in: [[Pin { src: Src::Const(true), inv: false }; 4]; 2],
                d_from_lut: [rd.enum_val(bel, "DXMUX") == "X", rd.enum_val(bel, "DYMUX") == "Y"],
                bxy: [pin_of(bel, "BX")?, pin_of(bel, "BY")?],
                init: [rd.bits(bel, "FFX_INIT") == 1, rd.bits(bel, "FFY_INIT") == 1],
                srval: [rd.bits(bel, "FFX_SRVAL") == 1, rd.bits(bel, "FFY_SRVAL") == 1],
                ce: pin_of(bel, "CE")?,
                sr: pin_of(bel, "SR")?,
                has_ff: [false; 2],
            };
            for (k, l) in ["F", "G"].iter().enumerate() {
                for (i, slot) in s.lut_in[k].iter_mut().enumerate() {
                    *slot = pin_of(bel, &format!("{l}{}", i + 1))?;
                }
            }
            let clk = pin_of(bel, "CLK")?;
            let clocked = clk.src == Src::Clock;
            s.has_ff = [clocked, clocked];
            for (k, m) in ["FXMUX", "GYMUX"].iter().enumerate() {
                let v = rd.enum_val(bel, m);
                if !(v.is_empty() || v == ["F", "G"][k]) {
                    return Err(format!("unsupported {m}={v}"));
                }
            }
            out.push(s);
        }
        let mut outputs = Vec::new();
        for (name, bel, is_out) in ports {
            if *is_out {
                outputs.push((name.clone(), pin_of(*bel, "O1")?));
            }
        }
        Ok(BitCircuit { slices: out, inputs, outputs })
    }

    /// Simulate `cycles` clock cycles; `stim(cycle, input_index)` gives input values.
    /// Returns the outputs (by name) sampled after every cycle.
    pub fn run(&self, cycles: usize, stim: &dyn Fn(usize, usize) -> bool) -> Vec<BTreeMap<String, bool>> {
        self.run_with_state(cycles, stim).0
    }

    /// Like [`run`](Self::run), also returning every flip-flop's state (per slice, [X, Y])
    /// before each clock edge.
    pub fn run_with_state(
        &self,
        cycles: usize,
        stim: &dyn Fn(usize, usize) -> bool,
    ) -> (OutputTrace, Vec<Vec<[bool; 2]>>) {
        let n = self.slices.len();
        let mut states = Vec::new();
        let mut q: Vec<[bool; 2]> = self.slices.iter().map(|s| s.init).collect();
        let mut comb = vec![[false; 2]; n];
        let mut trace = Vec::new();
        for cyc in 0..cycles {
            let ins: Vec<bool> = (0..self.inputs.len()).map(|i| stim(cyc, i)).collect();
            let val = |p: &Pin, comb: &[[bool; 2]], q: &[[bool; 2]]| -> bool {
                let v = match p.src {
                    Src::Const(c) => c,
                    Src::Port(i) => ins[i],
                    Src::Slice(s, o) => match o {
                        0 | 1 => comb[s][o as usize],
                        _ => q[s][(o - 2) as usize],
                    },
                    Src::Clock => false,
                };
                v ^ p.inv
            };
            // Settle combinational logic.
            for _ in 0..(n * 2 + 4) {
                let mut changed = false;
                for (i, s) in self.slices.iter().enumerate() {
                    for k in 0..2 {
                        let idx =
                            (0..4).fold(0usize, |a, j| a | ((val(&s.lut_in[k][j], &comb, &q) as usize) << j));
                        let v = (s.lut[k] >> idx) & 1 == 1;
                        if comb[i][k] != v {
                            comb[i][k] = v;
                            changed = true;
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
            states.push(q.clone());
            // Output values are sampled before the clock edge, like the netlist simulator.
            trace.push(self.outputs.iter().map(|(n, p)| (n.clone(), val(p, &comb, &q))).collect());
            let mut next = q.clone();
            for (i, s) in self.slices.iter().enumerate() {
                let ce = val(&s.ce, &comb, &q);
                let sr = val(&s.sr, &comb, &q);
                for k in 0..2 {
                    if !s.has_ff[k] {
                        continue;
                    }
                    let d = if s.d_from_lut[k] { comb[i][k] } else { val(&s.bxy[k], &comb, &q) };
                    if sr {
                        next[i][k] = s.srval[k];
                    } else if ce {
                        next[i][k] = d;
                    }
                }
            }
            q = next;
        }
        (trace, states)
    }
}

/// Reference simulation of the Yosys netlist (Xilinx primitives).
pub struct NetlistSim<'a> {
    nl: &'a Netlist,
}

impl<'a> NetlistSim<'a> {
    pub fn new(nl: &'a Netlist) -> Self {
        NetlistSim { nl }
    }

    pub fn run(
        &self,
        inputs: &[String],
        cycles: usize,
        stim: &dyn Fn(usize, usize) -> bool,
    ) -> Vec<BTreeMap<String, bool>> {
        self.run_sampling(inputs, cycles, stim, &[]).0
    }

    /// Also samples the given nets before each clock edge.
    pub fn run_sampling(
        &self,
        inputs: &[String],
        cycles: usize,
        stim: &dyn Fn(usize, usize) -> bool,
        sample: &[u32],
    ) -> (OutputTrace, Vec<Vec<bool>>) {
        let nl = self.nl;
        let mut samples = Vec::new();
        let mut v: HashMap<u32, bool> = HashMap::new();
        let get = |v: &HashMap<u32, bool>, b: Bit| match b {
            Bit::Net(n) => v.get(&n).copied().unwrap_or(false),
            Bit::Const(c) => c,
            Bit::Undef => true,
        };
        let ffs: Vec<_> = nl.cells.iter().filter(|c| c.typ.starts_with("FD")).collect();
        for f in &ffs {
            if let Bit::Net(q) = f.pin("Q") {
                v.insert(q, f.param("INIT") & 1 == 1);
            }
        }
        let mut trace = Vec::new();
        for cyc in 0..cycles {
            for p in &nl.ports {
                if let (Some(i), Bit::Net(n)) = (inputs.iter().position(|x| *x == p.name), p.bit) {
                    v.insert(n, stim(cyc, i));
                }
            }
            for _ in 0..(nl.cells.len() + 4) {
                let mut changed = false;
                for c in &nl.cells {
                    let out = match c.typ.as_str() {
                        "LUT1" | "LUT2" | "LUT3" | "LUT4" | "LUT5" | "LUT6" => {
                            let k = (c.typ.as_bytes()[3] - b'0') as usize;
                            let idx = (0..k)
                                .fold(0u64, |a, j| a | ((get(&v, c.pin(&format!("I{j}"))) as u64) << j));
                            Some((c.pin("O"), (c.param("INIT") >> idx) & 1 == 1))
                        }
                        "INV" => Some((c.pin("O"), !get(&v, c.pin("I")))),
                        "BUF" | "IBUF" | "IBUFG" | "OBUF" | "BUFG" => Some((c.pin("O"), get(&v, c.pin("I")))),
                        _ => None,
                    };
                    if let Some((Bit::Net(o), val)) = out {
                        if v.get(&o) != Some(&val) {
                            v.insert(o, val);
                            changed = true;
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
            samples.push(sample.iter().map(|&n| get(&v, Bit::Net(n))).collect());
            trace.push(
                nl.ports
                    .iter()
                    .filter(|p| p.dir == super::netlist::PortDir::Output)
                    .map(|p| (p.name.clone(), get(&v, p.bit)))
                    .collect(),
            );
            let mut next = Vec::new();
            for f in &ffs {
                let (srpin, srval) = match f.typ.as_str() {
                    "FDRE" | "FDR" => ("R", false),
                    "FDSE" | "FDS" => ("S", true),
                    "FDCE" | "FDC" => ("CLR", false),
                    "FDPE" | "FDP" => ("PRE", true),
                    _ => ("", false),
                };
                let sr = !srpin.is_empty() && get(&v, f.pin(srpin));
                let ce = match f.pin("CE") {
                    Bit::Undef => true,
                    b => get(&v, b),
                };
                if let Bit::Net(q) = f.pin("Q") {
                    let cur = get(&v, Bit::Net(q));
                    next.push((
                        q,
                        if sr {
                            srval
                        } else if ce {
                            get(&v, f.pin("D"))
                        } else {
                            cur
                        },
                    ));
                }
            }
            for (q, val) in next {
                v.insert(q, val);
            }
        }
        (trace, samples)
    }
}
