//! Packing: Xilinx primitives from Yosys → configured Spartan-3E bels.
//!
//! The output is a list of [`Item`]s (slices, block RAMs, multipliers, DCMs, global clock
//! buffers), each with the bel attributes to set and the nets on its pins, plus
//! placement [`Unit`]s that keep carry chains and wide LUT RAMs together, and the IOs.
//!
//! Supported primitives:
//! * logic: `LUT1`..`LUT4`, `INV`, `BUF`, `VCC`, `GND`, the `FD*` flip-flop family
//! * carry chains: `MUXCY`, `XORCY`, `MULT_AND`
//! * LUT RAM / shift registers: `RAM16X1S`, `RAM16X1D`, `RAM32X1S`, `RAM64X1S`,
//!   `SRL16`, `SRL16E`
//! * `RAMB16_S*` / `RAMB16_S*_S*` block RAMs, `MULT18X18` / `MULT18X18S` / `MULT18X18SIO`
//! * `DCM_SP` / `DCM` clock managers, `BUFG` / `BUFGP`
//! * IO: `IBUF`, `IBUFG`, `OBUF`, `OBUFT`, `IOBUF`
//!
//! Slice configurations follow the Project Combine description of the Spartan-3 CLB
//! (`docs/src/spartan3/clb.md`).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::netlist::{Bit, Cell, Netlist};

pub type NetId = u32;

/// A signal on a bel input: a routed net or a constant (tied off at the pin).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Sig {
    Net(NetId),
    Const(bool),
}

impl Sig {
    pub fn net(self) -> Option<NetId> {
        match self {
            Sig::Net(n) => Some(n),
            Sig::Const(_) => None,
        }
    }
}

