//! The open place-and-route flow: Yosys netlist + pin constraints → `.bit`.
//!
//! ```text
//! netlist ─ pack ─► slices/IOs ─ place (annealing) ─► sites ─ route (PathFinder) ─► wires
//!                                                          └─ bitgen (database) ─► .bit
//! ```
//!
//! Configuration choices (IO standards, slice modes, start-up settings) follow what
//! ISE writes for the same primitives; see `docs/OPEN_FLOW.md`.

pub mod gatesim;
pub mod netlist;
pub mod pack;
pub mod place;
pub mod route;
pub mod sim;
pub mod verify;

use std::collections::{BTreeMap, HashMap};

use prjcombine_entity::EntityId;
use prjcombine_interconnect::coord::{BelCoord, TileCoord, WireCoord};
use prjcombine_interconnect::db::{BelAttribute, BelAttributeType, BelInfo, BelInput, BelKind, BelSlotId};
use prjcombine_virtex2::bitstream::{BitPos, BitRect, Bitstream, Reg};
use prjcombine_virtex2::expanded::ExpandedDevice;

use crate::Fabric;
use crate::graph::{NodeId, RoutingGraph};
use pack::{IoKind, NetId};
use route::NetReq;

#[derive(Debug, Clone)]
pub struct Options {
    pub device: String,
    pub package: String,
    /// `true`: start-up clocked by JTAG (Adept / openFPGALoader). `false`: CCLK (Platform Flash).
    pub startup_jtag: bool,
    pub seed: u64,
    /// Text for the `.bit` header's design field.
    pub design_name: String,
    /// When non-zero, simulate this many cycles of the bitstream (rebuilt from its own
    /// configuration bits) against the netlist and fail on any difference.
    pub sim_cycles: usize,
    /// Pull resistor per input port (`PULLUP`, `PULLDOWN`, `KEEPER`), from the UCF.
    pub pulls: HashMap<String, String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            device: "xc3s500e".into(),
            package: "fg320".into(),
            startup_jtag: true,
            seed: 1,
            design_name: "design".into(),
            sim_cycles: 0,
            pulls: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub slices: usize,
    pub luts: usize,
    pub ffs: usize,
    pub ios: usize,
    pub nets: usize,
    pub wires: usize,
}

pub struct Output {
    /// Complete `.bit` file.
    pub bit: Vec<u8>,
    pub summary: Summary,
    /// Per-port pin assignment that was used.
    pub pins: BTreeMap<String, String>,
}

/// Value for [`Config::set_attr`].
pub enum Val<'a> {
    Bits(u64),
    Bool(bool),
    Enum(&'a str),
}

/// Writes semantic settings (bel attributes, input inversions) into a [`Bitstream`].
pub struct Config<'a> {
    pub edev: &'a ExpandedDevice<'a>,
    pub bs: Bitstream,
}

