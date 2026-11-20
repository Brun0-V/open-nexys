//! Device-wide routing graph.
//!
//! Nodes are electrically distinct wires (after following tile-to-tile
//! connections), edges are programmable switches with the configuration bits
//! that enable them. Built from the switchboxes of every tile in the database.

use std::collections::HashMap;

use prjcombine_entity::EntityId;
use prjcombine_interconnect::coord::{TileCoord, WireCoord};
use prjcombine_interconnect::db::{BelInfo, SwitchBoxItem, TileWireCoord};
use prjcombine_types::bitrect::{BitRect as _, PolTileBit, TileBit};
use prjcombine_virtex2::bitstream::{BitPos, BitRect, Bitstream};
use prjcombine_virtex2::expanded::ExpandedDevice;

pub type NodeId = u32;

/// Bits to program for one switch: (position, value).
pub type Config = Vec<(BitPos, bool)>;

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
    pub index: HashMap<WireCoord, NodeId>,
    pub edges: Vec<Edge>,
    pub fanout: Vec<Vec<u32>>,
    pub fanin: Vec<Vec<u32>>,
    /// Switch settings of all edges, packed: `frame_bit_index << 1 | value`.
    pub cfg_bits: Vec<u32>,
    pub frame_len: usize,
    /// For each mux edge: every bit of that mux (so the writer can clear the others).
    pub tiles: Vec<TileCoord>,
}

pub fn tile_bit(rects: &[BitRect], tb: TileBit) -> Option<BitPos> {
    match rects.get(tb.rect.to_idx())? {
        BitRect::Null => None,
        r => Some(r.xlat_pos_fwd((tb.frame, tb.bit))),
    }
}

fn pol(rects: &[BitRect], pb: PolTileBit) -> Option<(BitPos, bool)> {
    Some((tile_bit(rects, pb.bit)?, !pb.inv))
}

