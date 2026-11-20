//! Bitstream → feature list.
//!
//! For every tile of the device, every configurable element described in the
//! database (routing muxes, buffers, bel attributes, input inverters) is read
//! from the configuration frames. Elements left at their "unconfigured" value
//! are skipped, so the result is a compact description of what the design uses.

use std::collections::BTreeMap;

use prjcombine_entity::EntityId;
use prjcombine_interconnect::db::{BelAttribute, BelInfo, BelInput, SwitchBoxItem, TileClass};
use prjcombine_types::bitrect::{BitRect as _, PolTileBit, TileBit};
use prjcombine_types::bitvec::BitVec;
use prjcombine_virtex2::bitstream::{BitRect, Bitstream};
use prjcombine_virtex2::expanded::ExpandedDevice;

/// One configured element.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Feature {
    /// Tile, e.g. `INT_CLB@X5Y12`.
    pub tile: String,
    /// e.g. `SLICE[0].F = 0x00ff`, `mux IMUX_DATA[3] <- OUT_FAN[1]`.
    pub what: String,
}

pub struct Decoder<'a> {
    pub edev: &'a ExpandedDevice<'a>,
    pub bs: &'a Bitstream,
}

impl Decoder<'_> {
    fn bit(&self, rects: &[BitRect], tb: TileBit) -> bool {
        match rects.get(tb.rect.to_idx()) {
            Some(BitRect::Null) | None => false,
            Some(r) => self.bs.get_bit(r.xlat_pos_fwd((tb.frame, tb.bit))),
        }
    }

    fn pol_bit(&self, rects: &[BitRect], pb: PolTileBit) -> bool {
        self.bit(rects, pb.bit) ^ pb.inv
    }

    /// An unconfigured device has every frame bit at 0 (some database bits are stored
    /// inverted, so "value" and "raw" differ). Elements whose raw bits are all 0 are unused.
    fn raw_set(&self, rects: &[BitRect], pb: PolTileBit) -> bool {
        self.bit(rects, pb.bit)
    }

    fn bits(&self, rects: &[BitRect], bits: &[TileBit]) -> BitVec {
        let mut v = BitVec::new();
        for &b in bits {
            v.push(self.bit(rects, b));
        }
        v
    }

    /// Decode every tile. Returns features grouped by tile name.
    pub fn decode(&self) -> BTreeMap<String, Vec<String>> {
        let db = self.edev.egrid.db;
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (tcrd, tile) in self.edev.egrid.tiles() {
            let tcls = &db.tile_classes[tile.class];
            if tcls.bitrects.is_empty() {
                continue;
            }
            let rects: Vec<BitRect> = self.edev.tile_bits(tcrd).into_values().collect();
            let mut feats = Vec::new();
            self.decode_tile(tcls, &rects, &mut feats);
            if !feats.is_empty() {
                let name = format!("{}@X{}Y{}", tcls.name, tcrd.cell.col.to_idx(), tcrd.cell.row.to_idx());
                out.entry(name).or_default().extend(feats);
            }
        }
        out
    }

    fn decode_tile(&self, tcls: &TileClass, rects: &[BitRect], feats: &mut Vec<String>) {
        let db = self.edev.egrid.db;
        let wname = |w: prjcombine_interconnect::db::TileWireCoord| w.to_string(db, tcls);
        for (slot, bel) in &tcls.bels {
            let bel_name = db.bel_slots[slot].name.clone();
            match bel {
                BelInfo::SwitchBox(sb) => {
                    for item in &sb.items {
                        match item {
                            SwitchBoxItem::Mux(m) => {
                                let v = self.bits(rects, &m.bits);
                                if !v.any() || m.bits_off.as_ref() == Some(&v) {
                                    continue;
                                }
                                match m.src.iter().find(|(_, pat)| **pat == v) {
                                    Some((src, _)) => feats.push(format!(
                                        "mux {} <- {}{}",
                                        wname(m.dst),
                                        if src.inv { "~" } else { "" },
                                        wname(src.tw)
                                    )),
                                    None => feats.push(format!("mux {} <- ?{v:?}", wname(m.dst))),
                                }
                            }
                            SwitchBoxItem::ProgBuf(b) => {
                                if self.raw_set(rects, b.bit) {
                                    feats.push(format!("buf {} <- {}", wname(b.dst), wname(b.src.tw)));
                                }
                            }
                            SwitchBoxItem::Pass(p) => {
                                if self.raw_set(rects, p.bit) {
                                    feats.push(format!("pass {} <- {}", wname(p.dst), wname(p.src)));
                                }
                            }
                            SwitchBoxItem::BiPass(p) => {
                                if self.raw_set(rects, p.bit) {
                                    feats.push(format!("bipass {} = {}", wname(p.a), wname(p.b)));
                                }
                            }
                            SwitchBoxItem::ProgInv(p) => {
                                if self.raw_set(rects, p.bit) {
                                    feats.push(format!("inv {} <- ~{}", wname(p.dst), wname(p.src)));
                                }
                            }
                            SwitchBoxItem::ProgDelay(p) => {
                                let v = self.bits(rects, &p.bits);
                                if v.any() {
                                    let step = p.steps.iter().position(|s| *s == v);
                                    feats.push(format!("delay {} = {step:?}", wname(p.dst)));
                                }
                            }
                            SwitchBoxItem::PairMux(m) => {
                                let v = self.bits(rects, &m.bits);
                                if v.any() {
                                    feats.push(format!(
                                        "pairmux {}/{} = {v:?}",
                                        wname(m.dst[0]),
                                        wname(m.dst[1])
                                    ));
                                }
                            }
                            SwitchBoxItem::WireSupport(w) => {
                                if w.bits.iter().any(|&b| self.raw_set(rects, b)) {
                                    feats.push("wire support".to_string());
                                }
                            }
                            SwitchBoxItem::PermaBuf(_) | SwitchBoxItem::Bidi(_) => {}
                        }
                    }
                }
                BelInfo::Bel(b) => {
                    let class = match db.bel_slots[slot].kind {
                        prjcombine_interconnect::db::BelKind::Class(c) => &db.bel_classes[c],
                        prjcombine_interconnect::db::BelKind::Routing => continue,
                    };
                    for (inp, bi) in &b.inputs {
                        if let BelInput::Invertible(_, bit) = bi {
                            if self.raw_set(rects, *bit) {
                                feats.push(format!("{bel_name}.{}: inverted", class.inputs.key(inp).0));
                            }
                        }
                    }
                    for (aid, attr) in &b.attributes {
                        let aname = &class.attributes[aid].name;
                        match attr {
                            BelAttribute::BitVec(bits) => {
                                if !bits.iter().any(|&pb| self.raw_set(rects, pb)) {
                                    continue;
                                }
                                let mut v = BitVec::new();
                                for &pb in bits {
                                    v.push(self.pol_bit(rects, pb));
                                }
                                {
                                    feats.push(format!("{bel_name}.{aname} = {}", bits_hex(&v)));
                                }
                            }
                            BelAttribute::Enum(e) => {
                                let v = self.bits(rects, &e.bits);
                                if !v.any() {
                                    continue;
                                }
                                let ecls = match class.attributes[aid].typ {
                                    prjcombine_interconnect::db::BelAttributeType::Enum(ec) => Some(ec),
                                    _ => None,
                                };
                                let val = e.values.iter().find(|(_, pat)| **pat == v).map(|(vid, _)| {
                                    ecls.map(|ec| db.enum_classes[ec].values[vid].clone()).unwrap_or_default()
                                });
                                match val {
                                    Some(name) => feats.push(format!("{bel_name}.{aname} = {name}")),
                                    None => feats.push(format!("{bel_name}.{aname} = ?{v:?}")),
                                }
                            }
                        }
                    }
                }
                BelInfo::TestMux(_) => {}
            }
        }
    }
}

fn bits_hex(v: &BitVec) -> String {
    if v.len() == 1 {
        return "1".into();
    }
    let mut s = String::new();
    for chunk in (0..v.len()).collect::<Vec<_>>().chunks(4).rev() {
        let mut n = 0;
        for (i, &b) in chunk.iter().enumerate() {
            if v[b] {
                n |= 1 << i;
            }
        }
        s.push(char::from_digit(n, 16).unwrap());
    }
    format!("0x{s}")
}
