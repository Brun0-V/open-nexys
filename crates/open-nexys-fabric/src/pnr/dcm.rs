//! Spartan-3E DCM (`DCM_SP` / `DCM`) configuration.
//!
//! The encoding follows Project Combine's description of the Spartan-3E DCM
//! (`re/xilinx/ise-hammer/src/virtex2/dcm_s3e.rs`): a placed DCM always carries a base
//! setting (duty-cycle correction on, CLKDV divide-by-2, fixed register defaults), and
//! the library attributes map onto individual fields (`CLKFX_MULTIPLY - 1`, CLKDV
//! counters, output enables, frequency modes).

use super::netlist::{Bit, Cell};
use super::pack::{Av, Item, ItemKind, Sig};

/// Outputs of the DCM bel, in the order of the library primitive.
pub const DLL_OUTPUTS: [&str; 7] = ["CLK0", "CLK90", "CLK180", "CLK270", "CLK2X", "CLK2X180", "CLKDV"];
pub const DFS_OUTPUTS: [&str; 2] = ["CLKFX", "CLKFX180"];

fn bitvec(len: usize, ones: &[usize]) -> Vec<bool> {
    let mut v = vec![false; len];
    for &i in ones {
        v[i] = true;
    }
    v
}

/// Base setting of an S3E DCM (what ISE writes for a DCM with no attributes set).
pub fn base_attrs() -> Vec<(String, Av)> {
    vec![
        ("S3E_DUTY_CYCLE_CORRECTION".into(), Av::Bool(true)),
        ("CLKDV_COUNT_MAX".into(), Av::Bits(1)),
        ("CLKDV_COUNT_FALL".into(), Av::Bits(0)),
        ("CLKDV_COUNT_FALL_2".into(), Av::Bits(0)),
        ("CLKDV_PHASE_FALL".into(), Av::Bits(0)),
        ("CLKDV_MODE".into(), Av::Enum("INT")),
        ("UNK_PERIOD_NOT_HF".into(), Av::Bool(true)),
        ("S3E_REG_INTERFACE".into(), Av::Vec(bitvec(16, &[9, 10, 13]))),
        ("S3E_REG_DFS_S".into(), Av::Vec(bitvec(76, &[17, 21, 32, 33, 37, 41, 43, 45, 52, 64, 68]))),
        ("S3E_REG_DLL_S".into(), Av::Vec(bitvec(32, &[0, 6]))),
    ]
}

/// VREG settings written to the DCM tile that owns the voltage regulator of a DCM pair.
pub fn vreg_attrs() -> Vec<(String, Av)> {
    vec![
        // bits![0, 1, 0, 1]: bit 1 and bit 3 set.
        ("S3E_VBG_SEL".into(), Av::Vec(bitvec(4, &[1, 3]))),
        ("S3E_REG_VREG".into(), Av::Vec(bitvec(20, &[0, 6]))),
    ]
}

fn bool_param(c: &Cell, name: &str, default: bool) -> bool {
    match c.param_str(name) {
        Some(s) if s == "TRUE" || s == "1" => true,
        Some(s) if s == "FALSE" || s == "0" => false,
        Some(s) if s.chars().all(|c| c == '0' || c == '1') => s.contains('1'),
        _ => default,
    }
}

fn int_param(c: &Cell, name: &str, default: i64) -> i64 {
    match c.param_str(name) {
        // Yosys writes integers as 32-bit binary strings.
        Some(s) if s.len() >= 8 && s.chars().all(|ch| ch == '0' || ch == '1') => {
            i64::from_str_radix(&s, 2).unwrap_or(default)
        }
        Some(s) => s.parse::<i64>().unwrap_or(default),
        None => default,
    }
}

/// Real-valued generics arrive either as text ("20.0") or, from GHDL, as IEEE doubles.
fn real_param(c: &Cell, name: &str) -> Option<f64> {
    let s = c.params_raw.get(name)?;
    let t = s.trim();
    if let Ok(v) = t.parse::<f64>() {
        return Some(v);
    }
    if t.len() == 64 && t.chars().all(|ch| ch == '0' || ch == '1') {
        return u64::from_str_radix(t, 2).ok().map(f64::from_bits);
    }
    c.param_str(name)?.parse().ok()
}

