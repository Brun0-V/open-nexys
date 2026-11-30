//! Spartan-3E single-ended IO standards: drive strength and slew encodings.
//!
//! Values are the `S3E_*` fields of the `IOB_DATA` table in Project Combine's Spartan-3
//! database (`databases/spartan3.txt`); input buffer modes follow its IOB collector
//! (`CMOS_LV` below 2.5 V, `CMOS_HV` otherwise).

/// IO settings of one port, from the UCF (`IOSTANDARD`, `DRIVE`, `SLEW`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoStd {
    pub standard: String,
    pub drive: Option<u32>,
    pub fast: bool,
}

impl Default for IoStd {
    fn default() -> Self {
        // ISE's defaults.
        IoStd { standard: "LVCMOS25".into(), drive: None, fast: false }
    }
}

pub struct Std {
    pub name: &'static str,
    pub vcco_mv: u32,
    /// (mA, PDRIVE, NDRIVE)
    pub drives: &'static [(u32, u64, u64)],
    pub default_drive: u32,
}

pub const STANDARDS: &[Std] = &[
    Std {
        name: "LVTTL",
        vcco_mv: 3300,
        drives: &[
            (2, 0b0010, 0b0001),
            (4, 0b0011, 0b0010),
            (6, 0b0100, 0b0011),
            (8, 0b0111, 0b0100),
            (12, 0b1000, 0b0110),
            (16, 0b1010, 0b1000),
        ],
        default_drive: 12,
    },
    Std {
        name: "LVCMOS33",
        vcco_mv: 3300,
        drives: &[
            (2, 0b0010, 0b0001),
            (4, 0b0100, 0b0010),
            (6, 0b0110, 0b0011),
            (8, 0b1000, 0b0100),
            (12, 0b1011, 0b0110),
            (16, 0b1110, 0b1000),
        ],
        default_drive: 12,
    },
    Std {
        name: "LVCMOS25",
        vcco_mv: 2500,
        drives: &[
            (2, 0b0011, 0b0001),
            (4, 0b0101, 0b0010),
            (6, 0b1000, 0b0011),
            (8, 0b1010, 0b0100),
            (12, 0b1110, 0b0110),
        ],
        default_drive: 12,
    },
    Std {
        name: "LVCMOS18",
        vcco_mv: 1800,
        drives: &[(2, 0b0100, 0b0001), (4, 0b1000, 0b0010), (6, 0b1011, 0b0011), (8, 0b1111, 0b0100)],
        default_drive: 8,
    },
    Std {
        name: "LVCMOS15",
        vcco_mv: 1500,
        drives: &[(2, 0b0111, 0b0001), (4, 0b1010, 0b0010), (6, 0b1111, 0b0011)],
        default_drive: 6,
    },
    Std { name: "LVCMOS12", vcco_mv: 1200, drives: &[(2, 0b1100, 0b0001)], default_drive: 2 },
];

pub fn standard(name: &str) -> Result<&'static Std, String> {
    STANDARDS.iter().find(|s| s.name.eq_ignore_ascii_case(name)).ok_or_else(|| {
        let list: Vec<&str> = STANDARDS.iter().map(|s| s.name).collect();
        format!("IOSTANDARD {name} is not supported by the open backend (supported: {})", list.join(", "))
    })
}

/// Input buffer mode for a standard.
pub fn ibuf_mode(std: &Std) -> &'static str {
    if std.vcco_mv < 2500 { "CMOS_LV" } else { "CMOS_HV" }
}

/// (PDRIVE, NDRIVE, SLEW) for an output.
pub fn output_bits(io: &IoStd) -> Result<(u64, u64, u64), String> {
    let std = standard(&io.standard)?;
    let ma = io.drive.unwrap_or(std.default_drive);
    let &(_, p, n) = std.drives.iter().find(|d| d.0 == ma).ok_or_else(|| {
        let list: Vec<String> = std.drives.iter().map(|d| d.0.to_string()).collect();
        format!("DRIVE = {ma} is not available for {} on Spartan-3E (choose {})", std.name, list.join(", "))
    })?;
    Ok((p, n, if io.fast { 0b11_1111 } else { 0 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_matches_ise() {
        // LVCMOS25, 12 mA, slow: what Open Nexys wrote before IO standards were supported
        // (checked on hardware).
        assert_eq!(output_bits(&IoStd::default()).unwrap(), (0xe, 0x6, 0));
        assert!(output_bits(&IoStd { standard: "LVCMOS18".into(), drive: Some(12), fast: false }).is_err());
        assert_eq!(ibuf_mode(standard("lvcmos33").unwrap()), "CMOS_HV");
    }
}
