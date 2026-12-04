//! The board emulator on bitstreams built by the open flow from committed netlists (CI has
//! no Yosys): PWM brightness on the LEDs, the multiplexed display, the buttons, reset.

use std::collections::HashMap;

use open_nexys_core::emulate::{digit_char, Emulator, Frame, Inputs};
use open_nexys_fabric::{pnr, Fabric};

/// The flow builds a ~300 MB routing graph; build one design at a time.
fn build(name: &str) -> Vec<u8> {
    static M: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = M.lock().unwrap_or_else(|e| e.into_inner());
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../open-nexys-fabric/tests/designs/");
    let json = std::fs::read_to_string(format!("{dir}{name}.json")).unwrap();
    let ucf = std::fs::read_to_string(format!("{dir}{name}.ucf")).unwrap();
    let mut pins = HashMap::new();
    for stmt in ucf.lines().map(|l| l.split('#').next().unwrap()).collect::<Vec<_>>().join(" ").split(';') {
        let t: Vec<&str> = stmt.split_whitespace().collect();
        if t.len() >= 5 && t[0] == "NET" && t[2] == "LOC" {
            pins.insert(t[1].trim_matches('"').to_string(), t[4].trim_matches('"').to_string());
        }
    }
    let fabric = Fabric::load().unwrap();
    let opts = pnr::Options { sim_cycles: 0, ..Default::default() };
    pnr::run(&fabric, &json, Some(name), &pins, &opts, &mut |_| {}).unwrap().bit
}

/// AN3..AN0 as text, left to right as on the board.
fn shown(f: &Frame) -> String {
    f.digits.iter().rev().map(|d| d.as_ref().map(digit_char).unwrap_or('_')).collect()
}

#[test]
fn pwm_leds_show_their_duty_cycle() {
    let mut emu = Emulator::from_bytes(&build("compare")).unwrap();
    assert_eq!(emu.board.name, "Nexys 2 500K");
    // Two full PWM periods (256 steps of 256 cycles).
    let t = std::time::Instant::now();
    let f = emu.run(2 * 65536, Inputs { switches: 0x40, buttons: 0 });
    eprintln!("{} cycles/s", (2.0 * 65536.0 / t.elapsed().as_secs_f64()) as u64);
    for (i, &b) in f.leds[..7].iter().enumerate() {
        let want = (i + 1) as f32 / 8.0;
        assert!((b - want).abs() < 0.01, "LD{i}: {b} (want {want})");
    }
    assert!((f.leds[7] - 0.25).abs() < 0.01, "LD7 follows SW: {}", f.leds[7]);
    assert_eq!(f.digits, [None; 4], "nothing drives the display");
    assert_eq!(emu.cycle(), 2 * 65536);
}

#[test]
fn multiplexed_display_buttons_and_persistence() {
    let mut emu = Emulator::from_bytes(&build("sevenseg")).unwrap();
    // The first 16384 cycles light AN0 alone; the others have never been on.
    let f = emu.run(1000, Inputs::default());
    assert_eq!(shown(&f), "___4");
    let f = emu.run(65536, Inputs::default());
    assert_eq!(shown(&f), "1234");
    let dp: Vec<f32> = f.digits.iter().map(|d| d.unwrap().dp).collect();
    assert_eq!(dp, [1.0, 0.0, 0.0, 0.0], "DP on AN0 only");
    // Holding BTN0 shows SW's nibbles on the right two digits.
    let f = emu.run(65536, Inputs { switches: 0xa5, buttons: 1 });
    assert_eq!(shown(&f), "12A5");
    // A short window that lights only AN1 keeps what the others showed.
    emu.run(65536 - emu.cycle() % 65536 + 16384 + 100, Inputs::default());
    let f = emu.run(1000, Inputs::default());
    assert_eq!(shown(&f), "1234");
    emu.reset();
    assert_eq!(emu.cycle(), 0);
    assert_eq!(shown(&emu.run(10, Inputs::default())), "___4");
}

#[test]
#[ignore = "speed measurement"]
fn speed() {
    for name in ["blinky", "stress", "memio", "arith"] {
        let mut emu = Emulator::from_bytes(&build(name)).unwrap();
        emu.run(1000, Inputs::default());
        let t = std::time::Instant::now();
        emu.run(2_000_000, Inputs { switches: 0x5a, buttons: 0 });
        eprintln!("{name}: {:?} nodes/ffs, {:.2} M cycles/s", emu.stats(), 2.0 / t.elapsed().as_secs_f64());
    }
}
