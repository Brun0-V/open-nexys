//! Where everything ended up: the chip grid, the placed cells and the routed nets, for
//! the GUI's layout view. Written next to the bitstream as `<top>.layout.json`.
//!
//! Coordinates are interconnect cells (column, row), row 0 at the bottom of the die.

use std::collections::{BTreeSet, HashMap};

use prjcombine_entity::EntityId;
use prjcombine_interconnect::coord::{BelCoord, CellCoord};
use prjcombine_virtex2::expanded::ExpandedDevice;
use serde::{Deserialize, Serialize};

use super::pack::{ItemKind, Packed};
use super::route::{NetReq, Solution};
use crate::graph::RoutingGraph;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteKind {
    Clb,
    Bram,
    Mult,
    Dcm,
    Io,
    Bufg,
}

/// A site of the chip (drawn as the background grid).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tile {
    pub x: i32,
    pub y: i32,
    /// Rows covered (block RAMs span 4).
    pub h: i32,
    pub kind: SiteKind,
}

/// A used site: a slice, block RAM, multiplier, DCM, global buffer or IO pin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cell {
    /// Netlist name (for IOs: the port name).
    pub name: String,
    pub kind: SiteKind,
    pub x: i32,
    pub y: i32,
    /// Slice number in the CLB (0..=3), else 0.
    pub slot: u8,
    /// Package pin, for IOs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

/// A routed net as tile-to-tile segments `[x0, y0, x1, y1]` between the switches it uses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Net {
    pub name: String,
    pub segments: Vec<[i32; 4]>,
    /// Number of programmable switches the route uses.
    pub switches: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Layout {
    pub device: String,
    pub cols: i32,
    pub rows: i32,
    pub tiles: Vec<Tile>,
    pub cells: Vec<Cell>,
    pub nets: Vec<Net>,
    /// Where the slowest path starts and ends, when timing was estimated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub critical_path: Option<String>,
}

fn xy(c: CellCoord) -> (i32, i32) {
    (c.col.to_idx() as i32, c.row.to_idx() as i32)
}

pub(crate) struct Inputs<'a> {
    pub device: &'a str,
    pub edev: &'a ExpandedDevice<'a>,
    pub graph: &'a RoutingGraph,
    pub packed: &'a Packed,
    pub bels: &'a [BelCoord],
    /// Port → (pin name, IOI bel).
    pub io_bel: &'a std::collections::BTreeMap<String, (String, BelCoord)>,
    pub reqs: &'a [NetReq],
    pub sol: &'a Solution,
    /// Bel slot → slice number, for slices.
    pub slice_slot: &'a dyn Fn(BelCoord) -> Option<u8>,
}

pub(crate) fn build(inp: Inputs) -> Layout {
    let egrid = &inp.edev.egrid;
    let db = egrid.db;
    let (mut cols, mut rows) = (0, 0);
    let mut tiles = Vec::new();
    for (tcrd, tile) in egrid.tiles() {
        let (x, y) = xy(tcrd.cell);
        cols = cols.max(x + 1);
        rows = rows.max(y + 1);
        let name = db.tile_classes[tile.class].name.as_str();
        let kind = if name == "CLB" {
            SiteKind::Clb
        } else if name.starts_with("BRAM") {
            SiteKind::Bram
        } else if name.starts_with("DCM") {
            SiteKind::Dcm
        } else if name.starts_with("IOI") {
            SiteKind::Io
        } else {
            continue;
        };
        let ys = tile.cells.values().map(|c| xy(*c).1);
        let (lo, hi) = ys.fold((y, y), |(a, b), r| (a.min(r), b.max(r)));
        tiles.push(Tile { x, y: lo, h: hi - lo + 1, kind });
    }

    let mut cells = Vec::new();
    for (it, &bel) in inp.packed.items.iter().zip(inp.bels) {
        let (x, y) = xy(bel.cell);
        let kind = match it.kind {
            ItemKind::Slice(_) => SiteKind::Clb,
            ItemKind::Bram => SiteKind::Bram,
            ItemKind::Mult => SiteKind::Mult,
            ItemKind::Dcm => SiteKind::Dcm,
            ItemKind::Bufg => SiteKind::Bufg,
        };
        let slot = (inp.slice_slot)(bel).unwrap_or(0);
        cells.push(Cell { name: it.name.clone(), kind, x, y, slot, pin: None });
    }
    for (port, (pin, bel)) in inp.io_bel {
        let (x, y) = xy(bel.cell);
        cells.push(Cell { name: port.clone(), kind: SiteKind::Io, x, y, slot: 0, pin: Some(pin.clone()) });
    }

    let g = inp.graph;
    let at = |e: u32| xy(g.tiles[g.edges[e as usize].tile as usize].cell);
    let mut nets = Vec::with_capacity(inp.sol.len());
    for (req, edges) in inp.reqs.iter().zip(inp.sol) {
        // Where each wire of this net is driven from (the switch that drives it).
        let driven: HashMap<u32, (i32, i32)> =
            edges.iter().map(|&e| (g.edges[e as usize].to, at(e))).collect();
        let mut segs: BTreeSet<[i32; 4]> = BTreeSet::new();
        for &e in edges {
            let from = g.edges[e as usize].from;
            let (x1, y1) = at(e);
            let (x0, y0) = driven.get(&from).copied().unwrap_or_else(|| xy(g.wires[from as usize].cell));
            if (x0, y0) != (x1, y1) {
                segs.insert([x0, y0, x1, y1]);
            }
        }
        let switches = edges.iter().filter(|&&e| !g.is_permanent(e)).count();
        nets.push(Net { name: req.name.clone(), segments: segs.into_iter().collect(), switches });
    }

    Layout { device: inp.device.to_string(), cols, rows, tiles, cells, nets, critical_path: None }
}

impl Layout {
    /// Every placed cell lies on the grid and every net segment stays inside it.
    pub fn check(&self) -> Result<(), String> {
        let inside = |x: i32, y: i32| (0..self.cols).contains(&x) && (0..self.rows).contains(&y);
        for c in &self.cells {
            if !inside(c.x, c.y) {
                return Err(format!("{} at ({}, {}) is outside the chip", c.name, c.x, c.y));
            }
        }
        for n in &self.nets {
            for s in &n.segments {
                if !inside(s[0], s[1]) || !inside(s[2], s[3]) {
                    return Err(format!("net {} leaves the chip: {s:?}", n.name));
                }
            }
        }
        Ok(())
    }
}
