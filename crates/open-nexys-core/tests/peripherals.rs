//! The board's peripherals on two test designs (tests/designs/periph1.v, periph2.v; their
//! netlists are committed: CI has no Yosys): the VGA monitor, the PS/2 keyboard, Pmod
//! modules (keypad, encoder, LEDs, seven-segment display, DAC, switches, buttons), the scope.
//! The netlist engine runs both; the bitstream engine runs the first, built by the open flow.

use std::collections::HashMap;

use open_nexys_core::emulate::{
    digit_char, pmod, ps2, Emulator, Frame, Inputs, Module, Probe, ScopeRequest, VgaStatus, HSYNC, PMOD_OUT,
    PS2C,
};
use open_nexys_fabric::{pnr, Fabric};

fn design(name: &str) -> (String, String) {
    let dir = env!("CARGO_MANIFEST_DIR");
    let ucf = std::fs::read_to_string(format!("{dir}/tests/designs/{name}.ucf")).unwrap();
    (dir.to_string(), ucf)
}

fn from_netlist(name: &str) -> Emulator {
    let (dir, ucf) = design(name);
    let json = std::fs::read_to_string(format!("{dir}/tests/netlists/{name}.json")).unwrap();
    Emulator::from_netlist(&json, name, &open_nexys_core::emulate::ucf_pins(&ucf), "xc3s500e").unwrap()
}

fn from_bitstream(name: &str) -> Emulator {
    let (dir, ucf) = design(name);
    let json = std::fs::read_to_string(format!("{dir}/tests/designs/{name}.synth.json")).unwrap();
    let mut pins = HashMap::new();
    for (port, idx, pin) in open_nexys_core::emulate::ucf_pins(&ucf) {
        let net = match idx {
            Some(i) => format!("{port}<{i}>"),
            None => port,
        };
        pins.insert(net, pin);
    }
    let fabric = Fabric::load().unwrap();
    let opts = pnr::Options { sim_cycles: 0, ..Default::default() };
    let bit = pnr::run(&fabric, &json, Some(name), &pins, &opts, &mut |_| {}).unwrap().bit;
    Emulator::from_bytes(&bit).unwrap()
}

/// The pins of a Pmod row as a number (bit 0 its pin 1 or 7), from the frame's brightness.
fn pmod_row(f: &Frame, connector: usize, row: usize) -> u8 {
    (0..4).fold(0, |a, i| a | ((f.pmod[connector * 8 + row * 4 + i] > 0.5) as u8) << i)
}

fn leds(f: &Frame) -> u8 {
    f.leds.iter().enumerate().fold(0, |a, (i, &b)| a | ((b > 0.5) as u8) << i)
}

/// VGA bars, the keyboard, the keypad and the encoder on design 1.
fn periph1(emu: &mut Emulator) {
    let m = emu.suggested_modules();
    assert_eq!(m[0], [Module::Kypd, Module::None], "a keypad on JA");
    assert_eq!(m[2], [Module::Led, Module::Led], "LEDs on JC");
    let mut m = m;
    m[1] = [Module::Enc, Module::None];
    emu.set_modules(m);
    assert!(emu.drives_vga());

    // Three frames of 640 x 480 (16.8 ms each).
    let f = emu.run(3 * 840_000, Inputs::default());
    assert!(matches!(f.vga_status, VgaStatus::Mode { name: "640x480", .. }), "{:?}", f.vga_status);
    let s = f.vga.clone().expect("a picture");
    for (x, y) in [(0, 0), (31, 5), (32, 5), (100, 60), (319, 119), (10, 120), (200, 239)] {
        let k = ((x >> 5) & 7) ^ if y >= 120 { 7 } else { 0 };
        let want = [k >> 2 & 1, k >> 1 & 1, k & 1].map(|b| if b == 1 { 255 } else { 0 });
        assert_eq!(s.rgb[y * 320 + x], want, "pixel ({x}, {y})");
    }

    // The keyboard: an A pressed and released, the last byte on the LEDs.
    emu.ps2_send(&ps2::bytes(ps2::scancode("A").unwrap(), false));
    let f = emu.run(100_000, Inputs::default());
    assert_eq!(f.ps2_pending, 0);
    assert_eq!(leds(&f), 0x1c);
    emu.ps2_send(&ps2::bytes(ps2::scancode("A").unwrap(), true));
    let f = emu.run(200_000, Inputs::default());
    assert_eq!(leds(&f), 0x1c, "F0 1C: the last byte");

    // The keypad: 5 (row 2, column 2) held, then E (row 4, column 3).
    let key = |c: char| {
        let (r, k) = (0..16).map(|i| (i / 4, i % 4)).find(|&(r, k)| pmod::KEYS[r][k] == c).unwrap();
        1u16 << (r * 4 + k)
    };
    let held = |c: char| Inputs { pmod: [key(c), 0, 0, 0], ..Default::default() };
    emu.run(10_000, held('5'));
    assert_eq!(pmod_row(&emu.run(1000, held('5')), 2, 0), 0x5);
    emu.run(10_000, held('E'));
    assert_eq!(pmod_row(&emu.run(1000, held('E')), 2, 0), 0xe);
    emu.run(10_000, Inputs::default());
    assert_eq!(pmod_row(&emu.run(1000, Inputs::default()), 2, 0), 0xe, "the last key stays");

    // The encoder: three detents clockwise, then five back.
    emu.turn_encoder(1, 0, 3);
    emu.run(3 * 4 * pmod::ENC_STEP, Inputs::default());
    let f = emu.run(1000, Inputs::default());
    assert_eq!(f.encoders[1][0], 3);
    assert_eq!(pmod_row(&f, 2, 1), 3);
    emu.turn_encoder(1, 0, -5);
    emu.run(5 * 4 * pmod::ENC_STEP, Inputs::default());
    let f = emu.run(1000, Inputs::default());
    assert_eq!(f.encoders[1][0], -2);
    assert_eq!(pmod_row(&f, 2, 1), 14, "-2");

    // The scope on HSYNC and the keyboard's clock: HSYNC at 31.25 kHz, 12% low.
    emu.set_probes([Probe::Pin(HSYNC as u8), Probe::Pin(64 + PS2C as u8), Probe::Off, Probe::Off]);
    emu.ps2_send(&[0x29]);
    emu.run(200_000, Inputs::default());
    let req = ScopeRequest { span: 50_000, trigger: Some((0, false)), level: 0.5, at: 0.1, columns: 500 };
    let c = emu.scope_capture(&req);
    assert!(c.triggered);
    let (f, duty) = c.measures[0].unwrap();
    assert!((f - 31_250.0).abs() < 50.0, "{f}");
    assert!((duty - 0.88).abs() < 0.01, "{duty}");
    // Its trigger: HSYNC falls at 10% of the screen.
    let at = (c.columns.len() as f32 * 0.1) as usize;
    assert_eq!(c.columns[at - 2][0], (1.0, 1.0));
    // The pulse: 192 cycles, 100 a column.
    assert_eq!(c.columns[at][0], (0.0, 0.0));
    assert_eq!(c.columns[at + 1][0], (0.0, 1.0));
    assert_eq!(c.columns[at + 2][0], (1.0, 1.0));
    let req = ScopeRequest { span: 200_000, trigger: Some((1, false)), level: 0.5, at: 0.5, columns: 200 };
    let c = emu.scope_capture(&req);
    assert!(c.triggered, "the keyboard's clock fell");
    let (f, _) = c.measures[1].unwrap();
    assert!((f - 12_500.0).abs() < 100.0, "{f}");
}

