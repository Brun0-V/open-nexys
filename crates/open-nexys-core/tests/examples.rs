//! The example projects bundled with the program (the repository's `examples/`), each
//! compiled from its sources and run on the emulated board. They need Yosys (with the
//! GHDL plugin) on the PATH, which CI has not: `cargo test --test examples -- --ignored`.
//!
//! With `OPEN_NEXYS_SCREENSHOTS=<dir>`, the VGA pictures are written there (.ppm).

// Colours are written RRR_GGG_BB, as the VGA port's bits are grouped.
#![allow(clippy::unusual_byte_groupings)]

use open_nexys_core::emulate::{digit_char, from_project, Emulator, Frame, Inputs, Module, VgaStatus};
use open_nexys_core::project::Project;

const MS: u64 = 50_000;

fn example(name: &str) -> Emulator {
    let path = format!("{}/../../examples/{name}/nexys.toml", env!("CARGO_MANIFEST_DIR"));
    let project = Project::load(std::path::Path::new(&path)).unwrap();
    let analysis = project.analyze();
    assert!(!analysis.has_errors(), "{name}: {:?}", analysis.diagnostics);
    let top = analysis.top.unwrap();
    from_project(&project, &Default::default(), &top, &Default::default(), &mut |_| {}).unwrap()
}

fn leds(f: &Frame) -> u8 {
    f.leds.iter().enumerate().fold(0, |a, (i, &b)| a | ((b > 0.5) as u8) << i)
}

/// The four digits, AN3 first (' ' for one never lit).
fn display(f: &Frame) -> String {
    f.digits.iter().rev().map(|d| d.as_ref().map(digit_char).unwrap_or(' ')).collect()
}

/// The colour the monitor shows for an 8-bit RRRGGGBB value.
fn rgb(c: u8) -> [u8; 3] {
    let k = |v: u8, max: f32| (v as f32 / max * 255.0).round() as u8;
    [k(c >> 5, 7.0), k(c >> 2 & 7, 7.0), k(c & 3, 3.0)]
}

/// A 640 x 480 picture: the pixel at (x, y) of 640 x 480 (the screen keeps 320 x 240).
fn pixel(f: &Frame, x: usize, y: usize) -> [u8; 3] {
    assert!(matches!(f.vga_status, VgaStatus::Mode { name: "640x480", .. }), "{:?}", f.vga_status);
    f.vga.as_ref().expect("a picture").rgb[y / 2 * 320 + x / 2]
}

fn screenshot(f: &Frame, name: &str) {
    let Some(dir) = std::env::var_os("OPEN_NEXYS_SCREENSHOTS") else { return };
    let s = f.vga.as_ref().unwrap();
    let mut data = b"P6\n320 240\n255\n".to_vec();
    data.extend(s.rgb.iter().flatten());
    std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ppm")), data).unwrap();
}

#[test]
#[ignore = "needs Yosys"]
fn blinky_counts() {
    let mut emu = example("blinky");
    let f = emu.run(10 * MS, Inputs::default());
    assert_eq!(leds(&f), 0);
    emu.run(700 * MS, Inputs::default());
    let f = emu.run(MS, Inputs::default());
    assert_eq!(leds(&f), 2, "two steps of 0.34 s");
    let f = emu.run(MS, Inputs { buttons: 1, ..Default::default() });
    assert_eq!(leds(&f), 0, "BTN0 clears the count");
}

