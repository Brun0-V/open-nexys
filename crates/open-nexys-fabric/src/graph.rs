//! Device-wide routing graph.
//!
//! Nodes are electrically distinct wires (after following tile-to-tile
//! connections), edges are programmable switches with the configuration bits
//! that enable them. Built from the switchboxes of every tile in the database.

use std::collections::HashMap;
use std::ops::{Index, Range};

use prjcombine_entity::EntityId;
use prjcombine_interconnect::coord::{TileCoord, WireCoord};
use prjcombine_interconnect::db::{BelInfo, BelKind, IntDb, SwitchBoxItem, TileClassId, TileWireCoord};
use prjcombine_interconnect::grid::ExpandedGrid;
use prjcombine_types::bitrect::{BitRect as _, PolTileBit, TileBit};
use prjcombine_virtex2::bitstream::{BitPos, BitRect, Bitstream};
use prjcombine_virtex2::expanded::ExpandedDevice;

pub type NodeId = u32;

#[derive(Debug, Clone)]
pub struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    /// Start of this switch's setting in [`RoutingGraph::cfg_bits`]. A permanent
    /// connection has `cfg_len == 0`. Mux settings list every bit of the mux, so writing
    /// one also clears the others.
    pub cfg_start: u32,
    pub cfg_len: u8,
    pub tile: u32,
    /// Programmable inverter: the setting is its non-inverting state.
    pub proginv: bool,
}

pub struct RoutingGraph {
    pub wires: Vec<WireCoord>,
    index: WireIndex,
    pub edges: Vec<Edge>,
    /// Edges leaving each node, in edge order.
    pub fanout: Adjacency,
    /// Edges entering each node, in edge order.
    pub fanin: Adjacency,
    /// Switch settings of all edges, packed: `frame_bit_index << 1 | value`.
    pub cfg_bits: Vec<u32>,
    pub frame_len: usize,
    /// For each mux edge: every bit of that mux (so the writer can clear the others).
    pub tiles: Vec<TileCoord>,
}

/// The edges at every node, one flat list: `adjacency[node]` is a slice of edge numbers.
#[derive(Default)]
pub struct Adjacency {
    /// Where each node's edges start in `edges`; one more entry than there are nodes.
    start: Vec<u32>,
    edges: Vec<u32>,
}

impl Adjacency {
    /// From the node each edge belongs to, in edge order.
    fn new(nodes: usize, node_of: impl Iterator<Item = NodeId> + Clone) -> Self {
        let mut start = vec![0u32; nodes + 1];
        for n in node_of.clone() {
            start[n as usize + 1] += 1;
        }
        for i in 0..nodes {
            start[i + 1] += start[i];
        }
        let mut edges = vec![0u32; start[nodes] as usize];
        let mut next = start.clone();
        for (e, n) in node_of.enumerate() {
            let at = &mut next[n as usize];
            edges[*at as usize] = e as u32;
            *at += 1;
        }
        Adjacency { start, edges }
    }
}

impl Index<usize> for Adjacency {
    type Output = [u32];
    fn index(&self, node: usize) -> &[u32] {
        &self.edges[self.start[node] as usize..self.start[node + 1] as usize]
    }
}

const NO_NODE: NodeId = NodeId::MAX;

/// Wire -> node, as a table over every wire slot of every cell of the device.
struct WireIndex {
    /// Per die: its first cell in the table, and its height.
    dies: Vec<(usize, usize)>,
    slots: usize,
    nodes: Vec<NodeId>,
}

impl WireIndex {
    fn new(egrid: &ExpandedGrid) -> Self {
        let mut dies = Vec::new();
        let mut cells = 0;
        for die in egrid.die() {
            let (w, h) = (egrid.cols(die).len(), egrid.rows(die).len());
            dies.push((cells, h));
            cells += w * h;
        }
        let slots = egrid.db.wires.ids().map(|s| s.to_idx() + 1).max().unwrap_or(0);
        WireIndex { dies, slots, nodes: vec![NO_NODE; cells * slots] }
    }

    fn slot(&self, w: WireCoord) -> usize {
        let (first, height) = self.dies[w.cell.die.to_idx()];
        (first + w.cell.col.to_idx() * height + w.cell.row.to_idx()) * self.slots + w.slot.to_idx()
    }
}

pub fn tile_bit(rects: &[BitRect], tb: TileBit) -> Option<BitPos> {
    match rects.get(tb.rect.to_idx())? {
        BitRect::Null => None,
        r => Some(r.xlat_pos_fwd((tb.frame, tb.bit))),
    }
}