#[test]
fn netlist_peripherals_1() {
    let mut emu = from_netlist("periph1");
    assert_eq!(emu.engine(), "netlist");
    assert_eq!(emu.output_port(PMOD_OUT), Some("col(3)"));
    periph1(&mut emu);
}

#[test]
fn bitstream_peripherals_1() {
    let mut emu = from_bitstream("periph1");
    assert_eq!(emu.engine(), "bitstream");
    periph1(&mut emu);
}

#[test]
fn netlist_peripherals_2() {
    let mut emu = from_netlist("periph2");
    let m = emu.suggested_modules();
    assert_eq!(m[0], [Module::Ssd, Module::None]);
    assert_eq!(m[1], [Module::Da2, Module::None]);
    assert_eq!(m[2], [Module::Swt, Module::Btn]);
    emu.set_modules(m);
    // PmodSSD: 1 on the right, 2 on the left.
    let f = emu.run(20_000, Inputs::default());
    let ssd: Vec<char> = f.ssd[0].iter().map(|d| d.as_ref().map(digit_char).unwrap_or('_')).collect();
    assert_eq!(ssd, ['1', '2']);
    // Switches and buttons on JC.
    let f = emu.run(100, Inputs { pmod: [0, 0, 0xa5, 0], ..Default::default() });
    assert_eq!(leds(&f), 0xa5);
    // The DAC's ramp: a word every 80 cycles.
    emu.set_probes([Probe::Da2(1, 0, 0), Probe::Da2(1, 0, 1), Probe::Off, Probe::Off]);
    let start = emu.cycle();
    let f = emu.run(80 * 1000, Inputs::default());
    let words = (emu.cycle() / 80) as u16;
    let a = f.da2[1][0][0];
    let want = (words - 1) as f32 * 3.3 / 4096.0;
    assert!((a - want).abs() < 0.01, "{a} {want}");
    assert!((f.da2[1][0][1] - (3.3 * (4095 - (words - 1)) as f32 / 4096.0)).abs() < 0.01);
    // On the scope: a rising ramp on A, a falling one on B.
    let req = ScopeRequest { span: 80 * 900, trigger: None, level: 0.5, at: 0.5, columns: 10 };
    let c = emu.scope_capture(&req);
    assert!(c.start >= start);
    assert!(c.columns[9][0].1 > c.columns[0][0].1);
    assert!(c.columns[9][1].1 < c.columns[0][1].1);
}

/// The peripherals cost little when nothing watches them; a VGA design runs (release builds,
/// `--ignored --nocapture`).
#[test]
#[ignore = "speed measurement"]
fn peripherals_speed() {
    let mut emu = from_netlist("periph1");
    let t = std::time::Instant::now();
    for _ in 0..30 {
        emu.run_about(50_000_000 / 30, Inputs::default());
    }
    eprintln!("periph1 (VGA traced): {:.2}x real time", 1.0 / t.elapsed().as_secs_f64());
}
