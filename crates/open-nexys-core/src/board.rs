//! What is wired to the FPGA on the Digilent Nexys 2: every on-board resource and the
//! package pin it sits on, named as in Digilent's master UCF.
//!
//! The 500K and 1200K boards are identical except for LD4..LD7, which the 1200K board
//! wires to other pins (E16, P16, E4, P4 instead of E17, P15, F4, R4).

use crate::device::Device;

/// Which way a resource can be used from the FPGA's side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    /// Only read by the FPGA (oscillators, switches, buttons, serial RX). Most of these sit
    /// on input-only balls, so an output placed there fails to build.
    Input,
    /// Driven by the FPGA (LEDs, display, VGA, serial TX).
    Output,
    /// Either way (Pmod connectors, PS/2).
    Bidir,
}

/// One board resource (a single wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resource {
    /// Group shown in the planner, e.g. `LEDs`.
    pub group: &'static str,
    /// Net name as Digilent's master UCF spells it, e.g. `led<1>`.
    pub name: &'static str,
    /// What is printed on the board, e.g. `LD1`.
    pub label: &'static str,
    pub kind: ResourceKind,
    /// Package pin on the 500K board.
    loc_500k: &'static str,
    /// Package pin on the 1200K board, when it differs.
    loc_1200k: Option<&'static str>,
}

impl Resource {
    /// The pin this resource is wired to on the board that carries `device`.
    pub fn loc(&self, device: &Device) -> &'static str {
        match self.loc_1200k {
            Some(l) if is_1200k(device) => l,
            _ => self.loc_500k,
        }
    }

    /// Family name and bit: `led<3>` -> (`led`, Some(3)).
    pub fn family(&self) -> (&'static str, Option<i64>) {
        crate::ucf::split_bus_name(self.name)
    }
}

fn is_1200k(device: &Device) -> bool {
    device.part.eq_ignore_ascii_case("xc3s1200e")
}

/// Board name for the status line.
pub const BOARD_NAME: &str = "Digilent Nexys 2";

/// Groups in display order.
pub const GROUPS: &[&str] = &[
    "Clock",
    "LEDs",
    "Switches",
    "Buttons",
    "7-segment display",
    "VGA",
    "Serial port",
    "PS/2",
    "Pmod JA",
    "Pmod JB",
    "Pmod JC",
    "Pmod JD",
];

macro_rules! r {
    ($g:expr, $n:expr, $l:expr, $k:ident, $loc:expr) => {
        Resource { group: $g, name: $n, label: $l, kind: ResourceKind::$k, loc_500k: $loc, loc_1200k: None }
    };
    ($g:expr, $n:expr, $l:expr, $k:ident, $loc:expr, $loc12:expr) => {
        Resource {
            group: $g,
            name: $n,
            label: $l,
            kind: ResourceKind::$k,
            loc_500k: $loc,
            loc_1200k: Some($loc12),
        }
    };
}

const CLK: &str = "Clock";
const LED: &str = "LEDs";
const SW: &str = "Switches";
const BTN: &str = "Buttons";
const SEG: &str = "7-segment display";
const VGA: &str = "VGA";
const UART: &str = "Serial port";
const PS2: &str = "PS/2";

