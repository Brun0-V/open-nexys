//! End-to-end tests of the open flow on committed Yosys netlists (CI has no Yosys).
//!
//! Each design is packed, placed, routed and turned into a bitstream; the flow's own
//! self-check rebuilds the circuit from the configuration bits and simulates it against
//! the netlist. The bitstream is then re-parsed with Project Combine's (strict) parser and
//! re-encoded, which must reproduce it byte for byte.

use std::collections::HashMap;
use std::sync::OnceLock;

use open_nexys_fabric::{Fabric, bit_payload, pnr, write};

fn fabric() -> &'static Fabric {
    static F: OnceLock<Fabric> = OnceLock::new();
    F.get_or_init(|| Fabric::load().expect("database loads"))
}

fn pins(ucf: &str) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut pins = HashMap::new();
    let mut pulls = HashMap::new();
    let text: String = ucf.lines().map(|l| l.split('#').next().unwrap()).collect::<Vec<_>>().join(" ");
    for stmt in text.split(';') {
        let t: Vec<&str> = stmt.split_whitespace().collect();
        if t.len() >= 5 && t[0] == "NET" && t[2] == "LOC" {
            pins.insert(t[1].trim_matches('"').to_string(), t[4].trim_matches('"').to_string());
        }
        if t.len() >= 3 && t[0] == "NET" && t.contains(&"PULLUP") {
            pulls.insert(t[1].trim_matches('"').to_string(), "PULLUP".to_string());
        }
    }
    (pins, pulls)
}

/// The flow builds a ~300 MB routing graph; run one flow at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static M: std::sync::Mutex<()> = std::sync::Mutex::new(());
    M.lock().unwrap_or_else(|e| e.into_inner())
}