/// Attribute value for a bel attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Av {
    Bits(u64),
    Bool(bool),
    Enum(&'static str),
    Vec(Vec<bool>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// A slice; `true` when it must be a SLICEM (LUT RAM / shift register).
    Slice(bool),
    Bram,
    Mult,
    Dcm,
    Bufg,
}

/// One configured bel.
#[derive(Debug, Clone)]
pub struct Item {
    pub name: String,
    pub kind: ItemKind,
    pub attrs: Vec<(String, Av)>,
    /// Input pin (`F1`, `BX`, `ADDRA[3]`) → signal.
    pub inputs: Vec<(String, Sig)>,
    /// Output pin (`X`, `YQ`, `DOA[0]`) → net.
    pub outputs: Vec<(String, NetId)>,
    /// Flip-flops for the self-check: (0 = XQ / 1 = YQ, Q net).
    pub ffs: Vec<(u8, NetId)>,
    pub luts: u8,
}

impl Item {
    fn new(name: String, kind: ItemKind) -> Self {
        Item {
            name,
            kind,
            attrs: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            ffs: Vec::new(),
            luts: 0,
        }
    }
    fn attr(&mut self, name: &str, v: Av) {
        if let Some(a) = self.attrs.iter_mut().find(|(n, _)| n == name) {
            a.1 = v;
        } else {
            self.attrs.push((name.to_string(), v));
        }
    }
    fn input(&mut self, pin: &str, s: Sig) {
        if let Some(p) = self.inputs.iter_mut().find(|(n, _)| n == pin) {
            p.1 = s;
        } else {
            self.inputs.push((pin.to_string(), s));
        }
    }
    fn output(&mut self, pin: &str, n: NetId) {
        self.outputs.push((pin.to_string(), n));
    }
    pub fn input_sig(&self, pin: &str) -> Option<Sig> {
        self.inputs.iter().find(|(n, _)| n == pin).map(|(_, s)| *s)
    }
    pub fn is_slice(&self) -> bool {
        matches!(self.kind, ItemKind::Slice(_))
    }
}

/// Items that must be placed together. Member slot = base + offset; `dy` rows up.
/// Site slots: 0..=3 the slices of a CLB, 4 a block RAM, 5 a multiplier.
#[derive(Debug, Clone)]
pub struct Unit {
    pub members: Vec<(usize, i32, u8)>,
    pub bases: Vec<u8>,
    /// Extra sites kept free (dy, slot offset), e.g. the multiplier next to a block RAM
    /// that uses the shared data pins.
    pub reserve: Vec<(i32, u8)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoKind {
    Input,
    Output,
    /// Output with an enable: `t` high = high impedance.
    Tristate,
    /// `inout`: output with enable, and the pad also read back.
    Bidir,
}

#[derive(Debug, Clone)]
pub struct Io {
    pub port: String,
    pub kind: IoKind,
    /// Input: net the pad drives. Output: net driven onto the pad.
    pub net: Option<Sig>,
    /// Tristate/Bidir: output enable (active low, like `OBUFT.T`).
    pub t: Option<Sig>,
    /// Bidir: the net carrying the pad value into the fabric.
    pub input: Option<NetId>,
    /// Input whose net feeds global clock buffers / DCMs: also drive it from the
    /// dedicated clock pad output.
    pub clock_pad: bool,
}

#[derive(Debug, Default)]
pub struct Packed {
    pub items: Vec<Item>,
    pub units: Vec<Unit>,
    pub ios: Vec<Io>,
    /// Number of sinks per net (cell inputs + output ports).
    pub sinks: HashMap<NetId, usize>,
    pub net_names: BTreeMap<u32, String>,
}

impl Packed {
    pub fn count(&self, f: impl Fn(&Item) -> bool) -> usize {
        self.items.iter().filter(|i| f(i)).count()
    }
}

// ----------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lut {
    /// Nets on LUT pins 1..4; `None` = unused.
    pub pins: [Option<NetId>; 4],
    /// Truth table indexed by `pin1 | pin2<<1 | pin3<<2 | pin4<<3`.
    pub table: u16,
    pub out: NetId,
}

impl Lut {
    /// Move the net on pin `from` to pin `to` (swapping), keeping the function.
    fn swap_pins(&mut self, a: usize, b: usize) {
        if a == b {
            return;
        }
        self.pins.swap(a, b);
        let mut t = 0u16;
        for i in 0..16u16 {
            let (ba, bb) = ((i >> a) & 1, (i >> b) & 1);
            let j = (i & !(1 << a) & !(1 << b)) | (bb << a) | (ba << b);
            if (self.table >> j) & 1 == 1 {
                t |= 1 << i;
            }
        }
        self.table = t;
    }
    fn free_pin(&self) -> Option<usize> {
        self.pins.iter().position(Option::is_none)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Ff {
    /// `Sig::Net(lut out)` when fed by the LUT of the same half (`d_lut`), else BX/BY.
    d: Sig,
    q: NetId,
    init: bool,
    srval: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Ctrl {
    clk: NetId,
    ce: Option<NetId>,
    sr: Option<NetId>,
    sync: bool,
}

#[derive(Debug, Clone, Default)]
struct Half {
    lut: Option<Lut>,
    ff: Option<Ff>,
}

struct Ctx<'a> {
    next_net: NetId,
    sinks: HashMap<NetId, usize>,
    /// Net → (cell index, output pin).
    driver: HashMap<NetId, (usize, String)>,
    /// Net → (cell index, input pin) list.
    users: HashMap<NetId, Vec<(usize, String)>>,
    nl: &'a Netlist,
}

impl Ctx<'_> {
    fn fresh(&mut self) -> NetId {
        self.next_net += 1;
        self.next_net
    }
    fn driver_cell(&self, n: NetId) -> Option<&Cell> {
        self.driver.get(&n).map(|(i, _)| &self.nl.cells[*i])
    }
    fn users_of(&self, n: NetId) -> &[(usize, String)] {
        self.users.get(&n).map(Vec::as_slice).unwrap_or(&[])
    }
}

fn sig(b: Bit) -> Sig {
    match b {
        Bit::Net(n) => Sig::Net(n),
        Bit::Const(c) => Sig::Const(c),
        // Undriven: Yosys' convention for x is "don't care"; 0 is a safe choice.
        Bit::Undef => Sig::Const(false),
    }
}

fn net_of(b: Bit, what: &str) -> Result<NetId, String> {
    match b {
        Bit::Net(n) => Ok(n),
        Bit::Const(_) => Err(format!("{what} is tied to a constant, which is not supported here")),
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
                Bit::Undef => false,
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
    // Two pins on the same net: fold into one.
    let mut lut = Lut { pins, table: lut_table(init, inputs), out };
    for a in 0..4 {
        for b in a + 1..4 {
            if lut.pins[a].is_some() && lut.pins[a] == lut.pins[b] {
                let mut t = 0u16;
                for i in 0..16u16 {
                    let va = (i >> a) & 1;
                    let j = (i & !(1 << b)) | (va << b);
                    if (lut.table >> j) & 1 == 1 {
                        t |= 1 << i;
                    }
                }
                lut.table = t;
                lut.pins[b] = None;
            }
        }
    }
    lut
}

fn const_lut(v: bool, out: NetId) -> Lut {
    Lut { pins: [None; 4], table: if v { 0xffff } else { 0 }, out }
}

/// A LUT computing `s` (pass-through or constant) when no LUT cell drives it.
fn lut_for(s: Sig, out: NetId) -> Lut {
    match s {
        Sig::Net(n) => Lut { pins: [Some(n), None, None, None], table: 0xaaaa, out },
        Sig::Const(v) => const_lut(v, out),
    }
}

fn is_lut_cell(t: &str) -> bool {
    matches!(t, "LUT1" | "LUT2" | "LUT3" | "LUT4" | "INV" | "BUF")
}

fn lut_of_cell(c: &Cell) -> Result<Lut, String> {
    let t = c.typ.as_str();
    let out = net_of(c.pin("O"), &format!("{}.O", c.name))?;
    Ok(match t {
        "INV" => make_lut(&[c.pin("I")], 0b01, out),
        "BUF" => make_lut(&[c.pin("I")], 0b10, out),
        _ => {
            let k = (t.as_bytes()[3] - b'0') as usize;
            let inputs: Vec<Bit> = (0..k).map(|i| c.pin(&format!("I{i}"))).collect();
            make_lut(&inputs, c.param("INIT"), out)
        }
    })
}

const LUT_PINS: [[&str; 4]; 2] = [["F1", "F2", "F3", "F4"], ["G1", "G2", "G3", "G4"]];

fn put_lut(it: &mut Item, k: usize, l: &Lut) {
    for (p, net) in l.pins.iter().enumerate() {
        if let Some(n) = net {
            it.input(LUT_PINS[k][p], Sig::Net(*n));
        }
    }
    it.attr(["F", "G"][k], Av::Bits(l.table as u64));
    it.luts += 1;
}

fn bram_width(code: &str) -> Option<(usize, usize, usize)> {
    // (port width code, data bits, parity bits)
    Some(match code {
        "1" => (1, 1, 0),
        "2" => (2, 2, 0),
        "4" => (4, 4, 0),
        "9" => (9, 8, 1),
        "18" => (18, 16, 2),
        "36" => (36, 32, 4),
        _ => return None,
    })
}

/// Port widths of a `RAMB16_S<a>[_S<b>]` cell: (A, optional B).
pub fn ramb16_widths(typ: &str) -> Option<(usize, Option<usize>)> {
    let rest = typ.strip_prefix("RAMB16_S")?;
    let mut parts = rest.split("_S");
    let a = bram_width(parts.next()?)?.0;
    let b = match parts.next() {
        Some(p) => Some(bram_width(p)?.0),
        None => None,
    };
    Some((a, b))
}

pub fn width_split(w: usize) -> (usize, usize) {
    match w {
        9 => (8, 1),
        18 => (16, 2),
        36 => (32, 4),
        w => (w, 0),
    }
}

/// Address bits used by a port of width `w`.
pub fn addr_bits(w: usize) -> usize {
    match w {
        1 => 14,
        2 => 13,
        4 => 12,
        9 => 11,
        18 => 10,
        _ => 9,
    }
}

// ----------------------------------------------------------------------------------------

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
        sinks: HashMap::new(),
        driver: HashMap::new(),
        users: HashMap::new(),
        nl,
    };
    for (ci, c) in nl.cells.iter().enumerate() {
        for (pin, bits) in &c.conns {
            let out = is_output_pin(&c.typ, pin);
            for (bi, b) in bits.iter().enumerate() {
                if let Bit::Net(n) = b {
                    let pname = if bits.len() > 1 { format!("{pin}[{bi}]") } else { pin.clone() };
                    if out {
                        ctx.driver.insert(*n, (ci, pname));
                    } else {
                        ctx.users.entry(*n).or_default().push((ci, pname));
                    }
                }
            }
        }
    }

    let mut p = Packed { net_names: nl.net_names.clone(), ..Default::default() };
    let port_of_net: HashMap<NetId, &str> = nl
        .ports
        .iter()
        .filter_map(|pb| if let Bit::Net(n) = pb.bit { Some((n, pb.name.as_str())) } else { None })
        .collect();
    let port_name = |n: Bit, what: &str| -> Result<String, String> {
        match n {
            Bit::Net(n) => port_of_net
                .get(&n)
                .map(|s| s.to_string())
                .ok_or_else(|| format!("{what} is not connected to a top-level port")),
            _ => Err(format!("{what} is not connected to a top-level port")),
        }
    };

    let mut unsupported: BTreeMap<String, usize> = BTreeMap::new();
    let mut luts: Vec<Lut> = Vec::new();
    let mut ffs: Vec<(Ff, Ctrl)> = Vec::new();
    // Nets whose LUT has been absorbed somewhere and need no separate LUT.
    let mut consumed: HashSet<usize> = HashSet::new();

    // --- IO buffers -------------------------------------------------------------------
    // Nets that feed clock inputs of DCMs / global buffers.
    let clock_users = |n: NetId| -> bool {
        ctx.users_of(n).iter().any(|(ci, pin)| {
            let t = nl.cells[*ci].typ.as_str();
            (matches!(t, "BUFG" | "BUFGP") && pin == "I") || (t.starts_with("DCM") && pin == "CLKIN")
        })
    };
    for (ci, c) in nl.cells.iter().enumerate() {
        match c.typ.as_str() {
            "IBUF" | "IBUFG" => {
                let o = net_of(c.pin("O"), &format!("{}.O", c.name))?;
                let port = port_name(c.pin("I"), &c.name)?;
                p.ios.push(Io {
                    port,
                    kind: IoKind::Input,
                    net: Some(Sig::Net(o)),
                    t: None,
                    input: None,
                    clock_pad: clock_users(o),
                });
                consumed.insert(ci);
            }
            "OBUF" => {
                let port = port_name(c.pin("O"), &c.name)?;
                p.ios.push(Io {
                    port,
                    kind: IoKind::Output,
                    net: Some(sig(c.pin("I"))),
                    t: None,
                    input: None,
                    clock_pad: false,
                });
                consumed.insert(ci);
            }
            "OBUFT" => {
                let port = port_name(c.pin("O"), &c.name)?;
                p.ios.push(Io {
                    port,
                    kind: IoKind::Tristate,
                    net: Some(sig(c.pin("I"))),
                    t: Some(sig(c.pin("T"))),
                    input: None,
                    clock_pad: false,
                });
                consumed.insert(ci);
            }
            "IOBUF" => {
                let port = port_name(c.pin("IO"), &c.name)?;
                let o = match c.pin("O") {
                    Bit::Net(n) => Some(n),
                    _ => None,
                };
                p.ios.push(Io {
                    port,
                    kind: IoKind::Bidir,
                    net: Some(sig(c.pin("I"))),
                    t: Some(sig(c.pin("T"))),
                    input: o,
                    clock_pad: false,
                });
                consumed.insert(ci);
            }
            _ => {}
        }
    }

    // --- global buffers and DCMs ------------------------------------------------------
    for (ci, c) in nl.cells.iter().enumerate() {
        let t = c.typ.as_str();
        if matches!(t, "BUFG" | "BUFGP") {
            let mut it = Item::new(c.name.clone(), ItemKind::Bufg);
            it.input("I0", sig(c.pin("I")));
            it.output("O", net_of(c.pin("O"), &format!("{}.O", c.name))?);
            p.items.push(it);
            consumed.insert(ci);
        } else if t == "DCM_SP" || t == "DCM" {
            let used = |n: NetId| !ctx.users_of(n).is_empty() || port_of_net.contains_key(&n);
            p.items.push(super::dcm::pack_dcm(c, &used)?);
            consumed.insert(ci);
        }
    }

    // --- block RAMs and multipliers ---------------------------------------------------
    for (ci, c) in nl.cells.iter().enumerate() {
        let t = c.typ.as_str();
        if t.starts_with("RAMB16_S") {
            let (item, wide_b) = pack_bram(c)?;
            let idx = p.items.len();
            p.items.push(item);
            p.units.push(Unit {
                members: vec![(idx, 0, 0)],
                bases: vec![4],
                reserve: if wide_b { vec![(0, 1)] } else { Vec::new() },
            });
            consumed.insert(ci);
        } else if t == "MULT18X18" || t == "MULT18X18S" || t == "MULT18X18SIO" {
            let item = pack_mult(c)?;
            let idx = p.items.len();
            p.items.push(item);
            p.units.push(Unit { members: vec![(idx, 0, 0)], bases: vec![5], reserve: Vec::new() });
            consumed.insert(ci);
        }
    }

    // --- carry chains -----------------------------------------------------------------
    pack_carry(&mut ctx, &mut p, &mut consumed)?;

    // --- LUT RAM and shift registers --------------------------------------------------
    pack_lutram(&mut ctx, &mut p, &mut consumed)?;

    // --- plain logic ------------------------------------------------------------------
    for (ci, c) in nl.cells.iter().enumerate() {
        if consumed.contains(&ci) {
            continue;
        }
        let t = c.typ.as_str();
        match t {
            "$scopeinfo" => {}
            _ if is_lut_cell(t) => {
                // LUTs only feeding absorbed carry logic are dropped.
                let out = net_of(c.pin("O"), &format!("{}.O", c.name))?;
                let users = ctx.users_of(out);
                if !users.is_empty()
                    && users.iter().all(|(u, pin)| {
                        consumed.contains(u)
                            && matches!(
                                (nl.cells[*u].typ.as_str(), pin.as_str()),
                                ("MUXCY" | "MUXCY_L", "S") | ("XORCY" | "XORCY_L", "LI")
                            )
                    })
                    && !port_of_net.contains_key(&out)
                {
                    continue;
                }
                luts.push(lut_of_cell(c)?);
            }
            "VCC" | "GND" => {
                let out = net_of(c.pin(if t == "VCC" { "P" } else { "G" }), &c.name)?;
                luts.push(const_lut(t == "VCC", out));
            }
            _ if t.starts_with("FD") => match ff_of_cell(&mut ctx, c, &mut luts)? {
                Some(f) => ffs.push(f),
                None => *unsupported.entry(t.to_string()).or_default() += 1,
            },
            _ => *unsupported.entry(t.to_string()).or_default() += 1,
        }
    }
    if !unsupported.is_empty() {
        let list: Vec<String> = unsupported.iter().map(|(t, n)| format!("{t} x{n}")).collect();
        return Err(format!(
            "the open backend cannot place these primitives yet: {}. Build this design with the ISE backend for now.",
            list.join(", ")
        ));
    }
    // Constant data on IO outputs needs a LUT (a pad cannot be tied in the IOB). A
    // constant output enable is tied at the T1 pin instead.
    for io in &mut p.ios {
        if io.kind == IoKind::Input {
            continue;
        }
        if let Some(Sig::Const(v)) = io.net {
            let n = ctx.fresh();
            luts.push(const_lut(v, n));
            io.net = Some(Sig::Net(n));
        }
    }

    // --- sink counts --------------------------------------------------------------------
    // Computed from the packed items (after absorbing logic into chains/RAMs).
    // Done after slices are built, below.

    // --- pair FFs with the LUT that drives their D input --------------------------------
    // Count external users of each LUT output to know whether it must leave the slice.
    let mut lut_by_out: HashMap<NetId, usize> = luts.iter().enumerate().map(|(i, l)| (l.out, i)).collect();
    let mut halves: Vec<(Half, Option<Ctrl>)> = Vec::new();
    // Sum outputs of carry chains: a flip-flop on one goes into the same slice half.
    let mut xor_at: HashMap<NetId, (usize, usize)> = HashMap::new();
    for (i, it) in p.items.iter().enumerate() {
        if it.name.starts_with("carry") {
            for (pin, n) in &it.outputs {
                match pin.as_str() {
                    "X" => xor_at.insert(*n, (i, 0)),
                    "Y" => xor_at.insert(*n, (i, 1)),
                    _ => None,
                };
            }
        }
    }
    let mut chain_ctrl: HashMap<usize, Ctrl> = HashMap::new();
    let mut ffs_left = Vec::new();
    for (ff, ctrl) in ffs {
        let target =
            ff.d.net().filter(|dn| !lut_by_out.contains_key(dn)).and_then(|dn| xor_at.get(&dn).copied());
        if let Some((i, k)) = target {
            let it = &mut p.items[i];
            let busy = it.ffs.iter().any(|(kk, _)| *kk as usize == k);
            let compatible = chain_ctrl.get(&i).is_none_or(|c| *c == ctrl);
            if !busy && compatible {
                let (dmux, xname, q, init, srval) = if k == 0 {
                    ("DXMUX", "X", "XQ", "FFX_INIT", "FFX_SRVAL")
                } else {
                    ("DYMUX", "Y", "YQ", "FFY_INIT", "FFY_SRVAL")
                };
                it.attr(dmux, Av::Enum(xname));
                it.attr(init, Av::Bits(ff.init as u64));
                it.attr(srval, Av::Bits(ff.srval as u64));
                it.output(q, ff.q);
                it.ffs.push((k as u8, ff.q));
                if chain_ctrl.insert(i, ctrl).is_none() {
                    set_ctrl(it, ctrl);
                }
                continue;
            }
        }
        ffs_left.push((ff, ctrl));
    }
    for (mut ff, ctrl) in ffs_left {
        let d = ff.d;
        let lut = d.net().and_then(|dn| lut_by_out.remove(&dn)).map(|i| luts[i].clone());
        if lut.is_none() {
            // D from a net routed into BX/BY: keep as is.
        }
        ff.d = d;
        halves.push((Half { lut, ff: Some(ff) }, Some(ctrl)));
    }
    let mut lone: Vec<usize> = lut_by_out.into_values().collect();
    lone.sort();
    for i in lone {
        halves.push((Half { lut: Some(luts[i].clone()), ff: None }, None));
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
    let mut slices: Vec<([Option<Half>; 2], Option<Ctrl>)> = Vec::new();
    for (ctrl, hs) in by_ctrl {
        let mut it = hs.into_iter();
        while let Some(a) = it.next() {
            slices.push(([Some(a), it.next()], Some(ctrl)));
        }
    }
    let mut lut_only = lut_only.into_iter();
    for s in slices.iter_mut() {
        if s.0[1].is_none() {
            if let Some(h) = lut_only.next() {
                s.0[1] = Some(h);
            }
        }
    }
    let rest: Vec<Half> = lut_only.collect();
    for pair in rest.chunks(2) {
        slices.push(([Some(pair[0].clone()), pair.get(1).cloned()], None));
    }

    // Users of every net among the packed items so far + IO outputs, to decide which LUT
    // outputs leave their slice.
    let mut ext_users: HashMap<NetId, usize> = HashMap::new();
    let count_items = |items: &[Item], ext: &mut HashMap<NetId, usize>| {
        for it in items {
            for (_, s) in &it.inputs {
                if let Sig::Net(n) = s {
                    *ext.entry(*n).or_default() += 1;
                }
            }
        }
    };
    count_items(&p.items, &mut ext_users);
    for io in &p.ios {
        for s in [io.net, io.t] {
            if io.kind != IoKind::Input {
                if let Some(Sig::Net(n)) = s {
                    *ext_users.entry(n).or_default() += 1;
                }
            }
        }
    }
    for (halves, ctrl) in &slices {
        for h in halves.iter().flatten() {
            if let Some(l) = &h.lut {
                for n in l.pins.iter().flatten() {
                    *ext_users.entry(*n).or_default() += 1;
                }
            }
            if let Some(f) = &h.ff {
                let internal = h.lut.as_ref().is_some_and(|l| Sig::Net(l.out) == f.d);
                if !internal {
                    if let Sig::Net(n) = f.d {
                        *ext_users.entry(n).or_default() += 1;
                    }
                }
            }
        }
        if let Some(c) = ctrl {
            for n in [Some(c.clk), c.ce, c.sr].into_iter().flatten() {
                *ext_users.entry(n).or_default() += 1;
            }
        }
    }

    for (halves, ctrl) in slices {
        let n = p.items.len();
        let mut it = Item::new(format!("slice{n}"), ItemKind::Slice(false));
        for (k, h) in halves.iter().enumerate() {
            let Some(h) = h else { continue };
            let (out, dmux, xname, bxy, q, init, srval) = if k == 0 {
                ("X", "DXMUX", "X", "BX", "XQ", "FFX_INIT", "FFX_SRVAL")
            } else {
                ("Y", "DYMUX", "Y", "BY", "YQ", "FFY_INIT", "FFY_SRVAL")
            };
            if let Some(l) = &h.lut {
                put_lut(&mut it, k, l);
                if ext_users.get(&l.out).copied().unwrap_or(0) > 0 || port_of_net.contains_key(&l.out) {
                    it.output(out, l.out);
                }
            }
            if let Some(f) = &h.ff {
                let from_lut = h.lut.as_ref().is_some_and(|l| Sig::Net(l.out) == f.d);
                if from_lut {
                    it.attr(dmux, Av::Enum(xname));
                } else {
                    it.attr(dmux, Av::Enum(bxy));
                    it.input(bxy, f.d);
                }
                it.attr(init, Av::Bits(f.init as u64));
                it.attr(srval, Av::Bits(f.srval as u64));
                it.output(q, f.q);
                it.ffs.push((k as u8, f.q));
            }
        }
        if let Some(c) = ctrl {
            set_ctrl(&mut it, c);
        }
        p.items.push(it);
    }

    // Every slice not in a unit is a unit of its own.
    let in_unit: HashSet<usize> = p.units.iter().flat_map(|u| u.members.iter().map(|m| m.0)).collect();
    for (i, it) in p.items.iter().enumerate() {
        if let ItemKind::Slice(m) = it.kind {
            if !in_unit.contains(&i) {
                p.units.push(Unit {
                    members: vec![(i, 0, 0)],
                    bases: if m { vec![0, 2] } else { vec![0, 1, 2, 3] },
                    reserve: Vec::new(),
                });
            }
        }
    }

    // LUT write mode (RAM / shift register): state every mode bit of both LUTs.
    for it in p.items.iter_mut() {
        if it.attrs.iter().any(|(n, v)| n == "FF_SR_ENABLE" && *v == Av::Bool(false)) {
            for a in ["F_RAM_ENABLE", "G_RAM_ENABLE", "F_SHIFT_ENABLE", "G_SHIFT_ENABLE"] {
                if !it.attrs.iter().any(|(n, _)| n == a) {
                    it.attrs.push((a.to_string(), Av::Bool(false)));
                }
            }
        }
    }

    // --- constant 0 on pins without an inverter ------------------------------------------
    // A tied input is the interconnect's pull-up; 0 needs an inverter, which LUT inputs and
    // block RAM / multiplier data pins do not have. Drive those from constant LUTs.
    let needs_gnd = |pin: &str| {
        let base = pin.split('[').next().unwrap_or(pin);
        matches!(base, "F1" | "F2" | "F3" | "F4" | "G1" | "G2" | "G3" | "G4" | "A" | "B")
            || base.starts_with("ADDR")
            || base.starts_with("DI")
    };
    let mut gnd_sinks: Vec<(usize, usize)> = Vec::new();
    for (i, it) in p.items.iter().enumerate() {
        for (k, (pin, sg)) in it.inputs.iter().enumerate() {
            if *sg == Sig::Const(false) && needs_gnd(pin) {
                gnd_sinks.push((i, k));
            }
        }
    }
    let mut gnd_luts: Vec<NetId> = Vec::new();
    for (j, &(i, k)) in gnd_sinks.iter().enumerate() {
        if j % 24 == 0 {
            gnd_luts.push(ctx.fresh());
        }
        p.items[i].inputs[k].1 = Sig::Net(*gnd_luts.last().unwrap());
    }
    for pair in gnd_luts.chunks(2) {
        let n = p.items.len();
        let mut it = Item::new(format!("gnd{n}"), ItemKind::Slice(false));
        for (k, &net) in pair.iter().enumerate() {
            put_lut(&mut it, k, &const_lut(false, net));
            it.output(["X", "Y"][k], net);
        }
        p.items.push(it);
        p.units.push(Unit { members: vec![(n, 0, 0)], bases: vec![0, 1, 2, 3], reserve: Vec::new() });
    }

    // --- final sink counts -------------------------------------------------------------
    for it in &p.items {
        for (_, s) in &it.inputs {
            if let Sig::Net(n) = s {
                *ctx.sinks.entry(*n).or_default() += 1;
            }
        }
    }
    for io in &p.ios {
        if io.kind != IoKind::Input {
            for s in [io.net, io.t].into_iter().flatten() {
                if let Sig::Net(n) = s {
                    *ctx.sinks.entry(n).or_default() += 1;
                }
            }
        }
    }
    p.sinks = ctx.sinks;
    Ok(p)
}

fn is_output_pin(typ: &str, pin: &str) -> bool {
    match typ {
        t if t.starts_with("RAMB16") => pin.starts_with("DO"),
        t if t.starts_with("MULT18X18") => pin == "P" || pin == "BCOUT",
        t if t.starts_with("DCM") => {
            matches!(
                pin,
                "CLK0"
                    | "CLK90"
                    | "CLK180"
                    | "CLK270"
                    | "CLK2X"
                    | "CLK2X180"
                    | "CLKDV"
                    | "CLKFX"
                    | "CLKFX180"
                    | "LOCKED"
                    | "PSDONE"
                    | "STATUS"
            )
        }
        "RAM16X1D" => pin == "SPO" || pin == "DPO",
        "IOBUF" => pin == "O",
        _ => matches!(pin, "O" | "Q" | "LO" | "P" | "G"),
    }
}

fn set_ctrl(it: &mut Item, c: Ctrl) {
    it.input("CLK", Sig::Net(c.clk));
    it.input("CE", c.ce.map_or(Sig::Const(true), Sig::Net));
    if let Some(sr) = c.sr {
        it.input("SR", Sig::Net(sr));
    }
    it.attr("FF_SR_SYNC", Av::Bool(c.sync && c.sr.is_some()));
}

/// A flip-flop cell → (FF, control set). `None` for unsupported variants.
fn ff_of_cell(ctx: &mut Ctx, c: &Cell, luts: &mut Vec<Lut>) -> Result<Option<(Ff, Ctrl)>, String> {
    let t = c.typ.as_str();
    let (sr_pin, sync, srval) = match t {
        "FD" | "FDE" => (None, true, false),
        "FDR" | "FDRE" => (Some("R"), true, false),
        "FDS" | "FDSE" => (Some("S"), true, true),
        "FDC" | "FDCE" => (Some("CLR"), false, false),
        "FDP" | "FDPE" => (Some("PRE"), false, true),
        _ => return Ok(None),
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
        Bit::Net(n) => Sig::Net(n),
        Bit::Const(v) => {
            let n = ctx.fresh();
            luts.push(const_lut(v, n));
            Sig::Net(n)
        }
        Bit::Undef => return Err(format!("{}.D is unconnected", c.name)),
    };
    let init = c.params.get("INIT").copied().unwrap_or(srval as u64) & 1 == 1;
    Ok(Some((Ff { d, q, init, srval }, Ctrl { clk, ce, sr, sync: sync || sr.is_none() })))
}

// ----------------------------------------------------------------------------------------
// Carry chains

struct ChainBit {
    /// Propagate (LUT output) signal; the LUT that computes it.
    lut: Lut,
    /// Generate / data input of the MUXCY (`None` when the bit has no MUXCY).
    di: Option<Sig>,
    /// MULT_AND inputs when DI comes from one.
    prod: Option<(NetId, NetId)>,
    xor_out: Option<NetId>,
    mux_out: Option<NetId>,
}

fn pack_carry(ctx: &mut Ctx, p: &mut Packed, consumed: &mut HashSet<usize>) -> Result<(), String> {
    let nl = ctx.nl;
    let mut muxcy_by_ci: HashMap<NetId, Vec<usize>> = HashMap::new();
    let mut xorcy_by_ci: HashMap<NetId, Vec<usize>> = HashMap::new();
    let mut muxcy_outs: HashSet<NetId> = HashSet::new();
    let mut starts: Vec<usize> = Vec::new();
    let mut const_xors: Vec<usize> = Vec::new();
    for (ci, c) in nl.cells.iter().enumerate() {
        match c.typ.as_str() {
            "MUXCY" | "MUXCY_L" => {
                if let Bit::Net(n) = c.pin("CI") {
                    muxcy_by_ci.entry(n).or_default().push(ci);
                }
                if let Bit::Net(o) = c.pin(if c.typ == "MUXCY" { "O" } else { "LO" }) {
                    muxcy_outs.insert(o);
                }
            }
            "XORCY" | "XORCY_L" => match c.pin("CI") {
                Bit::Net(n) => xorcy_by_ci.entry(n).or_default().push(ci),
                _ => const_xors.push(ci),
            },
            _ => {}
        }
    }
    for (ci, c) in nl.cells.iter().enumerate() {
        if matches!(c.typ.as_str(), "MUXCY" | "MUXCY_L") {
            match c.pin("CI") {
                Bit::Net(n) if muxcy_outs.contains(&n) => {}
                _ => starts.push(ci),
            }
        }
    }
    // XORCYs whose CI is a plain net (not a carry): one-bit chains.
    let mut lone_xors: Vec<usize> = Vec::new();
    for (n, xs) in &xorcy_by_ci {
        if !muxcy_outs.contains(n) && !muxcy_by_ci.contains_key(n) {
            lone_xors.extend(xs);
        }
    }
    lone_xors.sort();
    lone_xors.extend(const_xors);

    let out_of = |c: &Cell| -> Bit { c.pin(if c.typ.ends_with("_L") { "LO" } else { "O" }) };
    let mut chains: Vec<(Sig, Vec<ChainBit>)> = Vec::new();
    let mut used: HashSet<usize> = HashSet::new();

    // Starts: MUXCY chains, then lone XORCYs. XORCYs sharing a start MUXCY's CI are
    // matched by their LI.
    let mut work: Vec<(Option<usize>, Option<usize>)> = starts.iter().map(|&m| (Some(m), None)).collect();
    work.extend(lone_xors.iter().map(|&x| (None, Some(x))));
    for (start_m, start_x) in work {
        if start_m.is_some_and(|m| used.contains(&m)) || start_x.is_some_and(|x| used.contains(&x)) {
            continue;
        }
        let first = start_m.or(start_x).unwrap();
        let c0 = sig(nl.cells[first].pin("CI"));
        let mut bits: Vec<ChainBit> = Vec::new();
        let mut cur_m = start_m;
        let mut cur_ci = c0;
        let mut first_bit = true;
        loop {
            // The XORCY of this bit: same CI, LI = MUXCY's S.
            let s_of_m = cur_m.map(|m| nl.cells[m].pin("S"));
            let x = if first_bit && start_x.is_some() {
                start_x
            } else {
                match cur_ci {
                    Sig::Net(n) => xorcy_by_ci.get(&n).and_then(|xs| {
                        xs.iter().copied().find(|&x| {
                            !used.contains(&x) && s_of_m.is_none_or(|s| nl.cells[x].pin("LI") == s)
                        })
                    }),
                    Sig::Const(_) => None,
                }
            };
            if cur_m.is_none() && x.is_none() {
                break;
            }
            let s = match (s_of_m, x) {
                (Some(s), _) => s,
                (None, Some(x)) => nl.cells[x].pin("LI"),
                _ => unreachable!(),
            };
            if let (Some(m), Some(x)) = (cur_m, x) {
                if nl.cells[x].pin("LI") != nl.cells[m].pin("S") {
                    return Err(format!(
                        "carry chain: {} and {} disagree on the propagate signal",
                        nl.cells[m].name, nl.cells[x].name
                    ));
                }
            }
            // The LUT computing S.
            let fresh = ctx.fresh();
            let lut = match s {
                Bit::Net(n) => match ctx.driver_cell(n) {
                    Some(dc) if is_lut_cell(&dc.typ) => lut_of_cell(dc)?,
                    _ => lut_for(Sig::Net(n), fresh),
                },
                other => lut_for(sig(other), fresh),
            };
            let (di, prod) = match cur_m {
                Some(m) => {
                    let di = nl.cells[m].pin("DI");
                    let mut prod = None;
                    if let Bit::Net(n) = di {
                        if let Some(dc) = ctx.driver_cell(n) {
                            if dc.typ == "MULT_AND" {
                                if let (Bit::Net(a), Bit::Net(b)) = (dc.pin("I0"), dc.pin("I1")) {
                                    prod = Some((a, b));
                                }
                            }
                        }
                    }
                    (Some(sig(di)), prod)
                }
                None => (None, None),
            };
            let xor_out = x.and_then(|x| out_of(&nl.cells[x]).into_net());
            let mux_out = cur_m.and_then(|m| out_of(&nl.cells[m]).into_net());
            if let Some(m) = cur_m {
                used.insert(m);
            }
            if let Some(x) = x {
                used.insert(x);
            }
            bits.push(ChainBit { lut, di, prod, xor_out, mux_out });
            first_bit = false;
            let Some(o) = mux_out else { break };
            cur_ci = Sig::Net(o);
            let next: Vec<usize> = muxcy_by_ci.get(&o).cloned().unwrap_or_default();
            match next.as_slice() {
                [] => cur_m = None,
                [m] => cur_m = Some(*m),
                _ => {
                    return Err(format!(
                        "carry chain: `{}` feeds several MUXCYs, which is not supported",
                        nl.net_names.get(&o).cloned().unwrap_or_default()
                    ));
                }
            }
            if cur_m.is_none() {
                // A final XORCY on the carry out (sum MSB).
                let has_x = xorcy_by_ci.get(&o).is_some_and(|xs| xs.iter().any(|x| !used.contains(x)));
                if !has_x {
                    break;
                }
            }
        }
        chains.push((c0, bits));
    }
    for (ci, c) in nl.cells.iter().enumerate() {
        if matches!(c.typ.as_str(), "MUXCY" | "MUXCY_L" | "XORCY" | "XORCY_L") {
            if !used.contains(&ci) {
                return Err(format!("carry cell {} is not part of a recognisable chain", c.name));
            }
            consumed.insert(ci);
        }
        if c.typ == "MULT_AND" {
            consumed.insert(ci);
        }
    }
    // MULT_AND outputs used elsewhere than a MUXCY DI need a real gate.
    for (ci, c) in nl.cells.iter().enumerate() {
        if c.typ != "MULT_AND" {
            continue;
        }
        let Bit::Net(o) = c.pin("LO") else { continue };
        if ctx.users_of(o).iter().any(|(u, pin)| !(pin == "DI" && consumed.contains(u))) {
            consumed.remove(&ci);
            return Err(format!("MULT_AND {} drives logic other than a carry chain", c.name));
        }
    }

    // Build slices. Each chain: bits 2j, 2j+1 → slice j (F, G).
    for (c0, mut bits) in chains {
        // The first slice's BX carries a constant carry-in (CYINIT = BX). When bit 0 also needs
        // BX for its MUXCY data input (its LUT has no pin left), start the chain with a
        // pass-through stage (LUT = 0 selects DI = the carry-in), so bit 0 moves to the G half
        // and uses BY instead.
        let b0 = &bits[0];
        if let (Sig::Const(_), Some(Sig::Net(n)), None) = (c0, b0.di, b0.prod) {
            if !b0.lut.pins.contains(&Some(n)) && b0.lut.free_pin().is_none() {
                let out = ctx.fresh();
                bits.insert(
                    0,
                    ChainBit {
                        lut: Lut { pins: [None; 4], table: 0, out },
                        di: Some(c0),
                        prod: None,
                        xor_out: None,
                        mux_out: None,
                    },
                );
            }
        }
        let nslices = bits.len().div_ceil(2);
        let base_idx = p.items.len();
        for j in 0..nslices {
            let mut it = Item::new(format!("carry{}_{j}", base_idx), ItemKind::Slice(false));
            for k in 0..2 {
                let Some(b) = bits.get(2 * j + k) else {
                    if k == 1 {
                        // Unused G stage: pass the carry through.
                        it.attr("CYSELG", Av::Enum("CONST_1"));
                        it.attr("CY0G", Av::Enum("CONST_0"));
                    }
                    continue;
                };
                let mut lut = b.lut.clone();
                let (bxy, cy0, cysel, lutname, xmux, xor_name, out, bout) = if k == 0 {
                    ("BX", "CY0F", "CYSELF", "F", "FXMUX", "FXOR", "X", "XB")
                } else {
                    ("BY", "CY0G", "CYSELG", "G", "GYMUX", "GXOR", "Y", "YB")
                };
                let bxy_busy = k == 0 && j == 0 && matches!(c0, Sig::Net(_));
                if let Some(di) = b.di {
                    let pin1 = if k == 0 { "F1" } else { "G1" };
                    let pin2 = if k == 0 { "F2" } else { "G2" };
                    let v = if let Some((a, bb)) = b.prod {
                        // MULT_AND: both inputs must be on pins 1 and 2.
                        for (target, net) in [(0usize, a), (1usize, bb)] {
                            let pos = lut.pins.iter().position(|x| *x == Some(net));
                            match pos {
                                Some(pp) => lut.swap_pins(pp, target),
                                None => {
                                    let fp =
                                        lut.free_pin().ok_or("carry chain: no LUT pin left for MULT_AND")?;
                                    lut.pins[fp] = Some(net);
                                    lut.swap_pins(fp, target);
                                }
                            }
                        }
                        "PROD"
                    } else {
                        match di {
                            Sig::Const(false) => "CONST_0",
                            Sig::Const(true) => "CONST_1",
                            Sig::Net(n) => {
                                if let Some(pp) = lut.pins.iter().position(|x| *x == Some(n)) {
                                    lut.swap_pins(pp, 0);
                                    pin1
                                } else if let Some(fp) = lut.free_pin() {
                                    lut.pins[fp] = Some(n);
                                    lut.swap_pins(fp, 0);
                                    pin1
                                } else if !bxy_busy {
                                    it.input(bxy, Sig::Net(n));
                                    bxy
                                } else {
                                    return Err("carry chain: no way to bring in the MUXCY data input".into());
                                }
                            }
                        }
                    };
                    let _ = pin2;
                    it.attr(cy0, Av::Enum(v));
                    it.attr(cysel, Av::Enum(lutname));
                } else {
                    // No MUXCY on this bit (last sum bit): the carry passes straight on.
                    it.attr(cysel, Av::Enum("CONST_1"));
                    it.attr(cy0, Av::Enum("CONST_0"));
                }
                put_lut(&mut it, k, &lut);
                if let Some(xo) = b.xor_out {
                    it.attr(xmux, Av::Enum(xor_name));
                    it.output(out, xo);
                }
                if let Some(mo) = b.mux_out {
                    // Carry leaving the chain (to logic): through XB/YB.
                    let ext = ctx.users_of(mo).iter().any(|(u, pin)| {
                        !(matches!(nl.cells[*u].typ.as_str(), "MUXCY" | "MUXCY_L" | "XORCY" | "XORCY_L")
                            && pin == "CI")
                    }) || ctx.nl.ports.iter().any(|pp| pp.bit == Bit::Net(mo));
                    if ext {
                        // XBMUX/YBMUX exist only in SLICEM (carry vs. shift-register out);
                        // their default is the carry, and SLICEL has the carry hardwired.
                        it.output(bout, mo);
                    }
                }
            }
            if j == 0 {
                it.attr("CYINIT", Av::Enum("BX"));
                it.input("BX", c0);
            } else {
                it.attr("CYINIT", Av::Enum("CIN"));
            }
            p.items.push(it);
        }
        p.units.push(Unit {
            members: (0..nslices).map(|j| (base_idx + j, (j / 2) as i32, (2 * (j % 2)) as u8)).collect(),
            bases: vec![0, 1],
            reserve: Vec::new(),
        });
    }
    Ok(())
}

trait IntoNet {
    fn into_net(self) -> Option<NetId>;
}
impl IntoNet for Bit {
    fn into_net(self) -> Option<NetId> {
        match self {
            Bit::Net(n) => Some(n),
            _ => None,
        }
    }
}

// ----------------------------------------------------------------------------------------
// LUT RAM and shift registers

fn pack_lutram(ctx: &mut Ctx, p: &mut Packed, consumed: &mut HashSet<usize>) -> Result<(), String> {
    let nl = ctx.nl;
    // Single-port 16x1 RAMs grouped by (address, clock, write enable): two per slice.
    let mut sp16: BTreeMap<(Vec<Bit>, Bit, Bit), Vec<usize>> = BTreeMap::new();
    // Shift registers grouped by (clock, enable): two per slice.
    let mut srls: BTreeMap<(Bit, Sig), Vec<usize>> = BTreeMap::new();
    for (ci, c) in nl.cells.iter().enumerate() {
        let t = c.typ.as_str();
        let wclk_inv = c.param("IS_WCLK_INVERTED") & 1 == 1 || c.param("IS_CLK_INVERTED") & 1 == 1;
        if wclk_inv && (t.starts_with("RAM") || t.starts_with("SRL")) {
            return Err(format!("{}: inverted clocks on LUT RAM are not supported", c.name));
        }
        match t {
            "RAM16X1S" => {
                let a: Vec<Bit> = (0..4).map(|i| c.pin(&format!("A{i}"))).collect();
                sp16.entry((a, c.pin("WCLK"), c.pin("WE"))).or_default().push(ci);
                consumed.insert(ci);
            }
            "SRL16" | "SRL16E" => {
                let ce = if t == "SRL16" { Sig::Const(true) } else { sig(c.pin("CE")) };
                srls.entry((c.pin("CLK"), ce)).or_default().push(ci);
                consumed.insert(ci);
            }
            "RAM16X1D" => {
                let mut it = Item::new(c.name.clone(), ItemKind::Slice(true));
                ram_common(&mut it, c, "WCLK", "WE")?;
                let a: Vec<Sig> = (0..4).map(|i| sig(c.pin(&format!("A{i}")))).collect();
                let dpra: Vec<Sig> = (0..4).map(|i| sig(c.pin(&format!("DPRA{i}")))).collect();
                let init = c.param("INIT") & 0xffff;
                ram_lut(&mut it, 1, &a, init);
                ram_lut(&mut it, 0, &dpra, init);
                it.attr("G_RAM_ENABLE", Av::Bool(true));
                it.attr("F_RAM_ENABLE", Av::Bool(true));
                it.attr("DIG_MUX", Av::Enum("BY"));
                it.attr("DIF_MUX", Av::Enum("ALT"));
                it.input("BY", sig(c.pin("D")));
                if let Some(n) = c.pin("SPO").into_net() {
                    it.output("Y", n);
                }
                if let Some(n) = c.pin("DPO").into_net() {
                    it.output("X", n);
                }
                p.items.push(it);
                consumed.insert(ci);
            }
            "RAM32X1S" => {
                let mut it = Item::new(c.name.clone(), ItemKind::Slice(true));
                ram_common(&mut it, c, "WCLK", "WE")?;
                let a: Vec<Sig> = (0..4).map(|i| sig(c.pin(&format!("A{i}")))).collect();
                let init = c.param("INIT");
                // F5 = BX ? F : G, and with SLICEWE0USED the F LUT is written when BX = 1:
                // F holds addresses 16..31, G holds 0..15.
                ram_lut(&mut it, 0, &a, (init >> 16) & 0xffff);
                ram_lut(&mut it, 1, &a, init & 0xffff);
                it.attr("G_RAM_ENABLE", Av::Bool(true));
                it.attr("F_RAM_ENABLE", Av::Bool(true));
                it.attr("SLICEWE0USED", Av::Bool(true));
                it.attr("DIG_MUX", Av::Enum("BY"));
                it.attr("DIF_MUX", Av::Enum("ALT"));
                it.input("BX", sig(c.pin("A4")));
                it.input("BY", sig(c.pin("D")));
                it.attr("FXMUX", Av::Enum("F5"));
                if let Some(n) = c.pin("O").into_net() {
                    it.output("X", n);
                }
                p.items.push(it);
                consumed.insert(ci);
            }
            "RAM64X1S" => {
                // SLICE0 holds addresses 32..63 (written when its BY = A5 is 1), SLICE2
                // 0..31; within each, F holds the upper 16 (BX = A4 = 1).
                let a: Vec<Sig> = (0..4).map(|i| sig(c.pin(&format!("A{i}")))).collect();
                let init = c.param("INIT");
                let idx0 = p.items.len();
                for (si, half_base) in [(0usize, 32u32), (2usize, 0u32)] {
                    let mut it = Item::new(format!("{}_s{si}", c.name), ItemKind::Slice(true));
                    ram_common(&mut it, c, "WCLK", "WE")?;
                    ram_lut(&mut it, 0, &a, (init >> (half_base + 16)) & 0xffff);
                    ram_lut(&mut it, 1, &a, (init >> half_base) & 0xffff);
                    it.attr("G_RAM_ENABLE", Av::Bool(true));
                    it.attr("F_RAM_ENABLE", Av::Bool(true));
                    it.attr("SLICEWE0USED", Av::Bool(true));
                    it.attr("DIF_MUX", Av::Enum("ALT"));
                    it.input("BX", sig(c.pin("A4")));
                    if si == 0 {
                        it.attr("SLICEWE1USED", Av::Bool(true));
                        it.attr("DIG_MUX", Av::Enum("ALT"));
                        it.input("BY", sig(c.pin("A5")));
                        it.attr("GYMUX", Av::Enum("FX"));
                        if let Some(n) = c.pin("O").into_net() {
                            it.output("Y", n);
                        }
                    } else {
                        it.attr("DIG_MUX", Av::Enum("BY"));
                        it.input("BY", sig(c.pin("D")));
                    }
                    p.items.push(it);
                }
                p.units.push(Unit {
                    members: vec![(idx0, 0, 0), (idx0 + 1, 0, 2)],
                    bases: vec![0],
                    reserve: Vec::new(),
                });
                consumed.insert(ci);
            }
            _ if t.starts_with("RAM") && !t.starts_with("RAMB") => {
                return Err(format!(
                    "{}: {t} is not supported by the open backend yet (supported LUT RAMs: RAM16X1S, RAM16X1D, RAM32X1S, RAM64X1S)",
                    c.name
                ));
            }
            _ => {}
        }
    }
    for ((_, _, _), cells) in sp16 {
        for pair in cells.chunks(2) {
            let c0 = &nl.cells[pair[0]];
            let mut it = Item::new(c0.name.clone(), ItemKind::Slice(true));
            ram_common(&mut it, c0, "WCLK", "WE")?;
            let a: Vec<Sig> = (0..4).map(|i| sig(c0.pin(&format!("A{i}")))).collect();
            // G LUT: its pins are the write address for both LUTs.
            ram_lut(&mut it, 1, &a, c0.param("INIT") & 0xffff);
            it.attr("G_RAM_ENABLE", Av::Bool(true));
            it.attr("DIG_MUX", Av::Enum("BY"));
            it.input("BY", sig(c0.pin("D")));
            if let Some(n) = c0.pin("O").into_net() {
                it.output("Y", n);
            }
            if let Some(&c1i) = pair.get(1) {
                let c1 = &nl.cells[c1i];
                ram_lut(&mut it, 0, &a, c1.param("INIT") & 0xffff);
                it.attr("F_RAM_ENABLE", Av::Bool(true));
                it.attr("DIF_MUX", Av::Enum("BX"));
                it.input("BX", sig(c1.pin("D")));
                if let Some(n) = c1.pin("O").into_net() {
                    it.output("X", n);
                }
            }
            p.items.push(it);
        }
    }
    for ((clk, ce), cells) in srls {
        for pair in cells.chunks(2) {
            let mut it = Item::new(nl.cells[pair[0]].name.clone(), ItemKind::Slice(true));
            it.input("CLK", Sig::Net(net_of(clk, "shift register clock")?));
            it.input("SR", ce);
            it.input("CE", Sig::Const(true));
            it.attr("FF_SR_ENABLE", Av::Bool(false));
            for (k, &cix) in pair.iter().enumerate() {
                let c = &nl.cells[cix];
                // First in G (BY data), second in F (BX data).
                let half = 1 - k;
                let a: Vec<Sig> = (0..4).map(|i| sig(c.pin(&format!("A{i}")))).collect();
                ram_lut(&mut it, half, &a, c.param("INIT") & 0xffff);
                let (shift, ram, dmux, din, out) = if half == 1 {
                    ("G_SHIFT_ENABLE", "G_RAM_ENABLE", "DIG_MUX", "BY", "Y")
                } else {
                    ("F_SHIFT_ENABLE", "F_RAM_ENABLE", "DIF_MUX", "BX", "X")
                };
                it.attr(shift, Av::Bool(true));
                it.attr(ram, Av::Bool(false));
                it.attr(dmux, Av::Enum(din));
                it.input(din, sig(c.pin("D")));
                if let Some(n) = c.pin("Q").into_net() {
                    it.output(out, n);
                }
            }
            p.items.push(it);
        }
    }
    let _ = ctx;
    Ok(())
}

fn ram_common(it: &mut Item, c: &Cell, clk: &str, we: &str) -> Result<(), String> {
    it.input("CLK", Sig::Net(net_of(c.pin(clk), &format!("{}.{clk}", c.name))?));
    it.input("SR", sig(c.pin(we)));
    it.input("CE", Sig::Const(true));
    // LUT write mode: SR is the write enable, the flip-flops do not see it.
    it.attr("FF_SR_ENABLE", Av::Bool(false));
    Ok(())
}

/// A LUT RAM half: address bits on pins 1..4 (constant address bits folded into the
/// contents is not possible for RAM, so they are tied at the pin).
fn ram_lut(it: &mut Item, k: usize, addr: &[Sig], init: u64) {
    for (i, a) in addr.iter().enumerate() {
        it.input(LUT_PINS[k][i], *a);
    }
    it.attr(["F", "G"][k], Av::Bits(init & 0xffff));
    it.luts += 1;
}

// ----------------------------------------------------------------------------------------
// Block RAM and multipliers

/// Returns the item and whether port B uses data pins 16..31 (shared with the multiplier).
fn pack_bram(c: &Cell) -> Result<(Item, bool), String> {
    let (wa, wb) = ramb16_widths(&c.typ).ok_or_else(|| format!("{}: unknown block RAM {}", c.name, c.typ))?;
    let mut it = Item::new(c.name.clone(), ItemKind::Bram);
    let dual = wb.is_some();
    let ports: Vec<(&str, &str, usize)> =
        if dual { vec![("A", "A", wa), ("B", "B", wb.unwrap())] } else { vec![("A", "", wa)] };
    let mut wide_b = false;
    for &(hw, lib, w) in &ports {
        let (d, pbits) = width_split(w);
        let ab = addr_bits(w);
        let wname = match w {
            1 => "_1",
            2 => "_2",
            4 => "_4",
            9 => "_9",
            18 => "_18",
            _ => "_36",
        };
        it.attr(&format!("DATA_WIDTH_{hw}"), Av::Enum(wname));
        let addr = c.pins(&format!("ADDR{lib}"));
        for (j, b) in addr.iter().enumerate().take(ab) {
            it.input(&format!("ADDR{hw}[{}]", j + (14 - ab)), sig(*b));
        }
        let di = c.pins(&format!("DI{lib}"));
        for (j, b) in di.iter().enumerate().take(d) {
            it.input(&format!("DI{hw}[{j}]"), sig(*b));
            if hw == "B" && j >= 16 {
                wide_b = true;
            }
        }
        let dip = c.pins(&format!("DIP{lib}"));
        for (j, b) in dip.iter().enumerate().take(pbits) {
            it.input(&format!("DIP{hw}[{j}]"), sig(*b));
        }
        for (j, b) in c.pins(&format!("DO{lib}")).iter().enumerate().take(d) {
            if let Bit::Net(n) = b {
                it.output(&format!("DO{hw}[{j}]"), *n);
            }
        }
        for (j, b) in c.pins(&format!("DOP{lib}")).iter().enumerate().take(pbits) {
            if let Bit::Net(n) = b {
                it.output(&format!("DOP{hw}[{j}]"), *n);
            }
        }
        let clk = c.pin(&format!("CLK{lib}"));
        it.input(&format!("CLK{hw}"), sig(clk));
        it.input(&format!("EN{hw}"), sig_or(c, &format!("EN{lib}"), true));
        it.input(&format!("RST{hw}"), sig_or(c, &format!("SSR{lib}"), false));
        it.input(&format!("WE{hw}[0]"), sig_or(c, &format!("WE{lib}"), false));
        let suffix = if dual { format!("_{lib}") } else { String::new() };
        let init = bram_param36(c, &format!("INIT{suffix}"), w);
        let srval = bram_param36(c, &format!("SRVAL{suffix}"), w);
        it.attr(&format!("INIT_{hw}"), Av::Vec(init));
        it.attr(&format!("SRVAL_{hw}"), Av::Vec(srval));
        let mode = c.param_str(&format!("WRITE_MODE{suffix}")).unwrap_or_else(|| "WRITE_FIRST".into());
        let mode: &'static str = match mode.as_str() {
            "READ_FIRST" => "READ_FIRST",
            "NO_CHANGE" => "NO_CHANGE",
            _ => "WRITE_FIRST",
        };
        it.attr(&format!("WRITE_MODE_{hw}"), Av::Enum(mode));
    }
    if !dual {
        // Port B unused: disabled.
        it.attr(
            "DATA_WIDTH_B",
            Av::Enum(match wa {
                1 => "_1",
                2 => "_2",
                4 => "_4",
                9 => "_9",
                18 => "_18",
                _ => "_36",
            }),
        );
        it.input("ENB", Sig::Const(false));
        it.input("WEB[0]", Sig::Const(false));
        it.input("RSTB", Sig::Const(false));
        it.attr("WRITE_MODE_B", Av::Enum("WRITE_FIRST"));
    }
    // Contents.
    let mut data = vec![false; 16384];
    for blk in 0..64 {
        let v = c.param_bits(&format!("INIT_{blk:02X}"), 256);
        data[blk * 256..blk * 256 + 256].copy_from_slice(&v);
    }
    let mut datap = vec![false; 2048];
    for blk in 0..8 {
        let v = c.param_bits(&format!("INITP_{blk:02X}"), 256);
        datap[blk * 256..blk * 256 + 256].copy_from_slice(&v);
    }
    it.attr("DATA", Av::Vec(data));
    it.attr("DATAP", Av::Vec(datap));
    it.attr("WW_VALUE_A", Av::Enum("NONE"));
    it.attr("WW_VALUE_B", Av::Enum("NONE"));
    Ok((it, wide_b))
}

fn sig_or(c: &Cell, pin: &str, default: bool) -> Sig {
    match c.pin(pin) {
        Bit::Undef => Sig::Const(default),
        b => sig(b),
    }
}

/// `INIT_A` / `SRVAL_A` of a library primitive (data bits, then parity bits) → the
/// 36-bit hardware value (32 data bits, then 4 parity bits).
fn bram_param36(c: &Cell, name: &str, w: usize) -> Vec<bool> {
    let (d, pbits) = width_split(w);
    let v = c.param_bits(name, d + pbits);
    let mut out = vec![false; 36];
    out[..d].copy_from_slice(&v[..d]);
    out[32..32 + pbits].copy_from_slice(&v[d..d + pbits]);
    out
}

fn pack_mult(c: &Cell) -> Result<Item, String> {
    let mut it = Item::new(c.name.clone(), ItemKind::Mult);
    let a = c.pins("A");
    let b = c.pins("B");
    for j in 0..18 {
        it.input(&format!("A[{j}]"), a.get(j).map_or(Sig::Const(false), |x| sig(*x)));
        it.input(&format!("B[{j}]"), b.get(j).map_or(Sig::Const(false), |x| sig(*x)));
    }
    for (j, bit) in c.pins("P").iter().enumerate() {
        if let Bit::Net(n) = bit {
            it.output(&format!("P[{j}]"), *n);
        }
    }
    let (areg, breg, preg) = match c.typ.as_str() {
        "MULT18X18" => (false, false, false),
        "MULT18X18S" => (false, false, true),
        _ => (c.param("AREG") & 1 == 1, c.param("BREG") & 1 == 1, c.param("PREG") & 1 == 1),
    };
    if c.typ == "MULT18X18SIO" && c.param_str("B_INPUT").is_some_and(|s| s == "CASCADE") {
        return Err(format!("{}: multiplier cascade (B_INPUT = CASCADE) is not supported", c.name));
    }
    it.attr("AREG", Av::Bool(areg));
    it.attr("BREG", Av::Bool(breg));
    it.attr("PREG", Av::Bool(preg));
    it.attr("B_INPUT", Av::Enum("DIRECT"));
    if areg || breg || preg {
        it.input("CLK", sig(c.pin(if c.typ == "MULT18X18S" { "C" } else { "CLK" })));
        let pins: &[(&str, &str, bool)] = if c.typ == "MULT18X18S" {
            &[("CEP", "CE", true), ("RSTP", "R", false)]
        } else {
            &[
                ("CEA", "CEA", true),
                ("CEB", "CEB", true),
                ("CEP", "CEP", true),
                ("RSTA", "RSTA", false),
                ("RSTB", "RSTB", false),
                ("RSTP", "RSTP", false),
            ]
        };
        for &(hw, lib, def) in pins {
            it.input(hw, sig_or(c, lib, def));
        }
    }
    Ok(it)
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

    #[test]
    fn swap_pins_keeps_function() {
        // f = pin1 & !pin3
        let mut l = Lut { pins: [Some(1), None, Some(3), None], table: 0, out: 9 };
        for i in 0..16u16 {
            if i & 1 == 1 && (i >> 2) & 1 == 0 {
                l.table |= 1 << i;
            }
        }
        let orig = l.clone();
        l.swap_pins(2, 0);
        assert_eq!(l.pins[0], Some(3));
        for i in 0..16u16 {
            let (a, c) = (i & 1, (i >> 2) & 1);
            let j = (c) | (a << 2) | (i & 0b1010);
            assert_eq!((orig.table >> i) & 1, (l.table >> j) & 1);
        }
    }
}