/// One switch of a tile class; wires and bits are positions in its [`ClassPlan`].
struct Switch {
    src: u32,
    dst: u32,
    bits: Range<u32>,
    proginv: bool,
}

/// The switches of a tile class, in database order. Thousands of tiles share a few dozen
/// classes, and in each of them a wire is an end of many switches: a tile resolves every
/// distinct wire once instead of once per switch.
#[derive(Default)]
struct ClassPlan {
    wires: Vec<TileWireCoord>,
    switches: Vec<Switch>,
    bits: Vec<(TileBit, bool)>,
}

impl ClassPlan {
    fn new(db: &IntDb, class: TileClassId) -> Self {
        let mut plan = ClassPlan::default();
        let mut seen: HashMap<TileWireCoord, u32> = HashMap::new();
        let mut add = |src: TileWireCoord, dst: TileWireCoord, cfg: &[(TileBit, bool)], proginv: bool| {
            let mut wire = |w: TileWireCoord| {
                *seen.entry(w).or_insert_with(|| {
                    plan.wires.push(w);
                    plan.wires.len() as u32 - 1
                })
            };
            let (src, dst) = (wire(src), wire(dst));
            let start = plan.bits.len() as u32;
            plan.bits.extend_from_slice(cfg);
            plan.switches.push(Switch { src, dst, bits: start..plan.bits.len() as u32, proginv });
        };
        let pol = |b: PolTileBit| (b.bit, !b.inv);
        for (slot, bel) in &db.tile_classes[class].bels {
            // Global clock buffers: with the select input at its default, BUFGMUX
            // passes I0 to O. Model that as a permanent edge so clocks can be routed.
            if let BelInfo::Bel(b) = bel {
                if db.bel_slots[slot].name.starts_with("BUFGMUX") {
                    let class = match db.bel_slots[slot].kind {
                        BelKind::Class(c) => &db.bel_classes[c],
                        _ => continue,
                    };
                    let i0 = b.inputs.iter().find(|(id, _)| class.inputs.key(*id).0 == "I0");
                    let o = b.outputs.iter().find(|(id, _)| class.outputs.key(*id).0 == "O");
                    if let (Some((_, i0)), Some((_, o))) = (i0, o) {
                        for &ow in o.iter() {
                            add(i0.wire(), ow, &[], false);
                        }
                    }
                }
            }
            let BelInfo::SwitchBox(sb) = bel else { continue };
            for item in &sb.items {
                match item {
                    SwitchBoxItem::Mux(m) => {
                        for (src, pat) in &m.src {
                            if !src.inv {
                                let cfg: Vec<_> = m.bits.iter().copied().zip(pat.iter()).collect();
                                add(src.tw, m.dst, &cfg, false);
                            }
                        }
                    }
                    SwitchBoxItem::ProgBuf(b) if !b.src.inv => add(b.src.tw, b.dst, &[pol(b.bit)], false),
                    SwitchBoxItem::Pass(p) => add(p.src, p.dst, &[pol(p.bit)], false),
                    SwitchBoxItem::BiPass(p) => {
                        add(p.a, p.b, &[pol(p.bit)], false);
                        add(p.b, p.a, &[pol(p.bit)], false);
                    }
                    SwitchBoxItem::PermaBuf(b) if !b.src.inv => add(b.src.tw, b.dst, &[], false),
                    // Non-inverting setting. For `!`-bits (active-low inverters) that
                    // means writing a 1.
                    SwitchBoxItem::ProgInv(p) => add(p.src, p.dst, &[(p.bit.bit, p.bit.inv)], true),
                    _ => {}
                }
            }
        }
        plan
    }
}

/// A tile's wire while its switches are added. Nodes are numbered in the order switches
/// first use them, so a wire gets its node only then.
#[derive(Clone, Copy)]
enum End {
    Missing,
    Wire(WireCoord),
    Node(NodeId),
}