impl Config<'_> {
    pub fn set_bit(&mut self, pos: BitPos, val: bool) {
        match pos {
            BitPos::Main(frame, bit) => {
                let idx = frame * self.bs.frame_len + bit;
                self.bs.frame_data.set(idx, val);
            }
            BitPos::Reg(reg, bit) => {
                let r = self.bs.regs.entry(reg).or_insert(0);
                if val {
                    *r |= 1 << bit;
                } else {
                    *r &= !(1 << bit);
                }
            }
            BitPos::RegPresent(_) | BitPos::Fixup(..) => {}
        }
    }

    fn rects(&self, tcrd: TileCoord) -> Vec<BitRect> {
        self.edev.tile_bits(tcrd).into_values().collect()
    }

    fn bel(
        &self,
        tcrd: TileCoord,
        slot: BelSlotId,
    ) -> Result<(&prjcombine_interconnect::db::Bel, &prjcombine_interconnect::db::BelClass), String> {
        let db = self.edev.egrid.db;
        let tcls = &db.tile_classes[self.edev.egrid[tcrd].class];
        let Some(BelInfo::Bel(b)) = tcls.bels.get(slot) else {
            return Err(format!("{} has no bel {}", tcls.name, db.bel_slots[slot].name));
        };
        let BelKind::Class(c) = db.bel_slots[slot].kind else { return Err("routing bel".into()) };
        Ok((b, &db.bel_classes[c]))
    }

    pub fn set_attr(&mut self, tcrd: TileCoord, slot: BelSlotId, name: &str, val: Val) -> Result<(), String> {
        let db = self.edev.egrid.db;
        let rects = self.rects(tcrd);
        let (b, class) = self.bel(tcrd, slot)?;
        let (aid, cattr) = class
            .attributes
            .iter()
            .find(|(_, a)| a.name == name)
            .ok_or_else(|| format!("bel {} has no attribute {name}", db.bel_slots[slot].name))?;
        let attr =
            b.attributes.get(aid).ok_or_else(|| format!("attribute {name} not present in this tile"))?;
        let mut writes: Vec<(BitPos, bool)> = Vec::new();
        match (attr, val) {
            (BelAttribute::BitVec(bits), Val::Bits(v)) => {
                for (i, pb) in bits.iter().enumerate() {
                    let pos = crate::graph::tile_bit(&rects, pb.bit).ok_or("bit outside tile")?;
                    writes.push((pos, ((v >> i) & 1 == 1) ^ pb.inv));
                }
            }
            (BelAttribute::BitVec(bits), Val::Bool(v)) => {
                let pb = bits[0];
                let pos = crate::graph::tile_bit(&rects, pb.bit).ok_or("bit outside tile")?;
                writes.push((pos, v ^ pb.inv));
            }
            (BelAttribute::Enum(e), Val::Enum(vname)) => {
                let BelAttributeType::Enum(ecls) = cattr.typ else {
                    return Err(format!("{name} is not an enum"));
                };
                let (vid, _) = db.enum_classes[ecls]
                    .values
                    .iter()
                    .find(|(_, n)| n.as_str() == vname)
                    .ok_or_else(|| format!("{name} has no value {vname}"))?;
                let pat = e.values.get(vid).ok_or_else(|| format!("{name}={vname} has no encoding"))?;
                for (&tb, v) in e.bits.iter().zip(pat.iter()) {
                    let pos = crate::graph::tile_bit(&rects, tb).ok_or("bit outside tile")?;
                    writes.push((pos, v));
                }
            }
            _ => return Err(format!("wrong value kind for {name}")),
        }
        for (p, v) in writes {
            self.set_bit(p, v);
        }
        Ok(())
    }

    /// Does this bel instance have the attribute?
    pub fn has_attr(&self, tcrd: TileCoord, slot: BelSlotId, name: &str) -> bool {
        let Ok((b, class)) = self.bel(tcrd, slot) else { return false };
        class
            .attributes
            .iter()
            .find(|(_, a)| a.name == name)
            .is_some_and(|(aid, _)| b.attributes.get(aid).is_some())
    }

    /// Set the programmable inverter of a bel input.
    pub fn set_input_inverted(
        &mut self,
        tcrd: TileCoord,
        slot: BelSlotId,
        pin: &str,
        inv: bool,
    ) -> Result<(), String> {
        let rects = self.rects(tcrd);
        let (b, class) = self.bel(tcrd, slot)?;
        let (id, ..) =
            class.inputs.iter().find(|(_, n, ..)| *n == pin).ok_or_else(|| format!("no input {pin}"))?;
        match b.inputs.get(id) {
            Some(BelInput::Invertible(_, pb)) => {
                let pos = crate::graph::tile_bit(&rects, pb.bit).ok_or("bit outside tile")?;
                let pb = *pb;
                self.set_bit(pos, inv ^ pb.inv);
                Ok(())
            }
            _ => Err(format!("input {pin} is not invertible")),
        }
    }
}

fn slot_by_name(edev: &ExpandedDevice, name: &str) -> Result<BelSlotId, String> {
    edev.egrid
        .db
        .bel_slots
        .iter()
        .find(|(_, s)| s.name == name)
        .map(|(id, _)| id)
        .ok_or_else(|| format!("no bel slot {name}"))
}

