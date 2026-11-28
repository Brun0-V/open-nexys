//! Platform Flash images: `.bit` → Intel-HEX `.mcs` (what `promgen -p mcs` produces).
//!
//! The Nexys 2 boots from a Xilinx XCF04S Platform Flash in Master Serial mode. A
//! bitstream stored there must start up on CCLK (not on the JTAG clock), so this module
//! can also read the start-up clock of a bitstream and, through the device database,
//! rewrite it.

use crate::bitfile::{self, BitHeader};

/// XCF04S capacity in bytes (4 Mbit).
pub const XCF04S_BYTES: usize = 4 * 1024 * 1024 / 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupClock {
    Cclk,
    UserClk,
    JtagClk,
}

impl std::fmt::Display for StartupClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StartupClock::Cclk => "CCLK",
            StartupClock::UserClk => "UserClk",
            StartupClock::JtagClk => "JtagClk",
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FlashError {
    #[error("{0}")]
    Bit(#[from] bitfile::BitError),
    #[error("bitstream ({0} bytes) does not fit in the {1}-byte Platform Flash")]
    TooBig(usize, usize),
    #[error("no COR register write found in the bitstream")]
    NoCor,
    #[error("cannot rewrite the start-up clock: {0}")]
    Rewrite(String),
    #[error("invalid .mcs file, line {0}: {1}")]
    Mcs(usize, String),
}

/// Bit order of each byte reversed: serial PROMs shift bytes LSB-first, so `promgen`
/// stores MCS data bit-swapped (`AA 99 55 66` becomes `55 99 AA 66`).
pub fn bit_swap(b: u8) -> u8 {
    b.reverse_bits()
}

/// Build an `.mcs` image of the configuration data in `bit` (a complete `.bit` file).
pub fn bit_to_mcs(bit: &[u8], capacity: usize) -> Result<String, FlashError> {
    let h = bitfile::parse_header(bit)?;
    let data = &bit[h.data_offset..h.data_offset + h.data_len];
    if data.len() > capacity {
        return Err(FlashError::TooBig(data.len(), capacity));
    }
    let swapped: Vec<u8> = data.iter().map(|&b| bit_swap(b)).collect();
    Ok(write_mcs(&swapped))
}

fn record(out: &mut String, addr: u16, typ: u8, data: &[u8]) {
    let mut sum: u8 = data.len() as u8;
    sum = sum.wrapping_add((addr >> 8) as u8).wrapping_add(addr as u8).wrapping_add(typ);
    out.push_str(&format!(":{:02X}{:04X}{:02X}", data.len(), addr, typ));
    for &b in data {
        out.push_str(&format!("{b:02X}"));
        sum = sum.wrapping_add(b);
    }
    out.push_str(&format!("{:02X}\r\n", sum.wrapping_neg()));
}

/// Intel HEX with 16-byte records and extended linear address records (CRLF, as promgen).
pub fn write_mcs(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 3);
    let mut upper = u32::MAX;
    for (i, chunk) in data.chunks(16).enumerate() {
        let addr = (i * 16) as u32;
        if addr >> 16 != upper {
            upper = addr >> 16;
            record(&mut out, 0, 0x04, &(upper as u16).to_be_bytes());
        }
        record(&mut out, addr as u16, 0x00, chunk);
    }
    record(&mut out, 0, 0x01, &[]);
    out
}

/// Parse an Intel HEX / `.mcs` file into a flat byte image (gaps filled with 0xFF).
pub fn read_mcs(text: &str) -> Result<Vec<u8>, FlashError> {
    let mut image: Vec<u8> = Vec::new();
    let mut upper: u32 = 0;
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let err = |m: &str| FlashError::Mcs(n + 1, m.to_string());
        let hex = line.strip_prefix(':').ok_or_else(|| err("missing ':'"))?;
        if hex.len() < 10 || hex.len() % 2 != 0 {
            return Err(err("bad length"));
        }
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16))
            .collect::<Result<_, _>>()
            .map_err(|_| err("not hexadecimal"))?;
        if bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b)) != 0 {
            return Err(err("checksum mismatch"));
        }
        let len = bytes[0] as usize;
        if bytes.len() != len + 5 {
            return Err(err("record length mismatch"));
        }
        let addr = u16::from_be_bytes([bytes[1], bytes[2]]) as u32;
        let payload = &bytes[4..4 + len];
        match bytes[3] {
            0x00 => {
                let start = (upper << 16 | addr) as usize;
                if image.len() < start + len {
                    image.resize(start + len, 0xff);
                }
                image[start..start + len].copy_from_slice(payload);
            }
            0x01 => break,
            0x04 if len == 2 => upper = u16::from_be_bytes([payload[0], payload[1]]) as u32,
            0x02 if len == 2 => upper = (u16::from_be_bytes([payload[0], payload[1]]) as u32) >> 12,
            0x03 | 0x05 => {}
            t => return Err(err(&format!("unsupported record type {t:02X}"))),
        }
    }
    Ok(image)
}

