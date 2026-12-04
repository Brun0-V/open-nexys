//! The open place-and-route flow: Yosys netlist + pin constraints → `.bit`.
//!
//! ```text
//! netlist ─ pack ─► slices/IOs ─ place (annealing) ─► sites ─ route (PathFinder) ─► wires
//!                                                          └─ bitgen (database) ─► .bit
//! ```
//!
//! Configuration choices (IO standards, slice modes, start-up settings) follow what
//! ISE writes for the same primitives; see `docs/OPEN_FLOW.md`.

pub mod dcm;
pub mod delays;
pub mod gatesim;
pub mod io;
pub mod layout;
pub mod netlist;
pub mod pack;
pub mod place;
pub mod route;
pub mod sim;
pub mod timing;
pub mod verify;

use std::collections::{BTreeMap, HashMap};

use prjcombine_entity::EntityId;
use prjcombine_entity::bundle_map::EntityBundleItemIndex;
use prjcombine_interconnect::coord::{BelCoord, TileCoord, WireCoord};
use prjcombine_interconnect::db::{BelAttribute, BelAttributeType, BelInfo, BelInput, BelKind, BelSlotId};
use prjcombine_virtex2::bitstream::{BitPos, BitRect, Bitstream, Reg};
use prjcombine_virtex2::expanded::ExpandedDevice;

use crate::Fabric;
use crate::graph::{NodeId, RoutingGraph};
use std::collections::HashSet;

use pack::{Av, IoKind, ItemKind, NetId, Sig};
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
    /// IO standard / drive / slew per port, from the UCF (default LVCMOS25, 12 mA, slow).
    pub iostd: HashMap<String, io::IoStd>,
    /// Period of the input clock in ns (UCF `PERIOD`); `None`: the Nexys 2's 50 MHz.
    pub clock_period_ns: Option<f64>,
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
            iostd: HashMap::new(),
            clock_period_ns: None,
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
    pub brams: usize,
    pub mults: usize,
    pub dcms: usize,
    pub bufgs: usize,
    /// Estimated timing (see [`timing`]).
    pub timing: Option<timing::Report>,
}

pub struct Output {
    /// Complete `.bit` file.
    pub bit: Vec<u8>,
    pub summary: Summary,
    /// Per-port pin assignment that was used.
    pub pins: BTreeMap<String, String>,
    /// Placement and routing, for the layout view.
    pub layout: layout::Layout,
}