fn bel_class<'a>(edev: &'a ExpandedDevice, bel: BelCoord) -> &'a prjcombine_interconnect::db::BelClass {
    let db = edev.egrid.db;
    match db.bel_slots[bel.slot].kind {
        BelKind::Class(c) => &db.bel_classes[c],
        BelKind::Routing => unreachable!(),
    }
}

fn input_wire(edev: &ExpandedDevice, bel: BelCoord, pin: &str) -> Result<WireCoord, String> {
    let class = bel_class(edev, bel);
    let (id, ..) =
        class.inputs.iter().find(|(_, n, ..)| *n == pin).ok_or_else(|| format!("no input {pin}"))?;
    Ok(edev.egrid.get_bel_input(bel, id).wire)
}

/// Wires driven by a bel output; empty when this bel instance does not have the pin.
pub(crate) fn output_wires(
    edev: &ExpandedDevice,
    bel: BelCoord,
    pin: &str,
) -> Result<Vec<WireCoord>, String> {
    let class = bel_class(edev, bel);
    let (id, ..) =
        class.outputs.iter().find(|(_, n, ..)| *n == pin).ok_or_else(|| format!("no output {pin}"))?;
    let tcrd = edev.egrid.bel_tile(bel);
    let tcls = &edev.egrid.db.tile_classes[edev.egrid[tcrd].class];
    match tcls.bels.get(bel.slot) {
        Some(BelInfo::Bel(b)) if b.outputs.get(id).is_some() => Ok(edev.egrid.get_bel_output(bel, id)),
        _ => Ok(Vec::new()),
    }
}

const IDCODES: &[(&str, u32)] = &[
    ("xc3s100e", 0x01c10093),
    ("xc3s250e", 0x01c1a093),
    ("xc3s500e", 0x01c22093),
    ("xc3s1200e", 0x01c2e093),
    ("xc3s1600e", 0x01c3a093),
];

