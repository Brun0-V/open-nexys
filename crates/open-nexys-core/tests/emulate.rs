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
    let f = emu.run(2 * 65536, Inputs { switches: 0x40, buttons: 0, ..Default::default() });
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
    let f = emu.run(65536, Inputs { switches: 0xa5, buttons: 1, ..Default::default() });
    assert_eq!(shown(&f), "12A5");
    // A short window that lights only AN1 keeps what the others showed.
    emu.run(65536 - emu.cycle() % 65536 + 16384 + 100, Inputs::default());
    let f = emu.run(1000, Inputs::default());
    assert_eq!(shown(&f), "1234");
    emu.reset();
    assert_eq!(emu.cycle(), 0);
    assert_eq!(shown(&emu.run(10, Inputs::default())), "___4");
}

/// Skipping stretches must not change a single frame: the same runs with it on (choosing
/// what to skip after a short profile) and off, inputs changing between runs.
#[test]
fn skipping_gives_the_same_frames() {
    for name in ["compare", "sevenseg", "blinky"] {
        let bit = build(name);
        let mut fast = Emulator::from_bytes(&bit).unwrap();
        fast.set_turbo(true, Some(4096));
        let mut slow = Emulator::from_bytes(&bit).unwrap();
        slow.set_turbo(false, None);
        let steps: [(u64, u8, u8); 8] = [
            (1000, 0, 0),
            (70_000, 0, 0),
            (90_000, 0x40, 0),
            (150_000, 0xa5, 1),
            (200_000, 0xa5, 0),
            (37, 0x81, 0),
            (300_000, 0x81, 0),
            (250_000, 0x81, 0),
        ];
        for (i, &(n, switches, buttons)) in steps.iter().enumerate() {
            let inputs = Inputs { switches, buttons, ..Default::default() };
            let (a, b) = (fast.run(n, inputs), slow.run(n, inputs));
            assert_eq!(a, b, "{name}, run {i}");
            if i == 4 {
                fast.reset();
                slow.reset();
            }
        }
        let t = fast.turbo_stats().unwrap();
        eprintln!("{name}: {t:?}");
        assert!(t.skipped > t.stepped, "{name}: skipping never pays ({t:?})");
    }
}

/// Real time: a second of the board in well under a second here (release builds).
#[test]
#[ignore = "speed measurement"]
fn real_time() {
    for name in ["blinky", "sevenseg", "compare", "arith"] {
        let mut emu = Emulator::from_bytes(&build(name)).unwrap();
        let t = std::time::Instant::now();
        let mut cycles = 0;
        while cycles < 50_000_000 {
            cycles += emu
                .run_about(50_000_000 / 30, Inputs { switches: 0x5a, buttons: 0, ..Default::default() })
                .cycles;
        }
        let wall = t.elapsed().as_secs_f64();
        eprintln!(
            "{name}: 1 s of the board in {wall:.2} s ({:.1}x real time), {:?}",
            1.0 / wall,
            emu.turbo_stats()
        );
    }
}

#[test]
#[ignore = "speed measurement"]
fn speed() {
    for name in ["blinky", "stress", "memio", "arith"] {
        let mut emu = Emulator::from_bytes(&build(name)).unwrap();
        emu.run(1000, Inputs::default());
        let t = std::time::Instant::now();
        emu.run(2_000_000, Inputs { switches: 0x5a, buttons: 0, ..Default::default() });
        eprintln!("{name}: {:?} nodes/ffs, {:.2} M cycles/s", emu.stats(), 2.0 / t.elapsed().as_secs_f64());
    }
}

/// The netlist engine: Yosys's word-level netlist of the same sources (committed: CI has
/// no Yosys), its ports on the UCF's pins.
fn from_netlist(name: &str) -> Emulator {
    let dir = env!("CARGO_MANIFEST_DIR");
    let json = std::fs::read_to_string(format!("{dir}/tests/netlists/{name}.json")).unwrap();
    let ucf =
        std::fs::read_to_string(format!("{dir}/../open-nexys-fabric/tests/designs/{name}.ucf")).unwrap();
    let pins = open_nexys_core::emulate::ucf_pins(&ucf);
    Emulator::from_netlist(&json, name, &pins, "xc3s500e").unwrap()
}

/// Both engines run the same design to the same frames, cycle for cycle.
#[test]
fn netlist_and_bitstream_agree() {
    for name in ["compare", "sevenseg", "stress", "arith"] {
        let mut gates = Emulator::from_bytes(&build(name)).unwrap();
        gates.set_turbo(false, None);
        let mut words = from_netlist(name);
        assert_eq!(words.engine(), "netlist");
        let runs: [(u64, Inputs); 8] = [
            (1, Inputs::default()),
            (700, Inputs { switches: 0x5a, buttons: 0, ..Default::default() }),
            (3000, Inputs { switches: 0x5a, buttons: 1, ..Default::default() }),
            (513, Inputs { switches: 0x13, buttons: 2, ..Default::default() }),
            (2000, Inputs { switches: 0xff, buttons: 4, ..Default::default() }),
            (17, Inputs { switches: 0x80, buttons: 7, ..Default::default() }),
            (5000, Inputs { switches: 0x01, buttons: 0, ..Default::default() }),
            (999, Inputs { switches: 0x3c, buttons: 3, ..Default::default() }),
        ];
        for (k, &(n, inputs)) in runs.iter().enumerate() {
            let a = gates.run(n, inputs);
            let b = words.run(n, inputs);
            assert_eq!(a, b, "{name}, run {k}");
        }
        gates.reset();
        words.reset();
        let a = gates.run(4096, Inputs { switches: 0x21, buttons: 0, ..Default::default() });
        let b = words.run(4096, Inputs { switches: 0x21, buttons: 0, ..Default::default() });
        assert_eq!(a, b, "{name} after reset");
    }
}

/// The netlist engine on longer runs: the display multiplexes, and real speed.
#[test]
fn netlist_display() {
    let mut emu = from_netlist("sevenseg");
    let f = emu.run(1000, Inputs::default());
    assert_eq!(shown(&f), "___4");
    let t = std::time::Instant::now();
    let f = emu.run(10_000_000, Inputs::default());
    eprintln!("sevenseg: {:.2}x real time", 0.2 / t.elapsed().as_secs_f64());
    assert_eq!(shown(&f), "1234");
    let f = emu.run(65536, Inputs { switches: 0xa5, buttons: 1, ..Default::default() });
    assert_eq!(shown(&f), "12A5");
}

/// How fast the netlist engine runs each design (`--ignored --nocapture`).
#[test]
#[ignore]
fn netlist_real_time() {
    for name in ["compare", "sevenseg", "stress", "arith"] {
        let mut emu = from_netlist(name);
        let t = std::time::Instant::now();
        for _ in 0..50 {
            emu.run_about(1_000_000, Inputs { switches: 0x5a, buttons: 0, ..Default::default() });
        }
        eprintln!("{name}: {:.2}x real time", 1.0 / t.elapsed().as_secs_f64());
    }
}