impl RoutingGraph {
    pub fn build(edev: &ExpandedDevice) -> Self {
        let egrid = &edev.egrid;
        let db = egrid.db;
        let mut g = RoutingGraph {
            wires: Vec::new(),
            index: HashMap::new(),
            edges: Vec::new(),
            fanout: Vec::new(),
            fanin: Vec::new(),
            cfg_bits: Vec::new(),
            frame_len: edev.frame_len,
            tiles: Vec::new(),
        };
        for (tcrd, tile) in egrid.tiles() {
            let tcls = &db.tile_classes[tile.class];
            let rects: Vec<BitRect> = if tcls.bitrects.is_empty() {
                Vec::new()
            } else {
                edev.tile_bits(tcrd).into_values().collect()
            };
            let tidx = g.tiles.len() as u32;
            g.tiles.push(tcrd);
            for (slot, bel) in &tcls.bels {
                // Global clock buffers: with the select input at its default, BUFGMUX
                // passes I0 to O. Model that as a permanent edge so clocks can be routed.
                if let BelInfo::Bel(b) = bel {
                    if db.bel_slots[slot].name.starts_with("BUFGMUX") {
                        let class = match db.bel_slots[slot].kind {
                            prjcombine_interconnect::db::BelKind::Class(c) => &db.bel_classes[c],
                            _ => continue,
                        };
                        let i0 = b.inputs.iter().find(|(id, _)| class.inputs.key(*id).0 == "I0");
                        let o = b.outputs.iter().find(|(id, _)| class.outputs.key(*id).0 == "O");
                        if let (Some((_, i0)), Some((_, o))) = (i0, o) {
                            for &ow in o.iter() {
                                g.add(egrid, tcrd, tidx, i0.wire(), ow, Vec::new());
                            }
                        }
                    }
                }
                let BelInfo::SwitchBox(sb) = bel else { continue };
                for item in &sb.items {
                    match item {
                        SwitchBoxItem::Mux(m) => {
                            for (src, pat) in &m.src {
                                if src.inv {
                                    continue;
                                }
                                let cfg: Option<Config> = m
                                    .bits
                                    .iter()
                                    .zip(pat.iter())
                                    .map(|(&b, v)| tile_bit(&rects, b).map(|p| (p, v)))
                                    .collect();
                                let Some(cfg) = cfg else { continue };
                                g.add(egrid, tcrd, tidx, src.tw, m.dst, cfg);
                            }
                        }
                        SwitchBoxItem::ProgBuf(b) if !b.src.inv => {
                            if let Some(c) = pol(&rects, b.bit) {
                                g.add(egrid, tcrd, tidx, b.src.tw, b.dst, vec![c]);
                            }
                        }
                        SwitchBoxItem::Pass(p) => {
                            if let Some(c) = pol(&rects, p.bit) {
                                g.add(egrid, tcrd, tidx, p.src, p.dst, vec![c]);
                            }
                        }
                        SwitchBoxItem::BiPass(p) => {
                            if let Some(c) = pol(&rects, p.bit) {
                                g.add(egrid, tcrd, tidx, p.a, p.b, vec![c]);
                                g.add(egrid, tcrd, tidx, p.b, p.a, vec![c]);
                            }
                        }
                        SwitchBoxItem::PermaBuf(b) if !b.src.inv => {
                            g.add(egrid, tcrd, tidx, b.src.tw, b.dst, Vec::new());
                        }
                        SwitchBoxItem::ProgInv(p) => {
                            // Non-inverting setting. For `!`-bits (active-low inverters) that
                            // means writing a 1.
                            if let Some(pos) = tile_bit(&rects, p.bit.bit) {
                                g.add_kind(egrid, tcrd, tidx, p.src, p.dst, vec![(pos, p.bit.inv)], true);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        g
    }

    pub fn node(&mut self, w: WireCoord) -> NodeId {
        if let Some(&n) = self.index.get(&w) {
            return n;
        }
        let n = self.wires.len() as NodeId;
        self.wires.push(w);
        self.index.insert(w, n);
        self.fanout.push(Vec::new());
        self.fanin.push(Vec::new());
        n
    }

    fn add(
        &mut self,
        egrid: &prjcombine_interconnect::grid::ExpandedGrid,
        tcrd: TileCoord,
        tidx: u32,
        src: TileWireCoord,
        dst: TileWireCoord,
        cfg: Config,
    ) {
        self.add_kind(egrid, tcrd, tidx, src, dst, cfg, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn add_kind(
        &mut self,
        egrid: &prjcombine_interconnect::grid::ExpandedGrid,
        tcrd: TileCoord,
        tidx: u32,
        src: TileWireCoord,
        dst: TileWireCoord,
        cfg: Config,
        proginv: bool,
    ) {
        let (Some(s), Some(d)) = (egrid.try_tile_wire(tcrd, src), egrid.try_tile_wire(tcrd, dst)) else {
            return;
        };
        let (Some(s), Some(d)) = (egrid.resolve_wire(s), egrid.resolve_wire(d)) else { return };
        let from = self.node(s);
        let to = self.node(d);
        let cfg_start = self.cfg_bits.len() as u32;
        for (p, v) in &cfg {
            let BitPos::Main(frame, bit) = *p else { return };
            self.cfg_bits.push(((frame * self.frame_len + bit) as u32) << 1 | *v as u32);
        }
        let cfg_len = cfg.len() as u8;
        let e = self.edges.len() as u32;
        self.edges.push(Edge { from, to, cfg_start, cfg_len, tile: tidx, proginv });
        self.fanout[from as usize].push(e);
        self.fanin[to as usize].push(e);
    }

    /// Node for a wire given in tile coordinates (resolving connections).
    pub fn lookup(&self, edev: &ExpandedDevice, w: WireCoord) -> Option<NodeId> {
        let w = edev.egrid.resolve_wire(w)?;
        self.index.get(&w).copied()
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