impl RoutingGraph {
    pub fn build(edev: &ExpandedDevice) -> Self {
        let egrid = &edev.egrid;
        let mut plans: HashMap<TileClassId, ClassPlan> = HashMap::new();
        let (mut n_edges, mut n_bits) = (0, 0);
        for (_, tile) in egrid.tiles() {
            let plan = plans.entry(tile.class).or_insert_with(|| ClassPlan::new(egrid.db, tile.class));
            n_edges += plan.switches.len();
            n_bits += plan.bits.len();
        }
        let mut g = RoutingGraph {
            wires: Vec::new(),
            index: WireIndex::new(egrid),
            edges: Vec::with_capacity(n_edges),
            fanout: Adjacency::default(),
            fanin: Adjacency::default(),
            cfg_bits: Vec::with_capacity(n_bits),
            frame_len: edev.frame_len,
            tiles: Vec::new(),
        };
        let mut ends: Vec<End> = Vec::new();
        for (tcrd, tile) in egrid.tiles() {
            let rects: Vec<BitRect> = if egrid.db.tile_classes[tile.class].bitrects.is_empty() {
                Vec::new()
            } else {
                edev.tile_bits(tcrd).into_values().collect()
            };
            let tidx = g.tiles.len() as u32;
            g.tiles.push(tcrd);
            let plan = &plans[&tile.class];
            ends.clear();
            ends.extend(
                plan.wires.iter().map(|&w| egrid.resolve_tile_wire(tcrd, w).map_or(End::Missing, End::Wire)),
            );
            for sw in &plan.switches {
                g.add(plan, sw, &rects, &mut ends, tidx);
            }
        }
        g.fanout = Adjacency::new(g.wires.len(), g.edges.iter().map(|e| e.from));
        g.fanin = Adjacency::new(g.wires.len(), g.edges.iter().map(|e| e.to));
        g
    }

    /// Add one switch of a tile, unless one of its wires or bits does not exist there.
    fn add(&mut self, plan: &ClassPlan, sw: &Switch, rects: &[BitRect], ends: &mut [End], tile: u32) {
        let (s, d) = (sw.src as usize, sw.dst as usize);
        if matches!(ends[s], End::Missing) || matches!(ends[d], End::Missing) {
            return;
        }
        let cfg_start = self.cfg_bits.len();
        let mut main = true;
        for &(bit, v) in &plan.bits[sw.bits.start as usize..sw.bits.end as usize] {
            match tile_bit(rects, bit) {
                Some(BitPos::Main(frame, bit)) => {
                    self.cfg_bits.push(((frame * self.frame_len + bit) as u32) << 1 | v as u32)
                }
                // Not in the configuration frames: the wires exist, but not the switch.
                Some(_) => main = false,
                None => {
                    self.cfg_bits.truncate(cfg_start);
                    return;
                }
            }
        }
        let from = self.node(&mut ends[s]);
        let to = self.node(&mut ends[d]);
        if !main {
            self.cfg_bits.truncate(cfg_start);
            return;
        }
        let cfg_len = (self.cfg_bits.len() - cfg_start) as u8;
        self.edges.push(Edge { from, to, cfg_start: cfg_start as u32, cfg_len, tile, proginv: sw.proginv });
    }

    fn node(&mut self, end: &mut End) -> NodeId {
        let w = match *end {
            End::Node(n) => return n,
            End::Wire(w) => w,
            End::Missing => unreachable!("checked by the caller"),
        };
        let slot = self.index.slot(w);
        let mut n = self.index.nodes[slot];
        if n == NO_NODE {
            n = self.wires.len() as NodeId;
            self.wires.push(w);
            self.index.nodes[slot] = n;
        }
        *end = End::Node(n);
        n
    }

    /// Node for a wire given in tile coordinates (resolving connections).
    pub fn lookup(&self, edev: &ExpandedDevice, w: WireCoord) -> Option<NodeId> {
        let w = edev.egrid.resolve_wire(w)?;
        Some(self.index.nodes[self.index.slot(w)]).filter(|&n| n != NO_NODE)
    }

    /// Is this edge's switch explicitly configured on in `bs`? Permanent connections and
    /// all-zero (default) settings are not reported.
    pub fn edge_on(&self, bs: &Bitstream, e: u32) -> bool {
        // All-zero patterns are the unconfigured default (e.g. a mux's pull-up input).
        self.config(e).any(|(_, v)| v) && self.config_matches(bs, e)
    }

    /// The (position, value) pairs that turn edge `e` on.
    pub fn config(&self, e: u32) -> impl Iterator<Item = (BitPos, bool)> + '_ {
        let ed = &self.edges[e as usize];
        let fl = self.frame_len;
        self.cfg_bits[ed.cfg_start as usize..ed.cfg_start as usize + ed.cfg_len as usize].iter().map(
            move |&x| {
                let idx = (x >> 1) as usize;
                (BitPos::Main(idx / fl, idx % fl), x & 1 == 1)
            },
        )
    }

    pub fn is_permanent(&self, e: u32) -> bool {
        self.edges[e as usize].cfg_len == 0
    }

    /// Does the bitstream hold exactly this edge's setting (including all-zero ones)?
    pub fn config_matches(&self, bs: &Bitstream, e: u32) -> bool {
        self.config(e).all(|(p, v)| bs.get_bit(p) == v)
    }

    pub fn name(&self, edev: &ExpandedDevice, n: NodeId) -> String {
        self.wires[n as usize].to_string(edev.egrid.db)
    }
}