/// Run the whole open flow.
pub fn run(
    fabric: &Fabric,
    netlist_json: &str,
    top: Option<&str>,
    pins: &HashMap<String, String>,
    opts: &Options,
    log: &mut dyn FnMut(String),
) -> Result<Output, String> {
    let nl = netlist::parse_yosys_json(netlist_json, top)?;
    let packed = pack::pack(&nl)?;
    let summary_luts =
        packed.slices.iter().flat_map(|s| s.halves.iter().flatten()).filter(|h| h.lut.is_some()).count();
    let summary_ffs =
        packed.slices.iter().flat_map(|s| s.halves.iter().flatten()).filter(|h| h.ff.is_some()).count();
    log(format!(
        "packed: {} slices ({summary_luts} LUTs, {summary_ffs} flip-flops), {} IOs, {} clock(s)",
        packed.slices.len(),
        packed.ios.len(),
        packed.clocks.len()
    ));

    let (dev, chip) = fabric.device(&opts.device).map_err(|e| e.to_string())?;
    let edev = chip.expand_grid(&fabric.db.int);
    let bond_id = dev
        .bonds
        .get(&opts.package)
        .map(|(_, b)| *b)
        .ok_or_else(|| format!("{} has no package {}", opts.device, opts.package))?;
    let bond = &fabric.db.bonds[bond_id];

    // --- pins ----------------------------------------------------------------------------
    let pin_of = |port: &str| -> Result<(String, BelCoord), String> {
        let pin = pins
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(port))
            .map(|(_, v)| v.to_ascii_uppercase())
            .ok_or_else(|| format!("port `{port}` has no LOC constraint"))?;
        let pads = bond.pins.get(&pin).ok_or_else(|| format!("{pin} is not a pin of {}", opts.package))?;
        let pad = pads
            .iter()
            .find(|p| edev.egrid.db.bel_slots[p.bel.slot].name.starts_with("IOI"))
            .ok_or_else(|| format!("pin {pin} (port `{port}`) is not a user IO"))?;
        Ok((pin, pad.bel))
    };
    let mut io_bel: BTreeMap<String, (String, BelCoord)> = BTreeMap::new();
    for io in &packed.ios {
        io_bel.insert(io.port.clone(), pin_of(&io.port)?);
    }
    for c in &packed.clocks {
        io_bel.insert(c.port.clone(), pin_of(&c.port)?);
    }
    let mut used_pins: HashMap<String, String> = HashMap::new();
    for (port, (pin, _)) in &io_bel {
        if let Some(other) = used_pins.insert(pin.clone(), port.clone()) {
            return Err(format!("pin {pin} assigned to both `{other}` and `{port}`"));
        }
    }
    let io_pos: HashMap<String, (i32, i32)> = io_bel
        .iter()
        .map(|(p, (_, b))| (p.clone(), (b.cell.col.to_idx() as i32, b.cell.row.to_idx() as i32)))
        .collect();

    // --- placement -----------------------------------------------------------------------
    let slice_slots: Vec<BelSlotId> =
        (0..4).map(|i| slot_by_name(&edev, &format!("SLICE[{i}]"))).collect::<Result<_, _>>()?;
    let mut sites: Vec<BelCoord> = Vec::new();
    for (tcrd, tile) in edev.egrid.tiles() {
        if edev.egrid.db.tile_classes[tile.class].name == "CLB" {
            for &s in &slice_slots {
                sites.push(BelCoord { cell: tcrd.cell, slot: s });
            }
        }
    }
    let prob = place::Problem {
        sites: sites.iter().map(|b| (b.cell.col.to_idx() as i32, b.cell.row.to_idx() as i32)).collect(),
        items: packed.slices.len(),
        nets: place::nets_of(&packed, &io_pos),
    };
    let placement = place::anneal(&prob, opts.seed)?;
    let slice_bel: Vec<BelCoord> = placement.iter().map(|&s| sites[s]).collect();
    log(format!("placed {} slices", slice_bel.len()));

    // --- routing -------------------------------------------------------------------------
    let t = std::time::Instant::now();
    let graph = RoutingGraph::build(&edev);
    log(format!(
        "routing graph: {} wires, {} switches ({:.1}s)",
        graph.wires.len(),
        graph.edges.len(),
        t.elapsed().as_secs_f64()
    ));
    let node = |w: WireCoord| -> Result<NodeId, String> {
        graph.lookup(&edev, w).ok_or_else(|| format!("wire {} is not routable", w.to_string(edev.egrid.db)))
    };

    let mut sources: HashMap<NetId, Vec<NodeId>> = HashMap::new();
    let mut sinks: HashMap<NetId, Vec<NodeId>> = HashMap::new();
    let mut add_src = |n: NetId, ws: Vec<WireCoord>| -> Result<(), String> {
        let nodes: Vec<NodeId> = ws.into_iter().filter_map(|w| graph.lookup(&edev, w)).collect();
        if nodes.is_empty() {
            return Err("bel output not connected to routing".into());
        }
        if sources.insert(n, nodes).is_some() {
            return Err(format!("net {n} has two drivers"));
        }
        Ok(())
    };
    let mut sink_list: Vec<(NetId, NodeId)> = Vec::new();

    for (i, s) in packed.slices.iter().enumerate() {
        let bel = slice_bel[i];
        for (k, h) in s.halves.iter().enumerate() {
            let Some(h) = h else { continue };
            let (lutn, out, d, q) = if k == 0 { ("F", "X", "BX", "XQ") } else { ("G", "Y", "BY", "YQ") };
            if let Some(l) = &h.lut {
                for (p, net) in l.pins.iter().enumerate() {
                    if let Some(net) = net {
                        sink_list.push((*net, node(input_wire(&edev, bel, &format!("{lutn}{}", p + 1))?)?));
                    }
                }
                if let Some(net) = h.lut_out_routed(&packed.sinks) {
                    add_src(net, output_wires(&edev, bel, out)?)?;
                }
            }
            if let Some(f) = &h.ff {
                if let Some(dn) = f.d {
                    sink_list.push((dn, node(input_wire(&edev, bel, d)?)?));
                }
                add_src(f.q, output_wires(&edev, bel, q)?)?;
            }
        }
        if let Some(c) = s.ctrl {
            sink_list.push((c.clk, node(input_wire(&edev, bel, "CLK")?)?));
            if let Some(ce) = c.ce {
                sink_list.push((ce, node(input_wire(&edev, bel, "CE")?)?));
            }
            if let Some(sr) = c.sr {
                sink_list.push((sr, node(input_wire(&edev, bel, "SR")?)?));
            }
        }
    }
    for io in &packed.ios {
        let (_, bel) = io_bel[&io.port];
        match io.kind {
            IoKind::Input => add_src(io.net, output_wires(&edev, bel, "I")?)?,
            IoKind::Output => sink_list.push((io.net, node(input_wire(&edev, bel, "O1")?)?)),
        }
    }
    for c in &packed.clocks {
        let (_, bel) = io_bel[&c.port];
        // Only global-clock pads have a CLKPAD output that reaches a BUFG.
        let pads: Vec<WireCoord> = output_wires(&edev, bel, "CLKPAD")
            .unwrap_or_default()
            .into_iter()
            .filter(|&w| graph.lookup(&edev, w).is_some())
            .collect();
        if pads.is_empty() {
            return Err(format!(
                "clock `{}` is on pin {}, which is not a global clock pin (use B8 for the Nexys 2 oscillator)",
                c.port, io_bel[&c.port].0
            ));
        }
        add_src(c.net, pads)?;
    }
    for (n, s) in sink_list {
        sinks.entry(n).or_default().push(s);
    }
    let mut reqs: Vec<NetReq> = Vec::new();
    let mut req_nets: Vec<NetId> = Vec::new();
    for (net, ss) in &sinks {
        let src = sources.get(net).ok_or_else(|| {
            format!(
                "net `{}` has loads but no driver",
                packed.net_names.get(net).cloned().unwrap_or(net.to_string())
            )
        })?;
        let name = packed.net_names.get(net).cloned().unwrap_or_else(|| format!("n{net}"));
        reqs.push(NetReq { name, sources: src.clone(), sinks: ss.clone() });
        req_nets.push(*net);
    }
    let sol = route::route(&graph, &reqs, log)?;
    route::drivers(&graph, &sol)?;
    let wires: usize = sol.iter().map(Vec::len).sum();

    // --- bitstream -----------------------------------------------------------------------
    let mut cfg = Config { edev: &edev, bs: edev.empty_bitstream() };
    for edges in &sol {
        for &e in edges {
            for (p, v) in graph.config(e) {
                cfg.set_bit(p, v);
            }
        }
    }
    let tile_of = |bel: BelCoord| edev.egrid.bel_tile(bel);
    for (i, s) in packed.slices.iter().enumerate() {
        let bel = slice_bel[i];
        let tcrd = tile_of(bel);
        let sname = &edev.egrid.db.bel_slots[bel.slot].name;
        let slicem = sname.ends_with("[0]") || sname.ends_with("[2]");
        if slicem {
            // Plain logic: LUT RAM off (as ISE writes for every used SLICEM).
            cfg.set_attr(tcrd, bel.slot, "F_RAM_ENABLE", Val::Bool(false))?;
            cfg.set_attr(tcrd, bel.slot, "G_RAM_ENABLE", Val::Bool(false))?;
        }
        for (k, h) in s.halves.iter().enumerate() {
            let Some(h) = h else { continue };
            let (lutn, dmux, xname, init, srval) = if k == 0 {
                ("F", "DXMUX", "X", "FFX_INIT", "FFX_SRVAL")
            } else {
                ("G", "DYMUX", "Y", "FFY_INIT", "FFY_SRVAL")
            };
            if let Some(l) = &h.lut {
                cfg.set_attr(tcrd, bel.slot, lutn, Val::Bits(l.table as u64))?;
            }
            if let Some(f) = &h.ff {
                let src = if f.d.is_none() {
                    xname
                } else if k == 0 {
                    "BX"
                } else {
                    "BY"
                };
                cfg.set_attr(tcrd, bel.slot, dmux, Val::Enum(src))?;
                cfg.set_attr(tcrd, bel.slot, init, Val::Bits(f.init as u64))?;
                cfg.set_attr(tcrd, bel.slot, srval, Val::Bits(f.srval as u64))?;
            }
        }
        if let Some(c) = s.ctrl {
            cfg.set_attr(tcrd, bel.slot, "FF_SR_SYNC", Val::Bool(c.sync && c.sr.is_some()))?;
            if c.ce.is_none() {
                // Unused CE: pass the IMUX pull-up straight through (CE = 1).
                let w = input_wire(&edev, bel, "CE")?;
                let n = node(w)?;
                for &e in &graph.fanin[n as usize] {
                    let cfgbits: Vec<_> = graph.config(e).collect();
                    let from = graph.edges[e as usize].from;
                    if cfgbits.len() == 1 && graph.name(&edev, from).contains("IMUX_CE") {
                        let (p, v) = cfgbits[0];
                        cfg.set_bit(p, v);
                    }
                }
            }
        }
    }

    // IOs: LVCMOS25, 12 mA, slow slew; the settings ISE writes by default.
    let iob_slot_of = |pad: BelCoord| -> Result<(TileCoord, BelSlotId), String> {
        for (tcrd, tile) in edev.egrid.tiles() {
            let tcls = &edev.egrid.db.tile_classes[tile.class];
            if !tcls.name.starts_with("IOB_") || !tile.cells.values().any(|&c| c == pad.cell) {
                continue;
            }
            let data = prjcombine_virtex2::iob::get_iob_data(chip.kind, tile.class);
            for e in &data.iobs {
                if tile.cells[e.cell] == pad.cell && e.ioi == pad.slot {
                    return Ok((tcrd, e.iob));
                }
            }
        }
        Err(format!("no IOB for pad {}", pad.to_string(edev.egrid.db)))
    };
    let mut input_pads: Vec<BelCoord> = Vec::new();
    for io in &packed.ios {
        let (_, bel) = io_bel[&io.port];
        let (itile, islot) = iob_slot_of(bel)?;
        cfg.set_attr(itile, islot, "PULL", Val::Enum("NONE"))?;
        match io.kind {
            IoKind::Input => input_pads.push(bel),
            IoKind::Output => {
                if !cfg.has_attr(itile, islot, "OUTPUT_ENABLE") {
                    return Err(format!(
                        "port `{}` is an output but {} is an input-only pin on the {}",
                        io.port,
                        io_bel[&io.port].0,
                        opts.device.to_ascii_uppercase()
                    ));
                }
                cfg.set_attr(itile, islot, "OUTPUT_ENABLE", Val::Bits(0b11))?;
                cfg.set_attr(itile, islot, "S3E_PDRIVE", Val::Bits(0xe))?;
                cfg.set_attr(itile, islot, "S3E_NDRIVE", Val::Bits(0x6))?;
                let otile = tile_of(bel);
                cfg.set_attr(otile, bel.slot, "MUX_O", Val::Enum("O1"))?;
                cfg.set_attr(otile, bel.slot, "MUX_T", Val::Enum("T1"))?;
                // T1 is not routed: the IMUX pull-up, inverted, keeps the driver enabled.
                cfg.set_input_inverted(otile, bel.slot, "T1", true)?;
            }
        }
    }
    for c in &packed.clocks {
        input_pads.push(io_bel[&c.port].1);
    }
    let mut input_pads: Vec<(String, BelCoord)> = input_pads
        .into_iter()
        .map(|b| (io_bel.iter().find(|(_, (_, x))| *x == b).map(|(p, _)| p.clone()).unwrap_or_default(), b))
        .collect();
    input_pads.sort_by(|a, b| a.0.cmp(&b.0));
    for (port, bel) in input_pads {
        let (itile, islot) = iob_slot_of(bel)?;
        let pull = opts
            .pulls
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&port))
            .map(|(_, v)| v.to_ascii_uppercase())
            .unwrap_or_else(|| "NONE".into());
        if !matches!(pull.as_str(), "NONE" | "PULLUP" | "PULLDOWN" | "KEEPER") {
            return Err(format!("port `{port}`: unknown pull setting {pull}"));
        }
        cfg.set_attr(itile, islot, "PULL", Val::Enum(&pull))?;
        cfg.set_attr(itile, islot, "IBUF_MODE", Val::Enum("CMOS_HV"))?;
        // Input-only IOBs have an explicit enable; bidirectional ones get drive strength 0.
        if cfg.has_attr(itile, islot, "IBUF_ENABLE") {
            cfg.set_attr(itile, islot, "IBUF_ENABLE", Val::Bool(true))?;
        }
        for drive in ["S3E_PDRIVE", "S3E_NDRIVE"] {
            if cfg.has_attr(itile, islot, drive) {
                cfg.set_attr(itile, islot, drive, Val::Bits(0))?;
            }
        }
    }

    // Device-wide settings (bank bias, start-up sequence), as BitGen writes them.
    for (tcrd, tile) in edev.egrid.tiles() {
        let tcls = &edev.egrid.db.tile_classes[tile.class];
        let name = tcls.name.as_str();
        if name.starts_with("CNR_") {
            for (slot, _) in &tcls.bels {
                if edev.egrid.db.bel_slots[slot].name.starts_with("BANK") {
                    cfg.set_attr(tcrd, slot, "S3E_LVDSBIAS", Val::Bits(0x00a014))?;
                }
                if name.starts_with("CNR_SW") && edev.egrid.db.bel_slots[slot].name == "MISC_SW" {
                    cfg.set_attr(tcrd, slot, "SEND_VGG", Val::Bits(0x8))?;
                    cfg.set_attr(tcrd, slot, "VGG_SENDMAX", Val::Bool(true))?;
                }
            }
        }
        if name.starts_with("GLOBAL") {
            let slot = slot_by_name(&edev, "GLOBAL")?;
            // Register defaults from BitGen (COR = 0x31e5 with a CCLK start-up), then the
            // settings Open Nexys chooses.
            cfg.bs.regs.insert(Reg::Cor0, 0x0000_31e5);
            cfg.bs.regs.insert(Reg::Ctl0, 0);
            cfg.set_attr(tcrd, slot, "GWE_CYCLE", Val::Enum("_6"))?;
            cfg.set_attr(tcrd, slot, "GTS_CYCLE", Val::Enum("_5"))?;
            cfg.set_attr(tcrd, slot, "LOCK_CYCLE", Val::Enum("NOWAIT"))?;
            cfg.set_attr(tcrd, slot, "DONE_CYCLE", Val::Enum("_4"))?;
            let clk = if opts.startup_jtag { "JTAGCLK" } else { "CCLK" };
            cfg.set_attr(tcrd, slot, "STARTUP_CLOCK", Val::Enum(clk))?;
        }
    }
    let idcode = IDCODES
        .iter()
        .find(|(d, _)| d.eq_ignore_ascii_case(&opts.device))
        .map(|(_, c)| *c)
        .ok_or_else(|| format!("unknown IDCODE for {}", opts.device))?;
    cfg.bs.regs.insert(Reg::Idcode, idcode);
    cfg.bs.regs.insert(Reg::FakeHasSwitch, 1);

    let bs = cfg.bs;
    // Independent check: re-read our own frames and follow every net through the switches.
    verify::check_connectivity(&edev, &graph, &bs, &reqs)?;

    if opts.sim_cycles > 0 {
        let mut ports: Vec<(String, BelCoord, bool)> = Vec::new();
        for io in &packed.ios {
            ports.push((io.port.clone(), io_bel[&io.port].1, io.kind == IoKind::Output));
        }
        for c in &packed.clocks {
            ports.push((c.port.clone(), io_bel[&c.port].1, false));
        }
        let circuit = sim::BitCircuit::extract(&edev, &graph, &bs, &slice_bel, &ports)?;
        let mut seed = opts.seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let stim_table: Vec<Vec<bool>> = (0..opts.sim_cycles)
            .map(|_| {
                (0..circuit.inputs.len())
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        // Mostly-low inputs so that resets/enables do not dominate.
                        seed % 8 == 0
                    })
                    .collect()
            })
            .collect();
        let stim = |c: usize, i: usize| stim_table[c][i];
        let (got, got_ff) = circuit.run_with_state(opts.sim_cycles, &stim);
        // Every flip-flop: (slice, half, netlist Q net).
        let ff_map: Vec<(usize, usize, NetId)> = packed
            .slices
            .iter()
            .enumerate()
            .flat_map(|(i, s)| {
                s.halves
                    .iter()
                    .enumerate()
                    .filter_map(move |(k, h)| h.as_ref()?.ff.as_ref().map(|f| (i, k, f.q)))
            })
            .collect();
        let nets: Vec<u32> = ff_map.iter().map(|x| x.2).collect();
        let (want, want_ff) =
            sim::NetlistSim::new(&nl).run_sampling(&circuit.inputs, opts.sim_cycles, &stim, &nets);
        let mut ff_changes = 0usize;
        for cyc in 0..opts.sim_cycles {
            for (j, &(i, k, q)) in ff_map.iter().enumerate() {
                if got_ff[cyc][i][k] != want_ff[cyc][j] {
                    let name = packed.net_names.get(&q).cloned().unwrap_or_else(|| format!("n{q}"));
                    return Err(format!(
                        "self-check failed at cycle {cyc}: flip-flop `{name}` should be {}, bitstream has {}",
                        want_ff[cyc][j] as u8, got_ff[cyc][i][k] as u8
                    ));
                }
                if cyc > 0 && want_ff[cyc][j] != want_ff[cyc - 1][j] {
                    ff_changes += 1;
                }
            }
        }
        for (cyc, (g, w)) in got.iter().zip(&want).enumerate() {
            if g != w {
                let diff: Vec<String> = w
                    .iter()
                    .filter(|(k, v)| g.get(*k) != Some(v))
                    .map(|(k, v)| format!("{k}: expected {}, bitstream gives {}", *v as u8, !*v as u8))
                    .collect();
                return Err(format!("self-check failed at cycle {cyc}: {}", diff.join(", ")));
            }
        }
        let toggles: usize =
            want.windows(2).map(|w| w[0].iter().filter(|(k, v)| w[1].get(*k) != Some(v)).count()).sum();
        log(format!(
            "self-check: bitstream matches the netlist for {} cycles ({toggles} output and {ff_changes} flip-flop changes compared)",
            opts.sim_cycles
        ));
    }

    let payload = crate::write::encode(&bs);
    let part = format!("{}{}", opts.device.trim_start_matches("xc"), opts.package);
    let (date, time) = now_strings();
    let bit = crate::write::bit_file(
        &payload,
        &format!("{};UserID=0xFFFFFFFF;Version=open-nexys", opts.design_name),
        &part,
        &date,
        &time,
    );
    Ok(Output {
        bit,
        summary: Summary {
            slices: packed.slices.len(),
            luts: summary_luts,
            ffs: summary_ffs,
            ios: packed.ios.len() + packed.clocks.len(),
            nets: reqs.len(),
            wires,
        },
        pins: io_bel.into_iter().map(|(p, (pin, _))| (p, pin)).collect(),
    })
}

/// (YYYY/MM/DD, HH:MM:SS) in UTC, without pulling in a date crate.
fn now_strings() -> (String, String) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (format!("{y:04}/{m:02}/{d:02}"), format!("{:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60))
}
