//! Gate-level simulation of *any* Spartan-3E bitstream (ours or ISE's).
//!
//! Starting from the output pins, the logic cone is rebuilt from configuration bits only:
//! routing is followed through the switches that are on, and each slice is modelled with
//! its LUTs, carry logic (CYINIT/CY0/CYSEL, XOR outputs), F5 mux and flip-flops
//! (CE/SR/REV, INIT/SRVAL); IOB input flip-flops are supported too. Evaluation uses a
//! precomputed topological order, so millions of cycles are practical.
//!
//! Used to compare two implementations of the same design cycle by cycle.

use std::collections::HashMap;

use prjcombine_interconnect::coord::BelCoord;
use prjcombine_interconnect::db::BelKind;
use prjcombine_virtex2::bitstream::Bitstream;
use prjcombine_virtex2::expanded::ExpandedDevice;

use super::sim::Reader;
use crate::graph::{NodeId, RoutingGraph};

/// Reference to a node value, optionally inverted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ref {
    node: u32,
    inv: bool,
}

#[derive(Debug, Clone)]
enum Node {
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
    },
    Xor(Ref, Ref),
    And(Ref, Ref),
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
    /// Placeholder while a flip-flop's inputs are being built.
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
}

pub struct Circuit {
    nodes: Vec<Node>,
    order: Vec<u32>,
    ffs: Vec<u32>,
    srls: Vec<u32>,
    pub inputs: Vec<String>,
    pub outputs: Vec<(String, Ref)>,
}

struct Builder<'a> {
    edev: &'a ExpandedDevice<'a>,
    g: &'a RoutingGraph,
    rd: Reader<'a>,
    /// Routing node -> (bel, output pin name) for every slice and IOI output in the device.
    drivers: HashMap<NodeId, (BelCoord, &'static str)>,
    /// IOI bel -> input port index.
    ports: HashMap<BelCoord, usize>,
    nodes: Vec<Node>,
    memo: HashMap<(BelCoord, Out), Ref>,
    lut_memo: HashMap<(BelCoord, usize), Ref>,
    k0: Ref,
    k1: Ref,
}