/// The value of the first COR (configuration options register) write in the bitstream.
pub fn read_cor(bit: &[u8]) -> Result<u32, FlashError> {
    let h: BitHeader = bitfile::parse_header(bit)?;
    let data = &bit[h.data_offset..h.data_offset + h.data_len];
    let words: Vec<u32> =
        data.chunks_exact(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect();
    let mut i = words.iter().position(|&w| w == 0xaa99_5566).ok_or(FlashError::NoCor)? + 1;
    while i < words.len() {
        let w = words[i];
        match w >> 29 {
            1 => {
                let reg = (w >> 13) & 0x3fff;
                let n = (w & 0x7ff) as usize;
                if (w >> 27) & 3 == 2 && reg == 9 && n == 1 {
                    return words.get(i + 1).copied().ok_or(FlashError::NoCor);
                }
                i += 1 + n;
            }
            2 => i += 1 + (w & 0x7ff_ffff) as usize,
            _ => i += 1,
        }
    }
    Err(FlashError::NoCor)
}

/// Start-up clock selected in a Spartan-3/3E bitstream (COR bits 16:15).
pub fn startup_clock(bit: &[u8]) -> Result<StartupClock, FlashError> {
    Ok(match (read_cor(bit)? >> 15) & 3 {
        0 => StartupClock::Cclk,
        1 => StartupClock::UserClk,
        _ => StartupClock::JtagClk,
    })
}

/// Return `bit` with its start-up clock changed (frames untouched, CRCs recomputed).
/// Only devices in the embedded database (the Spartan-3E family) are supported.
pub fn with_startup_clock(bit: &[u8], clk: StartupClock) -> Result<Vec<u8>, FlashError> {
    let name = match clk {
        StartupClock::Cclk => "CCLK",
        StartupClock::UserClk => "USERCLK",
        StartupClock::JtagClk => "JTAGCLK",
    };
    open_nexys_fabric::set_startup_clock(bit, name).map_err(FlashError::Rewrite)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_bit(cor: u32) -> Vec<u8> {
        let mut payload = Vec::new();
        for w in [0xffff_ffffu32, 0xaa99_5566, 0x3000_8001, 7, 0x3001_2001, cor, 0x2000_0000] {
            payload.extend(w.to_be_bytes());
        }
        crate::bitfile::tests_support::bit_file(&payload)
    }

    #[test]
    fn startup_clock_from_cor() {
        assert_eq!(startup_clock(&fake_bit(0x31e5)).unwrap(), StartupClock::Cclk);
        assert_eq!(startup_clock(&fake_bit(0x131e5)).unwrap(), StartupClock::JtagClk);
    }

    #[test]
    fn mcs_roundtrip_and_format() {
        let data: Vec<u8> = (0..70_000u32).map(|i| (i * 7) as u8).collect();
        let text = write_mcs(&data);
        assert!(text.starts_with(":020000040000FA\r\n"));
        assert!(text.ends_with(":00000001FF\r\n"));
        assert!(text.contains(":020000040001F9\r\n"), "second 64 KiB segment");
        assert_eq!(read_mcs(&text).unwrap(), data);
    }

    #[test]
    fn mcs_is_bit_swapped() {
        let bit = fake_bit(0x31e5);
        let mcs = bit_to_mcs(&bit, XCF04S_BYTES).unwrap();
        // Sync word AA 99 55 66 is stored as 55 99 AA 66.
        assert!(mcs.lines().nth(1).unwrap().starts_with(":10000000FFFFFFFF5599AA66"), "{mcs}");
        let img = read_mcs(&mcs).unwrap();
        let back: Vec<u8> = img.iter().map(|&b| bit_swap(b)).collect();
        let h = bitfile::parse_header(&bit).unwrap();
        assert_eq!(back, &bit[h.data_offset..]);
    }

    #[test]
    fn rejects_bad_checksum() {
        assert!(matches!(read_mcs(":020000040000FB\r\n"), Err(FlashError::Mcs(1, _))));
    }
}
