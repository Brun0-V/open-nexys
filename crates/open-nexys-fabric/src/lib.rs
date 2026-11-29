//! Spartan-3E fabric model for the open-source Open Nexys flow.
//!
//! The device geometry and the meaning of every configuration bit come from the
//! [Project Combine](https://codeberg.org/prjunnamed/prjcombine) database, which is
//! embedded in this crate. On top of it this crate provides:
//!
//! * [`decode`]: turn a bitstream back into the list of configured features
//!   (routing muxes, LUT contents, flip-flop modes, IO settings, ...),
//! * [`write`]: assemble a `.bit` file from configuration frames (the part
//!   Project Combine does not provide).

pub mod decode;
pub mod graph;
pub mod pnr;
pub mod write;

use prjcombine_virtex2::chip::Chip;
use prjcombine_virtex2::db::{Database, Device};

pub use prjcombine_interconnect as interconnect;
pub use prjcombine_types as types;
pub use prjcombine_virtex2 as virtex2;

static SPARTAN3_DB: &[u8] = include_bytes!("../data/spartan3.zstd");

/// The decoded Spartan-3 family database (all Spartan-3, -3E, -3A devices).
pub struct Fabric {
    pub db: Database,
}

#[derive(Debug)]
pub enum FabricError {
    Database(String),
    UnknownDevice(String),
    BadBitFile(&'static str),
}

impl std::fmt::Display for FabricError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FabricError::Database(e) => write!(f, "cannot load the device database: {e}"),
            FabricError::UnknownDevice(d) => write!(f, "device {d} is not in the database"),
            FabricError::BadBitFile(e) => write!(f, "invalid .bit file: {e}"),
        }
    }
}

impl std::error::Error for FabricError {}

impl Fabric {
    /// Decompress and decode the embedded database (takes a few hundred milliseconds).
    pub fn load() -> Result<Self, FabricError> {
        let mut dec =
            zstd::stream::Decoder::new(SPARTAN3_DB).map_err(|e| FabricError::Database(e.to_string()))?;
        let db: Database = bincode::decode_from_std_read(&mut dec, bincode::config::standard())
            .map_err(|e| FabricError::Database(e.to_string()))?;
        Ok(Self { db })
    }

    pub fn device(&self, name: &str) -> Result<(&Device, &Chip), FabricError> {
        let dev = self
            .db
            .devices
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| FabricError::UnknownDevice(name.to_string()))?;
        Ok((dev, &self.db.chips[dev.chip]))
    }

    /// Package pins of `device` that are input-only (their IOB has no output driver), upper-case.
    /// Which balls these are depends on the die: e.g. FG320 E17 is a full IO on the XC3S500E
    /// but input-only on the XC3S1200E.
    pub fn input_only_pins(
        &self,
        device: &str,
        package: &str,
    ) -> Result<std::collections::BTreeSet<String>, FabricError> {
        let (dev, chip) = self.device(device)?;
        let bond_id = dev
            .bonds
            .get(package)
            .map(|(_, b)| *b)
            .ok_or_else(|| FabricError::UnknownDevice(format!("{device}-{package}")))?;
        let bond = &self.db.bonds[bond_id];
        let edev = chip.expand_grid(&self.db.int);
        let mut input_only = std::collections::HashSet::new();
        for (_, tile) in edev.egrid.tiles() {
            let tcls = &edev.egrid.db.tile_classes[tile.class];
            if !tcls.name.starts_with("IOB_") {
                continue;
            }
            let data = virtex2::iob::get_iob_data(chip.kind, tile.class);
            for e in &data.iobs {
                if e.kind == virtex2::iob::IobKind::Ibuf {
                    input_only.insert((tile.cells[e.cell], e.ioi));
                }
            }
        }
        Ok(bond
            .pins
            .iter()
            .filter(|(_, pads)| {
                pads.iter().any(|p| {
                    edev.egrid.db.bel_slots[p.bel.slot].name.starts_with("IOI")
                        && input_only.contains(&(p.bel.cell, p.bel.slot))
                })
            })
            .map(|(pin, _)| pin.to_ascii_uppercase())
            .collect())
    }
}