fn build(name: &str, sim_cycles: usize) -> pnr::Output {
    let _g = serial();
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/designs/");
    let json = std::fs::read_to_string(format!("{dir}{name}.json")).unwrap();
    let ucf = std::fs::read_to_string(format!("{dir}{name}.ucf")).unwrap();
    let (pins, pulls) = pins(&ucf);
    let opts = pnr::Options { sim_cycles, pulls, ..Default::default() };
    pnr::run(fabric(), &json, Some(name), &pins, &opts, &mut |_| {}).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn reparse(bit: &[u8]) {
    let (part, payload) = bit_payload(bit).unwrap();
    assert_eq!(part, "3s500efg320");
    let (_, chip) = fabric().device("xc3s500e").unwrap();
    let edev = chip.expand_grid(&fabric().db.int);
    // Panics on any unexpected packet; CRC errors are reported by the parser.
    let bs = edev.parse_bitstream(payload, None);
    assert_eq!(write::encode(&bs), payload, "re-encoding must be byte-identical");
}

#[test]
fn blinky_open_flow() {
    let out = build("blinky", 500);
    assert_eq!(out.summary.ffs, 32);
    assert_eq!(out.pins["clk"], "B8");
    reparse(&out.bit);
    check_layout(&out);
}

/// The layout view's data: everything on the grid, every net drawn as one connected tree.
fn check_layout(out: &pnr::Output) {
    use pnr::layout::SiteKind;
    let l = &out.layout;
    l.check().unwrap();
    assert_eq!((l.cols, l.rows), (36, 48), "XC3S500E interconnect grid");
    assert_eq!(l.tiles.iter().filter(|t| t.kind == SiteKind::Bram).count(), 20);
    assert!(l.tiles.iter().filter(|t| t.kind == SiteKind::Bram).all(|t| t.h == 4));
    let slices = l.cells.iter().filter(|c| c.kind == SiteKind::Clb).count();
    assert_eq!(slices, out.summary.slices);
    let ios: Vec<_> = l.cells.iter().filter(|c| c.kind == SiteKind::Io).collect();
    assert_eq!(ios.len(), out.summary.ios);
    assert!(ios.iter().any(|c| c.name == "clk" && c.pin.as_deref() == Some("B8")));
    assert_eq!(l.nets.len(), out.summary.nets);
    for n in &l.nets {
        // Union-find over the segment end points: a routed tree has one component.
        let pts: Vec<(i32, i32)> = n.segments.iter().flat_map(|s| [(s[0], s[1]), (s[2], s[3])]).collect();
        let mut parent: HashMap<(i32, i32), (i32, i32)> = pts.iter().map(|&p| (p, p)).collect();
        fn find(p: &mut HashMap<(i32, i32), (i32, i32)>, x: (i32, i32)) -> (i32, i32) {
            let mut r = x;
            while p[&r] != r {
                r = p[&r];
            }
            r
        }
        for s in &n.segments {
            let (a, b) = (find(&mut parent, (s[0], s[1])), find(&mut parent, (s[2], s[3])));
            parent.insert(a, b);
        }
        let roots: std::collections::HashSet<_> = pts.iter().map(|&p| find(&mut parent, p)).collect();
        assert!(roots.len() <= 1, "net {} is drawn in {} pieces", n.name, roots.len());
    }
    let json = serde_json::to_string(l).unwrap();
    let back: pnr::layout::Layout = serde_json::from_str(&json).unwrap();
    assert_eq!(back.nets.len(), l.nets.len());
}

#[test]
fn stress_open_flow() {
    // Outputs change every cycle here, so the self-check is meaningful.
    let out = build("stress", 2000);
    assert_eq!(out.summary.ios, 23);
    reparse(&out.bit);
}

#[test]
fn arith_open_flow() {
    // Carry chains (adder), block RAM, a combinational multiplier, dual-port LUT RAM.
    let out = build("arith", 2000);
    assert_eq!(out.summary.brams, 1);
    assert_eq!(out.summary.mults, 1);
    check_layout(&out);
    let t = out.summary.timing.as_ref().expect("timing estimate");
    assert!(t.worst_ns > 2.0 && t.worst_ns < 40.0, "{t:?}");
    reparse(&out.bit);
}

#[test]
fn compare_open_flow() {
    // `p < x` comparators: carry-outs leaving the chain through XB/YB, and a first MUXCY
    // whose data input competes with the constant carry-in for BX.
    let out = build("compare", 3000);
    assert_eq!(out.summary.ios, 17);
    reparse(&out.bit);
}

#[test]
fn memio_open_flow() {
    // 16/32/64-deep LUT RAMs, SRL16E, a registered MULT18X18SIO, a dual-port block RAM
    // with initial contents, a tristate output and two bidirectional pins.
    let out = build("memio", 2000);
    assert_eq!(out.summary.brams, 1);
    assert_eq!(out.summary.ios, 32);
    reparse(&out.bit);
}

#[test]
fn clkgen_open_flow() {
    // DCM (CLKFX = 50 MHz x 3 / 2) driving a global clock buffer.
    let out = build("clkgen", 1000);
    assert_eq!(out.summary.dcms, 1);
    assert_eq!(out.summary.bufgs, 1);
    reparse(&out.bit);
}

#[test]
fn io_standards_from_options() {
    let _g = serial();
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/designs/");
    let json = std::fs::read_to_string(format!("{dir}blinky.json")).unwrap();
    let (pins, _) = pins(&std::fs::read_to_string(format!("{dir}blinky.ucf")).unwrap());
    let mut opts = pnr::Options::default();
    opts.iostd
        .insert("led<*>".into(), pnr::io::IoStd { standard: "LVCMOS33".into(), drive: Some(8), fast: true });
    pnr::run(fabric(), &json, Some("blinky"), &pins, &opts, &mut |_| {}).expect("LVCMOS33 8 mA fast");
    opts.iostd.insert(
        "led<*>".into(),
        pnr::io::IoStd { standard: "LVCMOS18".into(), drive: Some(16), fast: false },
    );
    let err = pnr::run(fabric(), &json, Some("blinky"), &pins, &opts, &mut |_| {})
        .err()
        .expect("no 16 mA on LVCMOS18");
    assert!(err.contains("DRIVE"), "{err}");
}

#[test]
fn reports_missing_pin() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/designs/");
    let json = std::fs::read_to_string(format!("{dir}blinky.json")).unwrap();
    let (mut pins, _) = pins(&std::fs::read_to_string(format!("{dir}blinky.ucf")).unwrap());
    pins.remove("led<3>");
    let _g = serial();
    let err = pnr::run(fabric(), &json, None, &pins, &Default::default(), &mut |_| {}).err().unwrap();
    assert!(err.contains("led<3>") && err.contains("LOC"), "{err}");
}

#[test]
fn rejects_non_clock_pin_for_clock() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/designs/");
    let json = std::fs::read_to_string(format!("{dir}blinky.json")).unwrap();
    let (mut pins, _) = pins(&std::fs::read_to_string(format!("{dir}blinky.ucf")).unwrap());
    pins.insert("clk".into(), "L15".into());
    let _g = serial();
    let err = pnr::run(fabric(), &json, None, &pins, &Default::default(), &mut |_| {}).err().unwrap();
    assert!(err.contains("global clock pin"), "{err}");
}

#[test]
fn startup_clock_rewrite_roundtrips() {
    let out = build("blinky", 0);
    let cclk = open_nexys_fabric::set_startup_clock(&out.bit, "CCLK").unwrap();
    assert_ne!(cclk, out.bit);
    reparse(&cclk);
    let (_, payload) = bit_payload(&cclk).unwrap();
    let (_, chip) = fabric().device("xc3s500e").unwrap();
    let edev = chip.expand_grid(&fabric().db.int);
    let bs = edev.parse_bitstream(payload, None);
    // ISE writes COR = 0x31e5 for a CCLK start-up with these options.
    assert_eq!(bs.regs[&open_nexys_fabric::virtex2::bitstream::Reg::Cor0], 0x31e5);
    let back = open_nexys_fabric::set_startup_clock(&cclk, "JTAGCLK").unwrap();
    assert_eq!(back, out.bit, "JTAG -> CCLK -> JTAG must be lossless");
}