/// Every Nexys 2 resource, in display order.
pub static NEXYS2: &[Resource] = &[
    r!(CLK, "clk", "50 MHz oscillator", Input, "B8"),
    r!(CLK, "clk1", "Oscillator socket", Input, "U9"),
    r!(LED, "led<0>", "LD0", Output, "J14"),
    r!(LED, "led<1>", "LD1", Output, "J15"),
    r!(LED, "led<2>", "LD2", Output, "K15"),
    r!(LED, "led<3>", "LD3", Output, "K14"),
    r!(LED, "led<4>", "LD4", Output, "E17", "E16"),
    r!(LED, "led<5>", "LD5", Output, "P15", "P16"),
    r!(LED, "led<6>", "LD6", Output, "F4", "E4"),
    r!(LED, "led<7>", "LD7", Output, "R4", "P4"),
    r!(SW, "sw<0>", "SW0", Input, "G18"),
    r!(SW, "sw<1>", "SW1", Input, "H18"),
    r!(SW, "sw<2>", "SW2", Input, "K18"),
    r!(SW, "sw<3>", "SW3", Input, "K17"),
    r!(SW, "sw<4>", "SW4", Input, "L14"),
    r!(SW, "sw<5>", "SW5", Input, "L13"),
    r!(SW, "sw<6>", "SW6", Input, "N17"),
    r!(SW, "sw<7>", "SW7", Input, "R17"),
    r!(BTN, "btn<0>", "BTN0", Input, "B18"),
    r!(BTN, "btn<1>", "BTN1", Input, "D18"),
    r!(BTN, "btn<2>", "BTN2", Input, "E18"),
    r!(BTN, "btn<3>", "BTN3", Input, "H13"),
    r!(SEG, "seg<0>", "CA", Output, "L18"),
    r!(SEG, "seg<1>", "CB", Output, "F18"),
    r!(SEG, "seg<2>", "CC", Output, "D17"),
    r!(SEG, "seg<3>", "CD", Output, "D16"),
    r!(SEG, "seg<4>", "CE", Output, "G14"),
    r!(SEG, "seg<5>", "CF", Output, "J17"),
    r!(SEG, "seg<6>", "CG", Output, "H14"),
    r!(SEG, "dp", "DP", Output, "C17"),
    r!(SEG, "an<0>", "AN0", Output, "F17"),
    r!(SEG, "an<1>", "AN1", Output, "H17"),
    r!(SEG, "an<2>", "AN2", Output, "C18"),
    r!(SEG, "an<3>", "AN3", Output, "F15"),
    r!(VGA, "vgaRed<0>", "RED0", Output, "R9"),
    r!(VGA, "vgaRed<1>", "RED1", Output, "T8"),
    r!(VGA, "vgaRed<2>", "RED2", Output, "R8"),
    r!(VGA, "vgaGreen<0>", "GRN0", Output, "N8"),
    r!(VGA, "vgaGreen<1>", "GRN1", Output, "P8"),
    r!(VGA, "vgaGreen<2>", "GRN2", Output, "P6"),
    r!(VGA, "vgaBlue<1>", "BLU1", Output, "U5"),
    r!(VGA, "vgaBlue<2>", "BLU2", Output, "U4"),
    r!(VGA, "Hsync", "HS", Output, "T4"),
    r!(VGA, "Vsync", "VS", Output, "U3"),
    r!(UART, "RsRx", "RS-232 RXD", Input, "U6"),
    r!(UART, "RsTx", "RS-232 TXD", Output, "P9"),
    r!(PS2, "PS2C", "PS/2 clock", Bidir, "R12"),
    r!(PS2, "PS2D", "PS/2 data", Bidir, "P11"),
    r!("Pmod JA", "JA<0>", "JA1", Bidir, "L15"),
    r!("Pmod JA", "JA<1>", "JA2", Bidir, "K12"),
    r!("Pmod JA", "JA<2>", "JA3", Bidir, "L17"),
    r!("Pmod JA", "JA<3>", "JA4", Bidir, "M15"),
    r!("Pmod JA", "JA<4>", "JA7", Bidir, "K13"),
    r!("Pmod JA", "JA<5>", "JA8", Bidir, "L16"),
    r!("Pmod JA", "JA<6>", "JA9", Bidir, "M14"),
    r!("Pmod JA", "JA<7>", "JA10", Bidir, "M16"),
    r!("Pmod JB", "JB<0>", "JB1", Bidir, "M13"),
    r!("Pmod JB", "JB<1>", "JB2", Bidir, "R18"),
    r!("Pmod JB", "JB<2>", "JB3", Bidir, "R15"),
    r!("Pmod JB", "JB<3>", "JB4", Bidir, "T17"),
    r!("Pmod JB", "JB<4>", "JB7", Bidir, "P17"),
    r!("Pmod JB", "JB<5>", "JB8", Bidir, "R16"),
    r!("Pmod JB", "JB<6>", "JB9", Bidir, "T18"),
    r!("Pmod JB", "JB<7>", "JB10", Bidir, "U18"),
    r!("Pmod JC", "JC<0>", "JC1", Bidir, "G15"),
    r!("Pmod JC", "JC<1>", "JC2", Bidir, "J16"),
    r!("Pmod JC", "JC<2>", "JC3", Bidir, "G13"),
    r!("Pmod JC", "JC<3>", "JC4", Bidir, "H16"),
    r!("Pmod JC", "JC<4>", "JC7", Bidir, "H15"),
    r!("Pmod JC", "JC<5>", "JC8", Bidir, "F14"),
    r!("Pmod JC", "JC<6>", "JC9", Bidir, "G16"),
    r!("Pmod JC", "JC<7>", "JC10", Bidir, "J12"),
    // JD7..JD10 share their pins with LD3..LD0.
    r!("Pmod JD", "JD<0>", "JD1", Bidir, "J13"),
    r!("Pmod JD", "JD<1>", "JD2", Bidir, "M18"),
    r!("Pmod JD", "JD<2>", "JD3", Bidir, "N18"),
    r!("Pmod JD", "JD<3>", "JD4", Bidir, "P18"),
    r!("Pmod JD", "JD<4>", "JD7 (LD3)", Bidir, "K14"),
    r!("Pmod JD", "JD<5>", "JD8 (LD2)", Bidir, "K15"),
    r!("Pmod JD", "JD<6>", "JD9 (LD1)", Bidir, "J15"),
    r!("Pmod JD", "JD<7>", "JD10 (LD0)", Bidir, "J14"),
];