#[test]
#[ignore = "needs Yosys"]
fn pong_plays() {
    let mut emu = example("pong");
    assert!(emu.drives_vga());
    // Frames of 16.8 ms: the first shows the ball in the middle, both paddles.
    let frame = 840_000;
    let f = emu.run(2 * frame, Inputs::default());
    screenshot(&f, "pong");
    assert_eq!(pixel(&f, 320, 240), rgb(0xff), "the ball");
    assert_eq!(pixel(&f, 20, 240), rgb(0b111_111_00), "the left paddle");
    assert_eq!(pixel(&f, 620, 240), rgb(0b000_111_11), "the right paddle");
    assert_eq!(pixel(&f, 100, 100), rgb(0b000_000_01), "the background");
    assert_eq!(pixel(&f, 320, 8), rgb(0b010_010_01), "the net");
    assert_eq!(display(&f), "0000");

    // BTN3 moves the left paddle up, 5 pixels a frame.
    let f = emu.run(20 * frame, Inputs { buttons: 1 << 3, ..Default::default() });
    assert_ne!(pixel(&f, 20, 260), rgb(0b111_111_00), "the paddle left y = 260");
    assert_eq!(pixel(&f, 20, 150), rgb(0b111_111_00), "and is at y = 150");

    // After a second's wait, the ball goes right, 3 pixels a frame.
    let f = emu.run(60 * frame, Inputs::default());
    screenshot(&f, "pong-moving");
    assert_ne!(pixel(&f, 320, 240), rgb(0xff), "the ball left the middle");
    let row = (0..640).step_by(2).find(|&x| (150..330).step_by(2).any(|y| pixel(&f, x, y) == rgb(0xff)));
    assert!(row.is_some_and(|x| x > 330), "the ball went right: {row:?}");

    // With SW0 up the right paddle follows the ball and sends it back: no point scored,
    // the ball going left.
    let cpu = Inputs { switches: 1, ..Default::default() };
    emu.run(130 * frame, cpu);
    let ball = |f: &Frame| -> Option<usize> {
        (0..640).step_by(2).find(|&x| (0..480).step_by(2).any(|y| pixel(f, x, y) == rgb(0xff)))
    };
    let a = ball(&emu.run(frame, cpu));
    let b = ball(&emu.run(4 * frame, cpu));
    screenshot(&emu.run(frame, cpu), "pong-returned");
    assert!(matches!((a, b), (Some(a), Some(b)) if b < a), "the ball came back: {a:?} -> {b:?}");
    assert_eq!(display(&emu.run(frame, cpu)), "0000");
}

#[test]
#[ignore = "needs Yosys"]
fn vga_patterns_draws() {
    let mut emu = example("vga_patterns");
    let frame = 840_000;
    let sw = |s: u8| Inputs { switches: s, ..Default::default() };

    let f = emu.run(2 * frame, sw(0));
    screenshot(&f, "vga-bars");
    let bars = [0xff, 0b111_111_00, 0b000_111_11, 0b000_111_00, 0b111_000_11, 0b111_000_00, 0b000_000_11, 0];
    for (i, c) in bars.iter().enumerate() {
        assert_eq!(pixel(&f, i * 80 + 40, 200), rgb(*c), "bar {i}");
    }
    assert_eq!(pixel(&f, 40, 440), rgb(0), "the grey ramp starts black");
    assert_eq!(pixel(&f, 600, 440), rgb(0xff), "and ends white");

    let f = emu.run(2 * frame, sw(1));
    screenshot(&f, "vga-256");
    for (cx, cy) in [(0, 0), (5, 3), (15, 15), (9, 12)] {
        assert_eq!(pixel(&f, cx * 40 + 20, cy * 30 + 14), rgb((cy << 4 | cx) as u8), "cell {cx}, {cy}");
    }

    let f = emu.run(2 * frame, sw(2));
    assert_eq!(pixel(&f, 10, 10), rgb(0b001_001_01));
    assert_eq!(pixel(&f, 40, 10), rgb(0xff));

    let f = emu.run(2 * frame, sw(0x83));
    screenshot(&f, "vga-stripes");
    assert_eq!(leds(&f), 0x83);
    let reds = (0..240)
        .flat_map(|y| (0..320).map(move |x| (x, y)))
        .filter(|&(x, y)| f.vga.as_ref().unwrap().rgb[y * 320 + x] == rgb(0b111_000_00));
    assert!(reds.count() > 200, "the bouncing square");
}