/// The configuration data inside a `.bit` file (everything after the header), plus the
/// part name the header declares.
pub fn bit_payload(file: &[u8]) -> Result<(String, &[u8]), FabricError> {
    const MAGIC: [u8; 13] = [0x00, 0x09, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x00, 0x00, 0x01];
    if file.len() < MAGIC.len() || file[..MAGIC.len()] != MAGIC {
        // Raw bitstream (.bin) without a header.
        return Ok((String::new(), file));
    }
    let mut pos = MAGIC.len();
    let mut part = String::new();
    loop {
        let tag = *file.get(pos).ok_or(FabricError::BadBitFile("truncated header"))?;
        if tag == b'e' {
            let len = file.get(pos + 1..pos + 5).ok_or(FabricError::BadBitFile("truncated header"))?;
            let len = u32::from_be_bytes(len.try_into().unwrap()) as usize;
            let data = file.get(pos + 5..pos + 5 + len).ok_or(FabricError::BadBitFile("truncated data"))?;
            return Ok((part, data));
        }
        let len = file.get(pos + 1..pos + 3).ok_or(FabricError::BadBitFile("truncated header"))?;
        let len = u16::from_be_bytes([len[0], len[1]]) as usize;
        let val = file.get(pos + 3..pos + 3 + len).ok_or(FabricError::BadBitFile("truncated header"))?;
        if tag == b'b' {
            part = String::from_utf8_lossy(val).trim_end_matches('\0').to_string();
        }
        pos += 3 + len;
    }
}

/// The four text fields of a `.bit` header: design, part, date, time.
pub fn bit_header_fields(file: &[u8]) -> Option<[String; 4]> {
    const MAGIC: [u8; 13] = [0x00, 0x09, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x00, 0x00, 0x01];
    if file.len() < MAGIC.len() || file[..MAGIC.len()] != MAGIC {
        return None;
    }
    let mut pos = MAGIC.len();
    let mut out: [String; 4] = Default::default();
    for (i, tag) in b"abcd".iter().copied().enumerate() {
        if *file.get(pos)? != tag {
            return None;
        }
        let len = u16::from_be_bytes([*file.get(pos + 1)?, *file.get(pos + 2)?]) as usize;
        out[i] =
            String::from_utf8_lossy(file.get(pos + 3..pos + 3 + len)?).trim_end_matches('\0').to_string();
        pos += 3 + len;
    }
    Some(out)
}

/// Device name (`xc3s500e`) for a `.bit` header part string (`3s500efg320`).
pub fn device_for_part(fabric: &Fabric, part: &str) -> Option<String> {
    let p = part.to_ascii_lowercase();
    let p = p.trim_start_matches("xc");
    fabric
        .db
        .devices
        .iter()
        .map(|d| d.name.to_ascii_lowercase())
        .filter(|d| p.starts_with(d.trim_start_matches("xc")))
        .max_by_key(|d| d.len())
}

/// Re-encode a `.bit` file with another start-up clock (`CCLK`, `USERCLK`, `JTAGCLK`).
/// Configuration frames are kept bit for bit; header strings are preserved and the CRCs
/// are recomputed.
pub fn set_startup_clock(bit: &[u8], clock: &str) -> Result<Vec<u8>, String> {
    let fields = bit_header_fields(bit).ok_or("not a .bit file (no header)")?;
    let (_, payload) = bit_payload(bit).map_err(|e| e.to_string())?;
    let fabric = Fabric::load().map_err(|e| e.to_string())?;
    let device =
        device_for_part(&fabric, &fields[1]).ok_or_else(|| format!("unsupported part {}", fields[1]))?;
    let (_, chip) = fabric.device(&device).map_err(|e| e.to_string())?;
    if !matches!(chip.kind, virtex2::chip::ChipKind::Spartan3E) {
        return Err(format!("{device}: only Spartan-3E bitstreams can be rewritten"));
    }
    let edev = chip.expand_grid(&fabric.db.int);
    let bs = edev.parse_bitstream(payload, None);
    let mut cfg = pnr::Config { edev: &edev, bs };
    let global = edev
        .egrid
        .tiles()
        .find(|(_, t)| edev.egrid.db.tile_classes[t.class].name.starts_with("GLOBAL"))
        .map(|(tcrd, _)| tcrd)
        .ok_or("no GLOBAL tile")?;
    let slot = edev.egrid.db.bel_slots.iter().find(|(_, s)| s.name == "GLOBAL").ok_or("no GLOBAL bel")?.0;
    cfg.set_attr(global, slot, "STARTUP_CLOCK", pnr::Val::Enum(clock))?;
    let new_payload = write::encode(&cfg.bs);
    Ok(write::bit_file(&new_payload, &fields[0], &fields[1], &fields[2], &fields[3]))
}