/// The resources wired to `loc` on the board for `device` (two for pins shared by a Pmod
/// and an LED), case-insensitively.
pub fn at_loc<'a>(device: &'a Device, loc: &'a str) -> impl Iterator<Item = &'static Resource> + 'a {
    NEXYS2.iter().filter(move |r| r.loc(device).eq_ignore_ascii_case(loc.trim()))
}

/// The resource called `name` (`led<1>`, `LED(1)`, ...), case-insensitively.
pub fn by_name(name: &str) -> Option<&'static Resource> {
    let (base, index) = crate::ucf::split_bus_name(name.trim());
    NEXYS2.iter().find(|r| {
        let (b, i) = r.family();
        b.eq_ignore_ascii_case(base) && i == index
    })
}

/// The members of a family (`led`, `vgaBlue`, ...), ascending by bit.
pub fn family(name: &str) -> Vec<&'static Resource> {
    NEXYS2.iter().filter(|r| r.family().0.eq_ignore_ascii_case(name)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn pins_are_valid_and_unique_except_shared_jd() {
        for dev in [Device::nexys2_500k(), Device::nexys2_1200k()] {
            let mut seen = HashSet::new();
            for r in NEXYS2 {
                let loc = r.loc(&dev);
                assert_eq!(dev.is_valid_pin(loc), Some(true), "{} {loc}", r.name);
                if !r.name.starts_with("JD<") || r.family().1.unwrap() < 4 {
                    assert!(seen.insert(loc), "{} reuses {loc}", r.name);
                }
            }
        }
    }

    #[test]
    fn lookups() {
        let d5 = Device::nexys2_500k();
        let d12 = Device::nexys2_1200k();
        assert_eq!(by_name("LED(4)").unwrap().loc(&d5), "E17");
        assert_eq!(by_name("led<4>").unwrap().loc(&d12), "E16");
        assert_eq!(by_name("led<0>").unwrap().loc(&d12), "J14");
        let names: Vec<_> = at_loc(&d5, "j14").map(|r| r.name).collect();
        assert_eq!(names, ["led<0>", "JD<7>"]);
        assert_eq!(family("vgaBlue").len(), 2);
        assert_eq!(family("clk").len(), 1);
    }
}
