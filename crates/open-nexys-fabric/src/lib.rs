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
