//! Reader for the header of Xilinx `.bit` files.
//!
//! Layout: a 2-byte length + magic block, then tagged fields `a`..`e`
//! (design name, part, date, time, and the length of the raw configuration
//! data that follows). Every string is NUL-terminated and prefixed by a
//! 16-bit big-endian length.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitHeader {
    /// Design name, e.g. `system_top.ncd;UserID=0xFFFFFFFF`.
    pub design: String,
    /// Part as written by bitgen, e.g. `3s500efg320`.
    pub part: String,
    pub date: String,
    pub time: String,
    /// Byte offset where the configuration data starts.
    pub data_offset: usize,
    pub data_len: usize,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BitError {
    #[error("not a Xilinx .bit file (bad header)")]
    BadMagic,
    #[error("truncated .bit file")]
    Truncated,
    #[error("unexpected field `{0}` in .bit header")]
    UnexpectedField(char),
}

const MAGIC: [u8; 13] = [0x00, 0x09, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x00, 0x00, 0x01];

pub fn parse_header(data: &[u8]) -> Result<BitHeader, BitError> {
    if data.len() < MAGIC.len() || data[..MAGIC.len()] != MAGIC {
        return Err(BitError::BadMagic);
    }
    let mut pos = MAGIC.len();
    let mut fields: [String; 4] = Default::default();
    for (i, tag) in b"abcd".iter().copied().enumerate() {
        let t = *data.get(pos).ok_or(BitError::Truncated)?;
        if t != tag {
            return Err(BitError::UnexpectedField(t as char));
        }
        let len = u16::from_be_bytes([
            *data.get(pos + 1).ok_or(BitError::Truncated)?,
            *data.get(pos + 2).ok_or(BitError::Truncated)?,
        ]) as usize;
        let raw = data.get(pos + 3..pos + 3 + len).ok_or(BitError::Truncated)?;
        fields[i] = String::from_utf8_lossy(raw).trim_end_matches('\0').to_string();
        pos += 3 + len;
    }
    if data.get(pos) != Some(&b'e') {
        return Err(data
            .get(pos)
            .map(|&t| BitError::UnexpectedField(t as char))
            .unwrap_or(BitError::Truncated));
    }
    let len_bytes = data.get(pos + 1..pos + 5).ok_or(BitError::Truncated)?;
    let data_len = u32::from_be_bytes(len_bytes.try_into().unwrap()) as usize;
    let data_offset = pos + 5;
    if data.len() < data_offset + data_len {
        return Err(BitError::Truncated);
    }
    let [design, part, date, time] = fields;
    Ok(BitHeader { design, part, date, time, data_offset, data_len })
}

impl BitHeader {
    /// Does this bitstream target `part` (e.g. `xc3s500e`) in `package` (e.g. `fg320`)?
    pub fn matches(&self, part: &str, package: &str) -> bool {
        let want = format!("{}{}", part.trim_start_matches("xc"), package).to_ascii_lowercase();
        self.part.to_ascii_lowercase().trim_start_matches("xc").starts_with(&want)
    }
}

/// Helpers for other modules' tests.
#[cfg(test)]
pub(crate) mod tests_support {
    /// Wrap `payload` in a minimal `.bit` header for an XC3S500E-FG320.
    pub(crate) fn bit_file(payload: &[u8]) -> Vec<u8> {
        let mut f = super::MAGIC.to_vec();
        for (tag, s) in [(b'a', "test.ncd"), (b'b', "3s500efg320"), (b'c', "2026/01/01"), (b'd', "00:00:00")]
        {
            f.push(tag);
            f.extend(((s.len() + 1) as u16).to_be_bytes());
            f.extend(s.as_bytes());
            f.push(0);
        }
        f.push(b'e');
        f.extend((payload.len() as u32).to_be_bytes());
        f.extend(payload);
        f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(tag: u8, s: &str) -> Vec<u8> {
        let mut v = vec![tag];
        v.extend(((s.len() + 1) as u16).to_be_bytes());
        v.extend(s.as_bytes());
        v.push(0);
        v
    }

    #[test]
    fn parses_header() {
        let mut f = MAGIC.to_vec();
        f.extend(field(b'a', "top.ncd;UserID=0xFFFFFFFF"));
        f.extend(field(b'b', "3s500efg320"));
        f.extend(field(b'c', "2026/10/26"));
        f.extend(field(b'd', "19:46:22"));
        f.push(b'e');
        f.extend(4u32.to_be_bytes());
        f.extend([0xff, 0xff, 0xaa, 0x99]);
        let h = parse_header(&f).unwrap();
        assert_eq!(h.part, "3s500efg320");
        assert_eq!(h.data_len, 4);
        assert_eq!(&f[h.data_offset..], &[0xff, 0xff, 0xaa, 0x99]);
        assert!(h.matches("xc3s500e", "fg320"));
        assert!(!h.matches("xc3s1200e", "fg320"));
        assert_eq!(parse_header(&f[..f.len() - 1]), Err(BitError::Truncated));
        assert_eq!(parse_header(b"hello"), Err(BitError::BadMagic));
    }
}
