//! Target device description.

use serde::{Deserialize, Serialize};

/// An FPGA part as Xilinx tools spell it, split into its components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    /// Die, e.g. `xc3s500e`.
    pub part: String,
    /// Package, e.g. `fg320`.
    pub package: String,
    /// Speed grade without the dash, e.g. `4`.
    pub speed: String,
}

impl Default for Device {
    fn default() -> Self {
        Self::nexys2_500k()
    }
}

/// Rows of a 18x18 Xilinx BGA (letters I, O, Q, S, W... are skipped by the JEDEC convention).
const FG320_ROWS: &[&str] =
    &["A", "B", "C", "D", "E", "F", "G", "H", "J", "K", "L", "M", "N", "P", "R", "T", "U", "V"];

impl Device {
    /// The Nexys 2 "500K" board: XC3S500E in an FG320 package.
    pub fn nexys2_500k() -> Self {
        Self { part: "xc3s500e".into(), package: "fg320".into(), speed: "4".into() }
    }

    /// The Nexys 2 "1200K" board: XC3S1200E in an FG320 package.
    pub fn nexys2_1200k() -> Self {
        Self { part: "xc3s1200e".into(), package: "fg320".into(), speed: "4".into() }
    }

    /// Part string accepted by ngdbuild/map/par: `xc3s500e-fg320-4`.
    pub fn ise_part(&self) -> String {
        format!("{}-{}-{}", self.part, self.package, self.speed)
    }

    /// Part string in the form Project Navigator writes into XST scripts: `xc3s500e-4-fg320`.
    pub fn xst_part(&self) -> String {
        format!("{}-{}-{}", self.part, self.speed, self.package)
    }

    /// Yosys `synth_xilinx -family` value, if the family is known.
    pub fn yosys_family(&self) -> Option<&'static str> {
        let p = self.part.to_ascii_lowercase();
        if p.starts_with("xc3s") && p.ends_with('e') {
            Some("xc3se")
        } else if p.starts_with("xc3s") && p.ends_with('a') {
            Some("xc3sa")
        } else if p.starts_with("xc3s") {
            Some("xc3s")
        } else {
            None
        }
    }

    /// Whether `pin` is a plausible package pin. Returns `None` when the package is unknown
    /// to us (in which case we do not judge).
    pub fn is_valid_pin(&self, pin: &str) -> Option<bool> {
        match self.package.to_ascii_lowercase().as_str() {
            "fg320" => Some(is_bga_ball(pin, FG320_ROWS, 18)),
            _ => None,
        }
    }

    /// Package pins of this device that cannot drive (input-only IOBs), upper-case, from the
    /// fabric database. `None` when the device is not in the database. Loading the database
    /// takes a moment, so results are cached for the life of the process.
    pub fn input_only_pins(&self) -> Option<std::sync::Arc<std::collections::BTreeSet<String>>> {
        use std::collections::{BTreeSet, HashMap};
        use std::sync::{Arc, Mutex, OnceLock};
        type Cache = Mutex<HashMap<(String, String), Option<Arc<BTreeSet<String>>>>>;
        static FABRIC: OnceLock<Option<open_nexys_fabric::Fabric>> = OnceLock::new();
        static CACHE: OnceLock<Cache> = OnceLock::new();
        let key = (self.part.to_ascii_lowercase(), self.package.to_ascii_lowercase());
        let cache = CACHE.get_or_init(Default::default);
        if let Some(hit) = cache.lock().ok()?.get(&key) {
            return hit.clone();
        }
        let fabric = FABRIC.get_or_init(|| open_nexys_fabric::Fabric::load().ok()).as_ref();
        let pins = fabric.and_then(|f| f.input_only_pins(&key.0, &key.1).ok()).map(Arc::new);
        cache.lock().ok()?.insert(key, pins.clone());
        pins
    }
}

fn is_bga_ball(pin: &str, rows: &[&str], cols: u32) -> bool {
    let pin = pin.trim().to_ascii_uppercase();
    let split = pin.find(|c: char| c.is_ascii_digit());
    let Some(split) = split else { return false };
    let (row, col) = pin.split_at(split);
    if !rows.contains(&row) {
        return false;
    }
    matches!(col.parse::<u32>(), Ok(n) if (1..=cols).contains(&n)) && !col.starts_with('0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_strings() {
        let d = Device::nexys2_500k();
        assert_eq!(d.ise_part(), "xc3s500e-fg320-4");
        assert_eq!(d.xst_part(), "xc3s500e-4-fg320");
        assert_eq!(d.yosys_family(), Some("xc3se"));
    }

    #[test]
    fn fg320_pins() {
        let d = Device::nexys2_500k();
        for ok in ["B8", "j14", "V18", "A1"] {
            assert_eq!(d.is_valid_pin(ok), Some(true), "{ok}");
        }
        for bad in ["P1x", "I3", "W1", "A19", "A0", "A01", "B", "8", "P"] {
            assert_eq!(d.is_valid_pin(bad), Some(false), "{bad}");
        }
    }
}