impl Builder<'_> {
    fn push(&mut self, n: Node) -> Ref {
        self.nodes.push(n);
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

    /// SLICEM in LUT-write mode (distributed RAM / SRL16): the slice-wide bit that the
    /// database calls `FF_SR_ENABLE` is cleared, SR becomes the write enable and the
    /// flip-flops ignore it.
    fn write_mode(&self, bel: BelCoord) -> bool {
        self.rd.has_attr(bel, "FF_SR_ENABLE") && self.rd.bits(bel, "FF_SR_ENABLE") == 0
    }

    /// Previous slice in the carry chain (determined from ISE designs: 0 -> 2 -> 0 above,
    /// 1 -> 3 -> 1 above).
    fn carry_prev(&self, bel: BelCoord) -> Option<BelCoord> {
        let idx: usize = self.slot_name(bel)[6..7].parse().ok()?;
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
        let db = self.edev.egrid.db;
        let BelKind::Class(c) = db.bel_slots[bel.slot].kind else { unreachable!() };
        let class = &db.bel_classes[c];
        let (id, ..) = class.inputs.iter().find(|(_, n, ..)| *n == pin).ok_or("no pin")?;
        let w = self.edev.egrid.get_bel_input(bel, id).wire;
        let Some(start) = self.g.lookup(self.edev, w) else { return Ok(self.k1) };
        let mut cur = start;
        let mut inv = self.rd.input_inverted(bel, pin);
        for _ in 0..300 {
            if let Some(&(src, out)) = self.drivers.get(&cur) {
                let mut r = self.output(src, out)?;
                r.inv ^= inv;
                return Ok(r);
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
            cur = self.g.edges[e as usize].from;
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
                        return Err(format!("{attr}={v} (LUT RAM) is not supported"));
                    }
                    let (_, cyf, cout) = self.carry_cached(bel)?;
                    return Ok(if pin == "XB" { cyf } else { cout });
                }
                _ => return Err(format!("slice output {pin} is not supported")),
            };
            self.slice_out(bel, out)
        } else if name.starts_with("IOI") {
            match pin {
                "I" => {
                    let i =
                        *self.ports.get(&bel).ok_or_else(|| format!("{name}: pad input without a port"))?;
                    Ok(self.push(Node::Input(i)))
                }
                "IQ1" => self.iob_ff(bel),
                _ => Err(format!("IOI output {pin} is not supported")),
            }
        } else {
            Err(format!("unsupported source bel {name}"))
        }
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
        let i = *self.ports.get(&bel).ok_or("IOB register without a port")?;
        let d = self.push(Node::Input(i));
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
                let r = self.push(Node::Srl { init: table, addr: ins, d, we });
                self.lut_memo.insert((bel, k), r);
                return Ok(r);
            } else if ram {
                return Err("distributed RAM is not supported by the simulator".into());
            }
        }
        let r = self.push(Node::Lut { table, ins });
        self.lut_memo.insert((bel, k), r);
        Ok(r)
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
        let di_f = di(self, "CY0F", 0)?;
        let sel_f = if self.rd.enum_val(bel, "CYSELF") == "F" { f } else { self.k1 };
        let cyf = self.push(Node::Mux { sel: sel_f, a: cin, b: di_f });
        let di_g = di(self, "CY0G", 1)?;
        let sel_g = if self.rd.enum_val(bel, "CYSELG") == "G" { g } else { self.k1 };
        let cout = self.push(Node::Mux { sel: sel_g, a: cyf, b: di_g });
        Ok((cin, cyf, cout))
    }

    fn comb(&mut self, bel: BelCoord, k: usize) -> Result<Ref, String> {
        let (attr, plain) = if k == 0 { ("FXMUX", "F") } else { ("GYMUX", "G") };
        let v = self.rd.enum_val(bel, attr);
        if v.is_empty() || v == plain {
            return self.lut(bel, k);
        }
        match v.as_str() {
            "F5" => {
                let (f, g) = (self.lut(bel, 0)?, self.lut(bel, 1)?);
                let bx = self.pin(bel, "BX")?;
                Ok(self.push(Node::Mux { sel: bx, a: f, b: g }))
            }
            "FXOR" => {
                let f = self.lut(bel, 0)?;
                let (cin, ..) = self.carry_cached(bel)?;
                Ok(self.push(Node::Xor(f, cin)))
            }
            "GXOR" => {
                let g = self.lut(bel, 1)?;
                let (_, cyf, _) = self.carry_cached(bel)?;
                Ok(self.push(Node::Xor(g, cyf)))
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
        let db = edev.egrid.db;
        let mut drivers = HashMap::new();
        for (tcrd, tile) in edev.egrid.tiles() {
            let tcls = &db.tile_classes[tile.class];
            for (slot, _) in &tcls.bels {
                let name = &db.bel_slots[slot].name;
                let pins: &[&'static str] = if name.starts_with("SLICE") {
                    &["X", "Y", "XQ", "YQ", "XB", "YB"]
                } else if name.starts_with("IOI") {
                    &["I", "IQ1", "IQ2"]
                } else {
                    continue;
                };
                let bel = BelCoord { cell: tcrd.cell, slot };
                for &p in pins {
                    for w in super::output_wires(edev, bel, p).unwrap_or_default() {
                        if let Some(n) = g.lookup(edev, w) {
                            drivers.insert(n, (bel, p));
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
            memo: HashMap::new(),
            lut_memo: HashMap::new(),
            k0: Ref { node: 0, inv: false },
            k1: Ref { node: 1, inv: false },
        };
        b.push(Node::Const(false));
        b.push(Node::Const(true));
        let mut outs = Vec::new();
        for (name, bel) in outputs {
            if b.rd.enum_val(*bel, "MUX_O") != "O1" {
                return Err(format!("output `{name}`: only unregistered IOB outputs are supported"));
            }
            outs.push((name.clone(), b.pin(*bel, "O1")?));
        }
        let nodes = b.nodes;
        // Topological order of combinational nodes (flip-flops and inputs are sources).
        let mut order = Vec::new();
        let mut state = vec![0u8; nodes.len()]; // 0 new, 1 visiting, 2 done
        let deps = |n: &Node| -> Vec<u32> {
            match n {
                Node::Lut { ins, .. } => ins.iter().map(|r| r.node).collect(),
                Node::Srl { addr, .. } => addr.iter().map(|r| r.node).collect(),
                Node::Mux { sel, a, b } => vec![sel.node, a.node, b.node],
                Node::Xor(a, b) | Node::And(a, b) => vec![a.node, b.node],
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
            return Err("internal: unfinished flip-flop".into());
        }
        Ok(Circuit {
            nodes,
            order,
            ffs,
            srls,
            inputs: inputs.iter().map(|(n, _)| n.clone()).collect(),
            outputs: outs,
        })
    }

    pub fn stats(&self) -> (usize, usize) {
        (self.nodes.len(), self.ffs.len())
    }

    /// Run `cycles` cycles. `stim(cycle, &mut inputs)` updates input values; `sample` is
    /// called with the output values before every clock edge.
    pub fn run(
        &self,
        cycles: usize,
        stim: &mut dyn FnMut(usize, &mut [bool]),
        sample: &mut dyn FnMut(usize, &[bool]),
    ) {
        let mut v = vec![false; self.nodes.len()];
        v[1] = true;
        for &f in &self.ffs {
            if let Node::Ff { init, .. } = self.nodes[f as usize] {
                v[f as usize] = init;
            }
        }
        let mut srl_state: HashMap<u32, u16> = self
            .srls
            .iter()
            .map(|&n| (n, if let Node::Srl { init, .. } = self.nodes[n as usize] { init } else { 0 }))
            .collect();
        let mut ins = vec![false; self.inputs.len()];
        let mut outs = vec![false; self.outputs.len()];
        let mut next = vec![false; self.ffs.len()];
        let get = |v: &[bool], r: Ref| v[r.node as usize] ^ r.inv;
        for cyc in 0..cycles {
            stim(cyc, &mut ins);
            for &n in &self.order {
                let val = match &self.nodes[n as usize] {
                    Node::Input(i) => ins[*i],
                    Node::Lut { table, ins: pins } => {
                        let idx = pins
                            .iter()
                            .enumerate()
                            .fold(0usize, |a, (j, r)| a | ((get(&v, *r) as usize) << j));
                        (table >> idx) & 1 == 1
                    }
                    Node::Mux { sel, a, b } => {
                        if get(&v, *sel) {
                            get(&v, *a)
                        } else {
                            get(&v, *b)
                        }
                    }
                    Node::Srl { addr, .. } => {
                        let idx = addr
                            .iter()
                            .enumerate()
                            .fold(0usize, |a, (j, r)| a | ((get(&v, *r) as usize) << j));
                        (srl_state[&n] >> idx) & 1 == 1
                    }
                    Node::Xor(a, b) => get(&v, *a) ^ get(&v, *b),
                    Node::And(a, b) => get(&v, *a) & get(&v, *b),
                    Node::Const(c) => *c,
                    Node::Ff { .. } | Node::Pending => continue,
                };
                v[n as usize] = val;
            }
            for (o, (_, r)) in outs.iter_mut().zip(&self.outputs) {
                *o = get(&v, *r);
            }
            sample(cyc, &outs);
            for (slot, &f) in next.iter_mut().zip(&self.ffs) {
                if let Node::Ff { d, ce, sr, rev, srval, .. } = self.nodes[f as usize] {
                    let cur = v[f as usize];
                    *slot = if get(&v, sr) {
                        srval
                    } else if get(&v, rev) {
                        !srval
                    } else if get(&v, ce) {
                        get(&v, d)
                    } else {
                        cur
                    };
                }
            }
            for &n in &self.srls {
                if let Node::Srl { d, we, .. } = self.nodes[n as usize] {
                    if get(&v, we) {
                        let st = srl_state.get_mut(&n).unwrap();
                        *st = (*st << 1) | get(&v, d) as u16;
                    }
                }
            }
            for (&f, &val) in self.ffs.iter().zip(&next) {
                v[f as usize] = val;
            }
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