/// Value for [`Config::set_attr`].
pub enum Val<'a> {
    Bits(u64),
    Bool(bool),
    Enum(&'a str),
    Vec(&'a [bool]),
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
            (BelAttribute::BitVec(bits), Val::Vec(v)) => {
                if v.len() != bits.len() {
                    return Err(format!("{name}: expected {} bits, got {}", bits.len(), v.len()));
                }
                for (pb, &b) in bits.iter().zip(v) {
                    let pos = crate::graph::tile_bit(&rects, pb.bit).ok_or("bit outside tile")?;
                    writes.push((pos, b ^ pb.inv));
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
        let (id, ..) = class
            .inputs
            .iter()
            .find(|(_, n, idx, ..)| pin_matches(n, *idx, pin))
            .ok_or_else(|| format!("no input {pin}"))?;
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

/// Split `ADDRA[3]` into (`ADDRA`, Some(3)).
fn split_pin(pin: &str) -> (&str, Option<usize>) {
    match pin.find('[') {
        Some(i) => (&pin[..i], pin[i + 1..pin.len() - 1].parse().ok()),
        None => (pin, None),
    }
}

fn pin_matches(name: &str, idx: EntityBundleItemIndex, pin: &str) -> bool {
    let (pname, pidx) = split_pin(pin);
    if name != pname {
        return false;
    }
    match (idx, pidx) {
        (EntityBundleItemIndex::Single, None) => true,
        (EntityBundleItemIndex::Array { index, .. }, Some(i)) => index == i,
        // `WEA` on a bel with `WEA[4]`: bit 0.
        (EntityBundleItemIndex::Array { index, .. }, None) => index == 0,
        _ => false,
    }
}

fn input_id(
    edev: &ExpandedDevice,
    bel: BelCoord,
    pin: &str,
) -> Result<prjcombine_interconnect::db::BelInputId, String> {
    let class = bel_class(edev, bel);
    class
        .inputs
        .iter()
        .find(|(_, n, idx, ..)| pin_matches(n, *idx, pin))
        .map(|(id, ..)| id)
        .ok_or_else(|| format!("{} has no input {pin}", edev.egrid.db.bel_slots[bel.slot].name))
}

fn input_wire(edev: &ExpandedDevice, bel: BelCoord, pin: &str) -> Result<WireCoord, String> {
    Ok(edev.egrid.get_bel_input(bel, input_id(edev, bel, pin)?).wire)
}

/// Wires driven by a bel output; empty when this bel instance does not have the pin.
pub(crate) fn output_wires(
    edev: &ExpandedDevice,
    bel: BelCoord,
    pin: &str,
) -> Result<Vec<WireCoord>, String> {
    let class = bel_class(edev, bel);
    let (id, ..) = class
        .outputs
        .iter()
        .find(|(_, n, idx, ..)| pin_matches(n, *idx, pin))
        .ok_or_else(|| format!("no output {pin}"))?;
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

/// DCM DESKEW_ADJUST device data (Project Combine `DCM_DESKEW_ADJUST`).
fn dcm_deskew(device: &str) -> u64 {
    match device {
        "xc3s100e" | "xc3s250e" | "xc3s500e" => 0b0110,
        _ => 0b0111,
    }
}

/// Everything about a placed design that bitgen, the self-check and timing need.
pub struct Placed {
    /// Bel of every item.
    pub bels: Vec<BelCoord>,
    /// Port → (pin name, IOI bel).
    pub io_bel: BTreeMap<String, (String, BelCoord)>,
}

/// Is this bel input invertible inside the bel (`BelInput::Invertible`)?
fn bel_input_invertible(edev: &ExpandedDevice, bel: BelCoord, pin: &str) -> bool {
    let Ok(id) = input_id(edev, bel, pin) else { return false };
    let tcrd = edev.egrid.bel_tile(bel);
    let tcls = &edev.egrid.db.tile_classes[edev.egrid[tcrd].class];
    matches!(tcls.bels.get(bel.slot), Some(BelInfo::Bel(b)) if matches!(b.inputs.get(id), Some(BelInput::Invertible(..))))
}

/// Tie a bel input to a constant: select the interconnect mux's pull-up (1) and, for 0,
/// invert it in the bel or in the interconnect's optional inverter.
fn tie_input(
    cfg: &mut Config,
    graph: &RoutingGraph,
    bel: BelCoord,
    pin: &str,
    val: bool,
) -> Result<(), String> {
    let edev = cfg.edev;
    let w = input_wire(edev, bel, pin)?;
    let Some(mut cur) = graph.lookup(edev, w) else {
        return Err(format!(
            "{pin} of {} is not connected to routing",
            edev.egrid.db.bel_slots[bel.slot].name
        ));
    };
    let mut need_inv = !val;
    let tcrd = edev.egrid.bel_tile(bel);
    if bel_input_invertible(edev, bel, pin) {
        cfg.set_input_inverted(tcrd, bel.slot, pin, need_inv)?;
        need_inv = false;
    }
    // Optional inverter in the interconnect (CLK/SR/CE-style inputs).
    if let [e] = graph.fanin[cur as usize].as_slice() {
        if graph.edges[*e as usize].proginv {
            for (p, v) in graph.config(*e) {
                cfg.set_bit(p, v ^ need_inv);
            }
            need_inv = false;
            cur = graph.edges[*e as usize].from;
        }
    }
    if need_inv {
        return Err(format!(
            "internal: {pin} of {} cannot be tied to 0 here",
            edev.egrid.db.bel_slots[bel.slot].name
        ));
    }
    let pull = graph.fanin[cur as usize]
        .iter()
        .copied()
        .find(|&e| graph.name(edev, graph.edges[e as usize].from).ends_with("PULLUP"));
    match pull {
        Some(e) => {
            for (p, v) in graph.config(e) {
                cfg.set_bit(p, v);
            }
            Ok(())
        }
        None => Err(format!("{pin}: no pull-up to tie it to a constant")),
    }
}

/// UCF-style wildcard match (`*`, `?`), case-insensitive.
fn glob_match(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.to_ascii_lowercase().chars().collect();
    let n: Vec<char> = name.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ni, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// A per-port setting from the UCF: an exact name wins over wildcard patterns.
fn port_setting<'a, T>(map: &'a HashMap<String, T>, port: &str) -> Option<&'a T> {
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(port))
        .or_else(|| {
            map.iter()
                .filter(|(k, _)| k.contains(['*', '?']) && glob_match(k, port))
                .max_by_key(|(k, _)| k.len())
        })
        .map(|(_, v)| v)
}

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
    let slices = packed.count(|i| i.is_slice());
    let summary_luts: usize = packed.items.iter().map(|i| i.luts as usize).sum();
    let summary_ffs: usize = packed.items.iter().map(|i| i.ffs.len()).sum();
    let n_bram = packed.count(|i| i.kind == ItemKind::Bram);
    let n_mult = packed.count(|i| i.kind == ItemKind::Mult);
    let n_dcm = packed.count(|i| i.kind == ItemKind::Dcm);
    let n_bufg = packed.count(|i| i.kind == ItemKind::Bufg);
    let mut extra = String::new();
    for (n, what) in
        [(n_bram, "block RAM"), (n_mult, "multiplier"), (n_dcm, "DCM"), (n_bufg, "global clock buffer")]
    {
        if n > 0 {
            extra.push_str(&format!(", {n} {what}{}", if n > 1 { "s" } else { "" }));
        }
    }
    log(format!(
        "packed: {slices} slices ({summary_luts} LUTs, {summary_ffs} flip-flops), {} IOs{extra}",
        packed.ios.len(),
    ));

    let (dev, chip) = fabric.device(&opts.device).map_err(|e| e.to_string())?;
    let edev = chip.expand_grid(&fabric.db.int);
    let db = edev.egrid.db;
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
            .find(|p| db.bel_slots[p.bel.slot].name.starts_with("IOI"))
            .ok_or_else(|| format!("pin {pin} (port `{port}`) is not a user IO"))?;
        Ok((pin, pad.bel))
    };
    let mut io_bel: BTreeMap<String, (String, BelCoord)> = BTreeMap::new();
    for io in &packed.ios {
        io_bel.insert(io.port.clone(), pin_of(&io.port)?);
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

    // --- sites ---------------------------------------------------------------------------
    let slice_slots: Vec<BelSlotId> =
        (0..4).map(|i| slot_by_name(&edev, &format!("SLICE[{i}]"))).collect::<Result<_, _>>()?;
    let bram_slot = slot_by_name(&edev, "BRAM")?;
    let mult_slot = slot_by_name(&edev, "MULT")?;
    let mut sites: Vec<place::Site> = Vec::new();
    let mut site_bel: Vec<BelCoord> = Vec::new();
    for (tcrd, tile) in edev.egrid.tiles() {
        let name = db.tile_classes[tile.class].name.as_str();
        let (x, y) = (tcrd.cell.col.to_idx() as i32, tcrd.cell.row.to_idx() as i32);
        if name == "CLB" {
            for (i, &s) in slice_slots.iter().enumerate() {
                sites.push(place::Site { x, y, slot: i as u8, m: i % 2 == 0 });
                site_bel.push(BelCoord { cell: tcrd.cell, slot: s });
            }
        } else if name.starts_with("BRAM") {
            sites.push(place::Site { x, y, slot: 4, m: false });
            site_bel.push(BelCoord { cell: tcrd.cell, slot: bram_slot });
            sites.push(place::Site { x, y, slot: 5, m: false });
            site_bel.push(BelCoord { cell: tcrd.cell, slot: mult_slot });
        }
    }

    // --- placement -----------------------------------------------------------------------
    // Clock nets (driven by global buffers / DCMs) do not count for wirelength.
    let mut global: HashSet<NetId> = HashSet::new();
    for it in &packed.items {
        if matches!(it.kind, ItemKind::Bufg | ItemKind::Dcm) {
            global.extend(it.outputs.iter().filter(|(p, _)| p != "LOCKED").map(|(_, n)| *n));
        }
    }
    let prob = place::Problem {
        sites,
        units: &packed.units,
        needs_m: packed.items.iter().map(|i| i.kind == ItemKind::Slice(true)).collect(),
        nets: place::nets_of(&packed, &io_pos, &global),
    };
    let placement = place::anneal(&prob, packed.items.len(), opts.seed)?;
    let mut bels: Vec<Option<BelCoord>> =
        placement.iter().map(|&s| (s != usize::MAX).then(|| site_bel[s])).collect();
    log(format!(
        "placed {} slices{}",
        slices,
        if n_bram + n_mult > 0 { " and block RAMs / multipliers" } else { "" }
    ));

    // --- routing graph -------------------------------------------------------------------
    let t = std::time::Instant::now();
    let graph = RoutingGraph::build(&edev);
    log(format!(
        "routing graph: {} wires, {} switches ({:.1}s)",
        graph.wires.len(),
        graph.edges.len(),
        t.elapsed().as_secs_f64()
    ));
    let node = |w: WireCoord| -> Result<NodeId, String> {
        graph.lookup(&edev, w).ok_or_else(|| format!("wire {} is not routable", w.to_string(db)))
    };

    // Driver wires of every net, for DCM / clock buffer site selection.
    let io_of_net =
        |n: NetId| packed.ios.iter().find(|io| io.kind == IoKind::Input && io.net == Some(Sig::Net(n)));

    // --- DCMs: the site closest to the pad of their input clock ------------------------
    let dcm_slot = slot_by_name(&edev, "DCM").ok();
    let mut dcm_sites: Vec<(BelCoord, String)> = Vec::new();
    if let Some(ds) = dcm_slot {
        for (tcrd, tile) in edev.egrid.tiles() {
            let tcls = &db.tile_classes[tile.class];
            if tcls.name.starts_with("DCM") && matches!(tcls.bels.get(ds), Some(BelInfo::Bel(_))) {
                dcm_sites.push((BelCoord { cell: tcrd.cell, slot: ds }, tcls.name.clone()));
            }
        }
    }
    let mut used_dcm: HashSet<BelCoord> = HashSet::new();
    for (i, it) in packed.items.iter().enumerate() {
        if it.kind != ItemKind::Dcm {
            continue;
        }
        let clkin = it.input_sig("CLKIN").and_then(Sig::net);
        let near = clkin.and_then(io_of_net).map(|io| io_pos[&io.port]).unwrap_or((0, 0));
        let best = dcm_sites
            .iter()
            .filter(|(b, _)| !used_dcm.contains(b))
            .min_by_key(|(b, _)| {
                let (x, y) = (b.cell.col.to_idx() as i32, b.cell.row.to_idx() as i32);
                (x - near.0).abs() + (y - near.1).abs()
            })
            .ok_or("the design uses more DCMs than the device has")?;
        used_dcm.insert(best.0);
        bels[i] = Some(best.0);
    }

    // --- global clock buffers: a BUFGMUX whose input its driver can reach ---------------
    let mut bufgmux: Vec<BelCoord> = Vec::new();
    for (tcrd, tile) in edev.egrid.tiles() {
        let tcls = &db.tile_classes[tile.class];
        for (slot, b) in &tcls.bels {
            if db.bel_slots[slot].name.starts_with("BUFGMUX") && matches!(b, BelInfo::Bel(_)) {
                bufgmux.push(BelCoord { cell: tcrd.cell, slot });
            }
        }
    }
    let mut used_bufg: HashSet<BelCoord> = HashSet::new();
    // Driver wires of a net (bel outputs of already-placed items, or clock pads).
    let driver_nodes = |n: NetId, bels: &[Option<BelCoord>]| -> Vec<NodeId> {
        let mut out = Vec::new();
        for io in &packed.ios {
            if io.kind == IoKind::Input && io.net == Some(Sig::Net(n)) {
                let bel = io_bel[&io.port].1;
                for p in ["CLKPAD", "I"] {
                    out.extend(
                        output_wires(&edev, bel, p)
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|w| graph.lookup(&edev, w)),
                    );
                }
            }
        }
        for (j, it) in packed.items.iter().enumerate() {
            if let Some(bel) = bels[j] {
                for (p, net) in &it.outputs {
                    if *net == n {
                        out.extend(
                            output_wires(&edev, bel, p)
                                .unwrap_or_default()
                                .into_iter()
                                .filter_map(|w| graph.lookup(&edev, w)),
                        );
                    }
                }
            }
        }
        out
    };
    let i0_of = |b: BelCoord| -> Option<NodeId> {
        input_wire(&edev, b, "I0").ok().and_then(|w| graph.lookup(&edev, w))
    };
    for (i, it) in packed.items.iter().enumerate() {
        if it.kind != ItemKind::Bufg {
            continue;
        }
        let src = match it.input_sig("I0") {
            Some(Sig::Net(n)) => driver_nodes(n, &bels),
            _ => return Err(format!("clock buffer {} has no input", it.name)),
        };
        if src.is_empty() {
            return Err(format!(
                "clock buffer {} is not fed by a clock pin or a DCM; only those clock sources are supported",
                it.name
            ));
        }
        // Breadth-first search (a few switches deep) for a free BUFGMUX input.
        let targets: HashMap<NodeId, BelCoord> = bufgmux
            .iter()
            .filter(|b| !used_bufg.contains(b))
            .filter_map(|&b| i0_of(b).map(|n| (n, b)))
            .collect();
        let mut seen: HashSet<NodeId> = src.iter().copied().collect();
        let mut frontier = src.clone();
        let mut found = None;
        'bfs: for _ in 0..4 {
            let mut next = Vec::new();
            for v in frontier {
                if let Some(&b) = targets.get(&v) {
                    found = Some(b);
                    break 'bfs;
                }
                for &e in &graph.fanout[v as usize] {
                    let w = graph.edges[e as usize].to;
                    if seen.insert(w) {
                        next.push(w);
                    }
                }
            }
            frontier = next;
        }
        let b = found.ok_or_else(|| {
            format!(
                "clock buffer {}: no free global buffer can be reached from its source (a clock must come from a global clock pin such as B8, or from a DCM)",
                it.name
            )
        })?;
        used_bufg.insert(b);
        bels[i] = Some(b);
    }
    let bels: Vec<BelCoord> = bels
        .into_iter()
        .enumerate()
        .map(|(i, b)| b.ok_or_else(|| format!("internal: {} was not placed", packed.items[i].name)))
        .collect::<Result<_, _>>()?;

    // --- routing -------------------------------------------------------------------------
    let mut sources: HashMap<NetId, Vec<NodeId>> = HashMap::new();
    let mut add_src = |n: NetId, ws: Vec<WireCoord>, what: &str| -> Result<(), String> {
        let nodes: Vec<NodeId> = ws.into_iter().filter_map(|w| graph.lookup(&edev, w)).collect();
        if nodes.is_empty() {
            return Err(format!("{what}: output not connected to routing"));
        }
        sources.entry(n).or_default().extend(nodes);
        Ok(())
    };
    let mut sink_list: Vec<(NetId, NodeId)> = Vec::new();
    // Constant inputs, tied off after routing: (bel, pin, value).
    let mut ties: Vec<(BelCoord, String, bool)> = Vec::new();

    for (i, it) in packed.items.iter().enumerate() {
        let bel = bels[i];
        for (pin, s) in &it.inputs {
            match s {
                Sig::Net(n) => sink_list.push((*n, node(input_wire(&edev, bel, pin)?)?)),
                Sig::Const(v) => ties.push((bel, pin.clone(), *v)),
            }
        }
        for (pin, n) in &it.outputs {
            add_src(*n, output_wires(&edev, bel, pin)?, &format!("{}.{pin}", it.name))?;
        }
    }
    for io in &packed.ios {
        let (pin, bel) = &io_bel[&io.port];
        match io.kind {
            IoKind::Input => {
                let n = io.net.and_then(Sig::net).unwrap();
                add_src(n, output_wires(&edev, *bel, "I")?, &io.port)?;
                if io.clock_pad {
                    let pads: Vec<WireCoord> = output_wires(&edev, *bel, "CLKPAD")
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|&w| graph.lookup(&edev, w).is_some())
                        .collect();
                    if pads.is_empty() {
                        return Err(format!(
                            "clock `{}` is on pin {pin}, which is not a global clock pin (use B8 for the Nexys 2 oscillator)",
                            io.port
                        ));
                    }
                    add_src(n, pads, &io.port)?;
                }
            }
            IoKind::Output | IoKind::Tristate | IoKind::Bidir => {
                match io.net {
                    Some(Sig::Net(n)) => sink_list.push((n, node(input_wire(&edev, *bel, "O1")?)?)),
                    _ => return Err(format!("internal: output `{}` has no driver", io.port)),
                }
                match io.t {
                    Some(Sig::Net(n)) => sink_list.push((n, node(input_wire(&edev, *bel, "T1")?)?)),
                    // Driver on: T1 = 0 (the pull-up, inverted). Constant 1: always off.
                    Some(Sig::Const(v)) => ties.push((*bel, "T1".into(), v)),
                    None => ties.push((*bel, "T1".into(), false)),
                }
                if io.kind == IoKind::Bidir {
                    if let Some(n) = io.input {
                        add_src(n, output_wires(&edev, *bel, "I")?, &io.port)?;
                    }
                }
            }
        }
    }
    let mut sinks: HashMap<NetId, Vec<NodeId>> = HashMap::new();
    for (n, s) in sink_list {
        sinks.entry(n).or_default().push(s);
    }
    let mut reqs: Vec<NetReq> = Vec::new();
    let mut req_nets: Vec<NetId> = Vec::new();
    let mut net_ids: Vec<&NetId> = sinks.keys().collect();
    net_ids.sort();
    for net in net_ids {
        let ss = &sinks[net];
        let src = sources.get(net).ok_or_else(|| {
            format!(
                "net `{}` has loads but no driver",
                packed.net_names.get(net).cloned().unwrap_or(net.to_string())
            )
        })?;
        let name = packed.net_names.get(net).cloned().unwrap_or_else(|| format!("n{net}"));
        let mut src = src.clone();
        src.sort_unstable();
        src.dedup();
        reqs.push(NetReq { name, sources: src, sinks: ss.clone() });
        req_nets.push(*net);
    }
    // Tied inputs (and the wire before an optional inverter) must not carry other nets.
    let mut blocked: HashSet<NodeId> = HashSet::new();
    for (bel, pin, _) in &ties {
        if let Some(n) = input_wire(&edev, *bel, pin).ok().and_then(|w| graph.lookup(&edev, w)) {
            blocked.insert(n);
            if let [e] = graph.fanin[n as usize].as_slice() {
                if graph.edges[*e as usize].proginv {
                    blocked.insert(graph.edges[*e as usize].from);
                }
            }
        }
    }
    let sol = route::route_avoiding(&graph, &reqs, &blocked, log)?;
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
    let wdel = 0b100u64;
    let ddel = 0b00u64;
    let mut vreg_tiles: HashSet<BelCoord> = HashSet::new();
    for (i, it) in packed.items.iter().enumerate() {
        let bel = bels[i];
        let tcrd = tile_of(bel);
        match it.kind {
            ItemKind::Slice(_) => {
                let sname = &db.bel_slots[bel.slot].name;
                let slicem = sname.ends_with("[0]") || sname.ends_with("[2]");
                if slicem {
                    // Plain logic: LUT RAM off (as ISE writes for every used SLICEM).
                    for a in ["F_RAM_ENABLE", "G_RAM_ENABLE"] {
                        if !it.attrs.iter().any(|(n, _)| n == a) {
                            cfg.set_attr(tcrd, bel.slot, a, Val::Bool(false))?;
                        }
                    }
                }
            }
            ItemKind::Bram => {
                for (a, v) in [("WDEL_A", wdel), ("WDEL_B", wdel), ("DDEL_A", ddel), ("DDEL_B", ddel)] {
                    cfg.set_attr(tcrd, bel.slot, a, Val::Bits(v))?;
                }
            }
            ItemKind::Dcm => {
                cfg.set_attr(tcrd, bel.slot, "DESKEW_ADJUST", Val::Bits(dcm_deskew(&opts.device)))?;
                // The clock input comes straight from a pad (not through a global buffer).
                if let Some(Sig::Net(n)) = it.input_sig("CLKIN") {
                    if io_of_net(n).is_some() {
                        cfg.set_attr(tcrd, bel.slot, "CLKIN_IOB", Val::Bool(true))?;
                    }
                }
                // The voltage regulator of a DCM pair lives in one of the two tiles.
                let tname = db.tile_classes[edev.egrid[tcrd].class].name.as_str();
                let (dx, dy) = match tname {
                    "DCM_S3E_SW" | "DCM_S3E_NW" => (1, 0),
                    "DCM_S3E_WS" => (0, 1),
                    "DCM_S3E_EN" => (0, -1),
                    _ => (0, 0),
                };
                let owner = if (dx, dy) == (0, 0) {
                    Some(bel)
                } else {
                    edev.egrid.cell_delta(bel.cell, dx, dy).map(|c| BelCoord { cell: c, slot: bel.slot })
                };
                match owner {
                    Some(o) if edev.egrid.has_bel(o) => {
                        vreg_tiles.insert(o);
                    }
                    _ => return Err(format!("internal: no voltage regulator tile for the DCM in {tname}")),
                }
            }
            ItemKind::Mult | ItemKind::Bufg => {}
        }
        for (a, v) in &it.attrs {
            let val = match v {
                Av::Bits(b) => Val::Bits(*b),
                Av::Bool(b) => Val::Bool(*b),
                Av::Enum(e) => Val::Enum(e),
                Av::Vec(bits) => Val::Vec(bits),
            };
            // SLICE2 has no SLICEWE1USED bit: SLICE0's controls both.
            if a == "SLICEWE1USED" && !cfg.has_attr(tcrd, bel.slot, a) {
                continue;
            }
            cfg.set_attr(tcrd, bel.slot, a, val).map_err(|e| format!("{}: {e}", it.name))?;
        }
    }
    for o in vreg_tiles {
        let tcrd = tile_of(o);
        for (a, v) in dcm::vreg_attrs() {
            if let Av::Vec(bits) = &v {
                cfg.set_attr(tcrd, o.slot, &a, Val::Vec(bits))?;
            }
        }
    }
    for (bel, pin, v) in &ties {
        tie_input(&mut cfg, &graph, *bel, pin, *v)?;
    }

    // IOs.
    let iob_slot_of = |pad: BelCoord| -> Result<(TileCoord, BelSlotId), String> {
        for (tcrd, tile) in edev.egrid.tiles() {
            let tcls = &db.tile_classes[tile.class];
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
        Err(format!("no IOB for pad {}", pad.to_string(db)))
    };
    let std_of = |port: &str| -> io::IoStd { port_setting(&opts.iostd, port).cloned().unwrap_or_default() };
    let pull_of = |port: &str| -> Result<String, String> {
        let pull =
            port_setting(&opts.pulls, port).map(|v| v.to_ascii_uppercase()).unwrap_or_else(|| "NONE".into());
        if !matches!(pull.as_str(), "NONE" | "PULLUP" | "PULLDOWN" | "KEEPER") {
            return Err(format!("port `{port}`: unknown pull setting {pull}"));
        }
        Ok(pull)
    };
    let mut ios_sorted: Vec<&pack::Io> = packed.ios.iter().collect();
    // Outputs first, then inputs sorted by port (the order the previous flow wrote them).
    ios_sorted.sort_by_key(|io| {
        (io.kind == IoKind::Input, if io.kind == IoKind::Input { io.port.clone() } else { String::new() })
    });
    for io in &packed.ios {
        if io.kind != IoKind::Input {
            continue;
        }
        let (itile, islot) = iob_slot_of(io_bel[&io.port].1)?;
        cfg.set_attr(itile, islot, "PULL", Val::Enum("NONE"))?;
    }
    for io in ios_sorted {
        let (pin, bel) = &io_bel[&io.port];
        let (itile, islot) = iob_slot_of(*bel)?;
        let std = std_of(&io.port);
        let stdinfo = io::standard(&std.standard).map_err(|e| format!("port `{}`: {e}", io.port))?;
        if io.kind != IoKind::Input {
            cfg.set_attr(itile, islot, "PULL", Val::Enum("NONE"))?;
            if !cfg.has_attr(itile, islot, "OUTPUT_ENABLE") {
                return Err(format!(
                    "port `{}` is an output but {pin} is an input-only pin on the {}",
                    io.port,
                    opts.device.to_ascii_uppercase()
                ));
            }
            let (pd, nd, slew) = io::output_bits(&std).map_err(|e| format!("port `{}`: {e}", io.port))?;
            cfg.set_attr(itile, islot, "OUTPUT_ENABLE", Val::Bits(0b11))?;
            cfg.set_attr(itile, islot, "S3E_PDRIVE", Val::Bits(pd))?;
            cfg.set_attr(itile, islot, "S3E_NDRIVE", Val::Bits(nd))?;
            if slew != 0 {
                cfg.set_attr(itile, islot, "S3E_SLEW", Val::Bits(slew))?;
            }
            let otile = tile_of(*bel);
            cfg.set_attr(otile, bel.slot, "MUX_O", Val::Enum("O1"))?;
            cfg.set_attr(otile, bel.slot, "MUX_T", Val::Enum("T1"))?;
        }
        if matches!(io.kind, IoKind::Input | IoKind::Tristate | IoKind::Bidir) {
            let pull = pull_of(&io.port)?;
            cfg.set_attr(itile, islot, "PULL", Val::Enum(&pull))?;
        }
        if matches!(io.kind, IoKind::Input | IoKind::Bidir) {
            cfg.set_attr(itile, islot, "IBUF_MODE", Val::Enum(io::ibuf_mode(stdinfo)))?;
            // Input-only IOBs have an explicit enable; bidirectional ones get drive strength 0.
            if cfg.has_attr(itile, islot, "IBUF_ENABLE") {
                cfg.set_attr(itile, islot, "IBUF_ENABLE", Val::Bool(true))?;
            }
            if io.kind == IoKind::Input {
                for drive in ["S3E_PDRIVE", "S3E_NDRIVE"] {
                    if cfg.has_attr(itile, islot, drive) {
                        cfg.set_attr(itile, islot, drive, Val::Bits(0))?;
                    }
                }
            }
        }
    }

    // Device-wide settings (bank bias, start-up sequence), as BitGen writes them.
    for (tcrd, tile) in edev.egrid.tiles() {
        let tcls = &db.tile_classes[tile.class];
        let name = tcls.name.as_str();
        if name.starts_with("CNR_") {
            for (slot, _) in &tcls.bels {
                if db.bel_slots[slot].name.starts_with("BANK") {
                    cfg.set_attr(tcrd, slot, "S3E_LVDSBIAS", Val::Bits(0x00a014))?;
                }
                if name.starts_with("CNR_SW") && db.bel_slots[slot].name == "MISC_SW" {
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
            // Wait for DCMs that ask for it (STARTUP_WAIT) before finishing start-up.
            let wait = packed
                .items
                .iter()
                .any(|i| i.attrs.iter().any(|(a, v)| a == "STARTUP_WAIT" && *v == Av::Bool(true)));
            cfg.set_attr(tcrd, slot, "LOCK_CYCLE", Val::Enum(if wait { "_3" } else { "NOWAIT" }))?;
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

    // Gate-level model of the bitstream, for the self-check and timing.
    let mut inputs: Vec<(String, BelCoord)> = Vec::new();
    let mut outputs: Vec<(String, BelCoord)> = Vec::new();
    for io in &packed.ios {
        let bel = io_bel[&io.port].1;
        match io.kind {
            IoKind::Input => inputs.push((io.port.clone(), bel)),
            IoKind::Bidir => {
                inputs.push((io.port.clone(), bel));
                outputs.push((io.port.clone(), bel));
            }
            _ => outputs.push((io.port.clone(), bel)),
        }
    }
    let probes: Vec<(BelCoord, u8)> = packed
        .items
        .iter()
        .enumerate()
        .flat_map(|(i, it)| {
            let b = bels[i];
            it.ffs.iter().map(move |(k, _)| (b, *k))
        })
        .collect();
    let circuit = gatesim::Circuit::extract_full(&edev, &graph, &bs, &inputs, &outputs, &probes);
    let circuit = match circuit {
        Ok(c) => Some(c),
        // Without the self-check the model is only needed for the timing estimate.
        Err(e) if opts.sim_cycles == 0 => {
            log(format!("note: no timing estimate ({e})"));
            None
        }
        Err(e) => return Err(e),
    };

    // Required period: the fastest clock, from the input clock and the DCM outputs.
    let input_period = opts.clock_period_ns.unwrap_or(20.0);
    let mut required = input_period;
    for it in packed.items.iter().filter(|i| i.kind == ItemKind::Dcm) {
        let attr = |n: &str| it.attrs.iter().find(|(a, _)| a == n).map(|(_, v)| v.clone());
        let bits = |n: &str| match attr(n) {
            Some(Av::Bits(b)) => b as f64,
            _ => 0.0,
        };
        let mut p_in = input_period;
        if attr("CLKIN_DIVIDE_BY_2") == Some(Av::Bool(true)) {
            p_in *= 2.0;
        }
        for (pin, _) in &it.outputs {
            let p = match pin.as_str() {
                "CLKFX" | "CLKFX180" => {
                    p_in * (bits("S3E_CLKFX_DIVIDE") + 1.0) / (bits("S3E_CLKFX_MULTIPLY") + 1.0)
                }
                "CLK2X" | "CLK2X180" => p_in / 2.0,
                _ => p_in,
            };
            required = required.min(p);
        }
    }
    let timing = circuit.as_ref().and_then(|c| timing::analyze(&edev, &graph, &bs, c)).map(|mut t| {
        t.required_ns = required;
        t
    });
    if let Some(t) = &timing {
        log(t.summary_line());
    }

    if let (true, Some(c)) = (opts.sim_cycles > 0, &circuit) {
        self_check(&nl, &packed, c, opts, log)?;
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
    let mut layout = layout::build(layout::Inputs {
        device: &opts.device,
        edev: &edev,
        graph: &graph,
        packed: &packed,
        bels: &bels,
        io_bel: &io_bel,
        reqs: &reqs,
        sol: &sol,
        slice_slot: &|b: BelCoord| slice_slots.iter().position(|&s| s == b.slot).map(|i| i as u8),
    });
    layout.critical_path = timing.as_ref().map(|t| t.path.clone());
    Ok(Output {
        layout,
        bit,
        summary: Summary {
            slices,
            luts: summary_luts,
            ffs: summary_ffs,
            ios: packed.ios.len(),
            nets: reqs.len(),
            wires,
            brams: n_bram,
            mults: n_mult,
            dcms: n_dcm,
            bufgs: n_bufg,
            timing,
        },
        pins: io_bel.into_iter().map(|(p, (pin, _))| (p, pin)).collect(),
    })
}

/// Simulate the circuit rebuilt from the bitstream next to the netlist, with random
/// inputs, comparing every output and every flip-flop each cycle.
fn self_check(
    nl: &netlist::Netlist,
    packed: &pack::Packed,
    circuit: &gatesim::Circuit,
    opts: &Options,
    log: &mut dyn FnMut(String),
) -> Result<(), String> {
    let cycles = opts.sim_cycles;
    let mut seed = opts.seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let stim_table: Vec<Vec<bool>> = (0..cycles)
        .map(|_| {
            (0..circuit.inputs.len())
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    // Mostly-low inputs so that resets/enables do not dominate.
                    seed.is_multiple_of(8)
                })
                .collect()
        })
        .collect();
    let ff_nets: Vec<NetId> = packed.items.iter().flat_map(|it| it.ffs.iter().map(|(_, q)| *q)).collect();
    let mut sim = sim::NetlistSim::new(nl)?;
    let want = sim.run(&circuit.inputs, &circuit.output_names(), &ff_nets, cycles, &stim_table);
    let mut got: Vec<(Vec<gatesim::Out3>, Vec<bool>)> = Vec::with_capacity(cycles);
    circuit.run_full(cycles, &mut |c, ins| ins.copy_from_slice(&stim_table[c]), &mut |_, outs, ffs| {
        got.push((outs.to_vec(), ffs.to_vec()));
    });
    let names = circuit.output_names();
    let mut toggles = 0usize;
    let mut ff_changes = 0usize;
    for cyc in 0..cycles {
        let (gout, gff) = &got[cyc];
        let (wout, wff) = &want[cyc];
        for (j, q) in ff_nets.iter().enumerate() {
            if gff[j] != wff[j] {
                let name = packed.net_names.get(q).cloned().unwrap_or_else(|| format!("n{q}"));
                return Err(format!(
                    "self-check failed at cycle {cyc}: flip-flop `{name}` should be {}, bitstream has {}",
                    wff[j] as u8, gff[j] as u8
                ));
            }
            if cyc > 0 && want[cyc - 1].1[j] != wff[j] {
                ff_changes += 1;
            }
        }
        for (j, name) in names.iter().enumerate() {
            if gout[j] != wout[j] {
                return Err(format!(
                    "self-check failed at cycle {cyc}: output `{name}` should be {}, bitstream gives {}",
                    wout[j], gout[j]
                ));
            }
            if cyc > 0 && want[cyc - 1].0[j] != wout[j] {
                toggles += 1;
            }
        }
    }
    log(format!(
        "self-check: bitstream matches the netlist for {cycles} cycles ({toggles} output and {ff_changes} flip-flop changes compared)"
    ));
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::glob_match;

    #[test]
    fn globs() {
        assert!(glob_match("led<*>", "led<3>"));
        assert!(glob_match("LED*", "led<3>"));
        assert!(glob_match("sw<?>", "sw<7>"));
        assert!(!glob_match("sw<?>", "sw<10>"));
        assert!(!glob_match("led<*>", "seg<1>"));
    }
}