#[test]
#[ignore = "needs Yosys"]
fn pmod_keypad_reads_keys() {
    let mut emu = example("pmod_keypad");
    let m = emu.suggested_modules();
    assert_eq!(m[0], [Module::Kypd, Module::None], "a keypad on JA");
    emu.set_modules(m);
    let key = |row: usize, col: usize| Inputs { pmod: [1 << (row * 4 + col), 0, 0, 0], ..Default::default() };

    let f = emu.run(20 * MS, Inputs::default());
    assert_eq!(display(&f), "    ");
    // '5', then 'A', then '0': each held, then let go.
    for (k, shown) in [(key(1, 1), "   5"), (key(0, 3), "  5A"), (key(3, 0), " 5A0")] {
        let f = emu.run(20 * MS, k);
        assert!(leds(&f) & 0x80 != 0, "LD7: a key held");
        let f = emu.run(20 * MS, Inputs::default());
        assert_eq!(display(&f), shown);
        assert_eq!(leds(&f), u8::from_str_radix(&shown[3..], 16).unwrap(), "the last key on the LEDs");
    }
    emu.run(5 * MS, Inputs { buttons: 1, ..Default::default() });
    emu.run(60 * MS, Inputs::default());
    let f = emu.run(20 * MS, Inputs::default());
    assert_eq!(display(&f), "    ", "BTN0 clears");
}

#[test]
#[ignore = "needs Yosys"]
fn pmod_signal_generator_makes_waves() {
    let mut emu = example("pmod_signal_generator");
    let m = emu.suggested_modules();
    assert_eq!(m[0][0], Module::Enc, "the knob on JA");
    assert_eq!(m[1][0], Module::Da2, "the DACs on JB");
    emu.set_modules(m);

    let f = emu.run(10 * MS, Inputs::default());
    assert_eq!(display(&f), "   1");
    assert_eq!(leds(&f), 1, "sine");

    // Four detents clockwise (8 ms each): 5 kHz.
    emu.turn_encoder(0, 0, 4);
    let f = emu.run(60 * MS, Inputs::default());
    assert_eq!(f.encoders[0][0], 4);
    assert_eq!(display(&f), "   5");

    // One period (200 us) in steps of 4 us: the sine on A, the cosine on B.
    let wave = |emu: &mut Emulator, sw: u8| -> Vec<[f32; 2]> {
        (0..50).map(|_| emu.run(200, Inputs { switches: sw, ..Default::default() }).da2[1][0]).collect()
    };
    let span = |v: &[[f32; 2]], ch: usize| {
        let it = || v.iter().map(|s| s[ch]);
        (it().fold(f32::MAX, f32::min), it().fold(f32::MIN, f32::max))
    };
    let v = wave(&mut emu, 0);
    for ch in 0..2 {
        let (lo, hi) = span(&v, ch);
        assert!(lo < 0.1 && hi > 3.1, "channel {ch}: {lo} .. {hi} V");
    }
    // The square wave: only the two ends.
    emu.run(MS, Inputs { switches: 3, ..Default::default() });
    let v = wave(&mut emu, 3);
    assert!(v.iter().all(|s| s[0] < 0.01 || s[0] > 3.29), "{v:?}");
    assert!(v.iter().any(|s| s[0] < 0.01) && v.iter().any(|s| s[0] > 3.29));

    // Counterclockwise with the switch up: steps of 10, down to 1.
    emu.turn_encoder(0, 0, -2);
    let f = emu.run(60 * MS, Inputs { pmod: [1 << 3, 0, 0, 0], ..Default::default() });
    assert_eq!(display(&f), "   1");
    emu.turn_encoder(0, 0, 3);
    let f = emu.run(60 * MS, Inputs { pmod: [1 << 3, 0, 0, 0], ..Default::default() });
    assert_eq!(display(&f), "  31");
}