/// `used(net)`: whether anything reads the net (GHDL connects `open` outputs to dangling
/// nets).
pub fn pack_dcm(c: &Cell, used: &dyn Fn(u32) -> bool) -> Result<Item, String> {
    let mut it = Item {
        name: c.name.clone(),
        kind: ItemKind::Dcm,
        attrs: base_attrs(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        ffs: Vec::new(),
        luts: 0,
    };
    let set = |it: &mut Item, n: &str, v: Av| {
        if let Some(a) = it.attrs.iter_mut().find(|(x, _)| x == n) {
            a.1 = v;
        } else {
            it.attrs.push((n.to_string(), v));
        }
    };
    let sig = |b: Bit| match b {
        Bit::Net(n) => Some(Sig::Net(n)),
        Bit::Const(v) => Some(Sig::Const(v)),
        Bit::Undef => None,
    };
    match sig(c.pin("CLKIN")) {
        Some(Sig::Net(n)) => it.inputs.push(("CLKIN".into(), Sig::Net(n))),
        _ => return Err(format!("{}: CLKIN is not connected to a clock", c.name)),
    }
    let has_fb = matches!(c.pin("CLKFB"), Bit::Net(_));
    let fb_mode = c.param_str("CLK_FEEDBACK").unwrap_or_else(|| "1X".into());
    if has_fb && fb_mode != "NONE" {
        it.inputs.push(("CLKFB".into(), sig(c.pin("CLKFB")).unwrap()));
    }
    it.inputs.push(("RST".into(), sig(c.pin("RST")).unwrap_or(Sig::Const(false))));
    for pin in ["PSEN", "PSINCDEC"] {
        match sig(c.pin(pin)) {
            Some(Sig::Net(_)) => {
                return Err(format!(
                    "{}: dynamic phase shift ({pin}) is not supported by the open backend",
                    c.name
                ));
            }
            _ => it.inputs.push((pin.into(), Sig::Const(false))),
        }
    }

    let mut used_dll = false;
    let mut used_dfs = false;
    for o in DLL_OUTPUTS.iter().chain(DFS_OUTPUTS.iter()).chain(["LOCKED"].iter()) {
        if let Bit::Net(n) = c.pin(o) {
            if !used(n) {
                continue;
            }
            it.outputs.push((o.to_string(), n));
            if DLL_OUTPUTS.contains(o) {
                used_dll = true;
                set(&mut it, &format!("OUT_{o}_ENABLE"), Av::Bool(true));
            } else if DFS_OUTPUTS.contains(o) {
                used_dfs = true;
            }
        }
    }
    if matches!(c.pin("STATUS"), Bit::Net(_)) || c.pins("STATUS").iter().any(|b| matches!(b, Bit::Net(_))) {
        // STATUS bits are diagnostics; leave them unconnected rather than guess.
    }
    if used_dfs {
        set(&mut it, "OUT_CLKFX_ENABLE", Av::Bool(true));
        set(&mut it, "DFS_ENABLE", Av::Bool(true));
        let m = int_param(c, "CLKFX_MULTIPLY", 4);
        let d = int_param(c, "CLKFX_DIVIDE", 1);
        if !(2..=32).contains(&m) || !(1..=32).contains(&d) {
            return Err(format!(
                "{}: CLKFX_MULTIPLY={m} / CLKFX_DIVIDE={d} is out of range (2..32 / 1..32)",
                c.name
            ));
        }
        set(&mut it, "S3E_CLKFX_MULTIPLY", Av::Bits((m - 1) as u64));
        set(&mut it, "S3E_CLKFX_DIVIDE", Av::Bits((d - 1) as u64));
    }
    if used_dll && it.inputs.iter().any(|(p, _)| p == "CLKFB") {
        set(&mut it, "DLL_ENABLE", Av::Bool(true));
        if used_dfs {
            set(&mut it, "DFS_FEEDBACK", Av::Bool(true));
        }
    }
    if used_dll && !it.inputs.iter().any(|(p, _)| p == "CLKFB") {
        return Err(format!(
            "{}: the CLK0/CLK90/.../CLKDV outputs need CLK_FEEDBACK and a CLKFB connection",
            c.name
        ));
    }
    if fb_mode == "2X" {
        set(&mut it, "CLK_FEEDBACK_2X", Av::Bool(true));
    }
    let freq = |c: &Cell, n: &str| -> Result<&'static str, String> {
        match c.param_str(n).as_deref() {
            None | Some("LOW") => Ok("LOW"),
            Some("HIGH") => Ok("HIGH"),
            Some(o) => Err(format!("{}: {n}={o} is not valid", c.name)),
        }
    };
    let dll_mode = freq(c, "DLL_FREQUENCY_MODE")?;
    set(&mut it, "DLL_FREQUENCY_MODE", Av::Enum(dll_mode));
    set(&mut it, "DFS_FREQUENCY_MODE", Av::Enum(freq(c, "DFS_FREQUENCY_MODE")?));
    if bool_param(c, "CLKIN_DIVIDE_BY_2", false) {
        set(&mut it, "CLKIN_DIVIDE_BY_2", Av::Bool(true));
    }
    if bool_param(c, "STARTUP_WAIT", false) {
        set(&mut it, "STARTUP_WAIT", Av::Bool(true));
    }
    if !bool_param(c, "DUTY_CYCLE_CORRECTION", true) {
        set(&mut it, "S3E_DUTY_CYCLE_CORRECTION", Av::Bool(false));
    }
    match c.param_str("CLKOUT_PHASE_SHIFT").as_deref() {
        None | Some("NONE") => {}
        Some(o) => {
            return Err(format!("{}: CLKOUT_PHASE_SHIFT={o} is not supported by the open backend", c.name));
        }
    }
    match c.param_str("DESKEW_ADJUST").as_deref() {
        None | Some("SYSTEM_SYNCHRONOUS") => {}
        Some(o) => return Err(format!("{}: DESKEW_ADJUST={o} is not supported by the open backend", c.name)),
    }
    // CLKDV divide.
    let dv = real_param(c, "CLKDV_DIVIDE").unwrap_or(2.0);
    let twice = (dv * 2.0).round() as i64;
    if (dv * 2.0 - twice as f64).abs() > 1e-6 || !(3..=32).contains(&twice) {
        return Err(format!("{}: CLKDV_DIVIDE={dv} is not supported", c.name));
    }
    if twice % 2 == 0 {
        let i = twice / 2;
        set(&mut it, "CLKDV_COUNT_MAX", Av::Bits((i - 1) as u64));
        set(&mut it, "CLKDV_COUNT_FALL", Av::Bits(((i - 1) / 2) as u64));
        set(&mut it, "CLKDV_PHASE_FALL", Av::Bits(((i % 2) * 2) as u64));
    } else {
        let i = twice / 2; // N.5 = i + 0.5
        if !(1..=7).contains(&i) {
            return Err(format!("{}: CLKDV_DIVIDE={dv} is not supported", c.name));
        }
        set(&mut it, "CLKDV_MODE", Av::Enum("HALF"));
        set(&mut it, "CLKDV_COUNT_MAX", Av::Bits((2 * i) as u64));
        if dll_mode == "LOW" {
            set(&mut it, "CLKDV_COUNT_FALL", Av::Bits((i / 2) as u64));
            set(&mut it, "CLKDV_COUNT_FALL_2", Av::Bits((3 * i / 2 + 1) as u64));
            set(&mut it, "CLKDV_PHASE_FALL", Av::Bits(((i % 2) * 2 + 1) as u64));
        } else {
            set(&mut it, "CLKDV_COUNT_FALL", Av::Bits(((i - 1) / 2) as u64));
            set(&mut it, "CLKDV_COUNT_FALL_2", Av::Bits(((3 * i + 1) / 2) as u64));
            set(&mut it, "CLKDV_PHASE_FALL", Av::Bits(((i % 2) * 2) as u64));
        }
    }
    // Input clock period: selects the DLL's frequency range.
    if let Some(period) = real_param(c, "CLKIN_PERIOD") {
        if period >= 5.0 {
            set(&mut it, "UNK_PERIOD_NOT_HF", Av::Bool(false));
        }
        if period >= 25.0 {
            set(&mut it, "UNK_PERIOD_LF", Av::Bits(0b11));
        }
        if period > 200.99 {
            return Err(format!("{}: CLKIN_PERIOD={period} ns is below the DCM's input range", c.name));
        }
    }
    Ok(it)
}
