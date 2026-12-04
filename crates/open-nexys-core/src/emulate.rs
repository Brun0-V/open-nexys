//! Board emulator: run a built `.bit` on a model of the Nexys 2's switches, buttons, LEDs
//! and seven-segment display.
//!
//! Two engines run the design one 50 MHz clock cycle at a time:
//! * the design's sources ([`Emulator::from_netlist`]): Yosys's word-level netlist,
//!   compiled ([`open_nexys_wordsim`], after Silinx's compiled simulator); fast, the one
//!   the GUI uses when it can. The UCF says which ports are on which pins.
//! * the bitstream ([`Emulator::load`]): the fabric crate rebuilds the configured logic
//!   from the configuration bits ([`open_nexys_fabric::pnr::gatesim`]) and steps it gate by
//!   gate. Because the board's controls are found by package pin, no UCF is needed and any
//!   Nexys 2 bitstream works, ours or ISE's.
//!
//! What the eye sees is computed over a window of cycles, as on the real board:
//! * an LED's brightness is the fraction of cycles it was on (a PWM'd LED looks dim);
//! * a digit of the multiplexed display shows, for each segment, the fraction of the
//!   cycles its anode was on during which the segment was on too. A digit whose anode was
//!   never on in the window keeps what it showed last (persistence of vision).
//!
//! The bitstream's model is the fabric simulator's: one clock, every flip-flop ticks every
//! cycle, asynchronous set/reset acts like synchronous, DCM outputs are not followed. The
//! netlist's has clocks made by the logic, asynchronous resets and latches; no DCMs either.

use std::path::Path;

use open_nexys_fabric::pnr::gatesim::{pad_bel, Circuit, Out3, Session, Turbo, TurboStats};
use open_nexys_fabric::{bit_payload, device_for_part, graph::RoutingGraph, Fabric};
use open_nexys_wordsim::Sim;

/// The board's oscillator on B8.
pub const CLOCK_HZ: u64 = 50_000_000;

/// The package pins of the Nexys 2's user controls and displays (Digilent's master UCF).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    /// `"Nexys 2 500K"` or `"Nexys 2 1200K"`.
    pub name: &'static str,
    /// SW0..SW7: up = 1.
    pub switches: [&'static str; 8],
    /// BTN0..BTN3: pressed = 1.
    pub buttons: [&'static str; 4],
    /// LD0..LD7: on when driven 1.
    pub leds: [&'static str; 8],
    /// Cathodes CA..CG: a segment is lit when driven 0.
    pub segments: [&'static str; 7],
    /// Cathode DP.
    pub dp: &'static str,
    /// AN0..AN3 (AN0 the rightmost digit): a digit is on when driven 0.
    pub anodes: [&'static str; 4],
}

impl Board {
    /// The board for a die: LD4..LD7 are on other pins on the 1200K.
    pub fn nexys2(device: &str) -> Board {
        let big = device.eq_ignore_ascii_case("xc3s1200e");
        Board {
            name: if big { "Nexys 2 1200K" } else { "Nexys 2 500K" },
            switches: ["G18", "H18", "K18", "K17", "L14", "L13", "N17", "R17"],
            buttons: ["B18", "D18", "E18", "H13"],
            leds: if big {
                ["J14", "J15", "K15", "K14", "E16", "P16", "E4", "P4"]
            } else {
                ["J14", "J15", "K15", "K14", "E17", "P15", "F4", "R4"]
            },
            segments: ["L18", "F18", "D17", "D16", "G14", "J17", "H14"],
            dp: "C17",
            anodes: ["F17", "H17", "C18", "F15"],
        }
    }

    /// Input pins in the circuit's input order: SW0..SW7, then BTN0..BTN3.
    fn input_pins(&self) -> Vec<(String, &'static str)> {
        let sw = self.switches.iter().enumerate().map(|(i, p)| (format!("SW{i}"), *p));
        let btn = self.buttons.iter().enumerate().map(|(i, p)| (format!("BTN{i}"), *p));
        sw.chain(btn).collect()
    }

    /// Output pins in the circuit's output order: LD0..LD7, CA..CG, DP, AN0..AN3.
    fn output_pins(&self) -> Vec<(String, &'static str)> {
        let led = self.leds.iter().enumerate().map(|(i, p)| (format!("LD{i}"), *p));
        let seg = self.segments.iter().zip("ABCDEFG".chars()).map(|(p, c)| (format!("C{c}"), *p));
        let an = self.anodes.iter().enumerate().map(|(i, p)| (format!("AN{i}"), *p));
        led.chain(seg).chain([("DP".to_string(), self.dp)]).chain(an).collect()
    }
}

/// The controls' positions: bit `i` is SW`i` / BTN`i`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Inputs {
    pub switches: u8,
    pub buttons: u8,
}

/// One digit of the display, each value a brightness in 0..=1.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Digit {
    /// Segments a..g.
    pub segments: [f32; 7],
    pub dp: f32,
}

/// What the board shows over a window of cycles.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    /// LD0..LD7 brightness, 0..=1.
    pub leds: [f32; 8],
    /// AN0..AN3 (AN0 the rightmost). `None`: the digit has never been on.
    pub digits: [Option<Digit>; 4],
    /// Cycles in the window.
    pub cycles: u64,
}

/// What runs the design.
enum Engine {
    /// The bitstream, gate by gate.
    Gates {
        circuit: Box<Circuit>,
        session: Box<Session>,
        /// Skips the stretches where only fast counter bits change (`None`: every cycle).
        turbo: Option<Box<Turbo>>,
    },
    /// The netlist, compiled.
    Words { sim: Box<Sim>, map: Box<PortMap> },
}

/// Where the board's controls and displays are in the design's ports.
struct PortMap {
    /// Per switch and button (SW0..SW7, BTN0..BTN3): the (input, bit)s on its pin.
    inputs: Vec<Vec<(usize, u8)>>,
    /// The watch terms ([`open_nexys_wordsim::Options::watch`]) of LD0..LD7 on, AN0..AN3
    /// on, and each anode's CA..CG, DP on (`None`: a pin the design does not drive).
    terms: Vec<Option<usize>>,
}

/// A running board.
pub struct Emulator {
    pub board: Board,
    engine: Engine,
    cycle: u64,
    digits: [Option<Digit>; 4],
    /// Package pins the design reads that are not switches or buttons (they read 0).
    pub unmodeled: Vec<String>,
}

impl std::fmt::Debug for Emulator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Emulator").field("board", &self.board).field("cycle", &self.cycle).finish()
    }
}

/// Run a project's sources (see [`Emulator::from_netlist`]): Yosys writes the netlist (a
/// few seconds), read with the project's UCF.
pub fn from_project(
    project: &crate::project::Project,
    tools: &crate::backend::ToolPaths,
    top: &str,
    cancel: &crate::runner::CancelToken,
    events: &mut dyn FnMut(crate::backend::BuildEvent),
) -> Result<Emulator, String> {
    let ucf = project.constraints.as_ref().ok_or("the project has no UCF to say where its ports are")?;
    let ucf = std::fs::read_to_string(ucf).map_err(|e| format!("{}: {e}", ucf.display()))?;
    let json = crate::backend::open::OpenBackend::new(tools.clone())
        .export_emulation(project, top, cancel, events)
        .map_err(|e| match e {
            crate::backend::BuildError::StageFailed { errors, .. } if !errors.is_empty() => {
                format!("Yosys: {}", errors.join("; "))
            }
            e => e.to_string(),
        })?;
    let json = std::fs::read_to_string(&json).map_err(|e| format!("{}: {e}", json.display()))?;
    Emulator::from_netlist(&json, top, &ucf_pins(&ucf), &project.device.part)
}

/// The package pins of a UCF's ports: (port, index) → pin, names lower-cased.
pub fn ucf_pins(ucf: &str) -> Vec<(String, Option<i64>, String)> {
    let (file, _) = crate::ucf::parse(ucf);
    file.nets()
        .filter_map(|n| {
            let pin = n.loc()?.to_ascii_uppercase();
            let (base, idx) = n.base_and_index();
            Some((base.to_ascii_lowercase(), idx, pin))
        })
        .collect()
}

/// Switches and buttons, the circuit's first inputs.
const BOARD_INPUTS: usize = 12;
const LEDS: usize = 0;
const SEGS: usize = 8;
const DP: usize = 15;
const ANODES: usize = 16;

impl Emulator {
    /// Load a `.bit` file (takes a few seconds: the device's routing graph is built).
    pub fn load(bit: &Path) -> Result<Self, String> {
        let data = std::fs::read(bit).map_err(|e| format!("{}: {e}", bit.display()))?;
        Self::from_bytes(&data)
    }

    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        let fabric = Fabric::load().map_err(|e| e.to_string())?;
        let (part, payload) = bit_payload(data).map_err(|e| e.to_string())?;
        // A raw .bin has no header: assume the 500K.
        let device = if part.is_empty() {
            "xc3s500e".to_string()
        } else {
            device_for_part(&fabric, &part).ok_or_else(|| format!("unsupported part {part}"))?
        };
        if !matches!(device.as_str(), "xc3s500e" | "xc3s1200e")
            || !part.is_empty() && !part.ends_with("fg320")
        {
            return Err(format!(
                "this bitstream is for {part}, not a Nexys 2 (XC3S500E or XC3S1200E, FG320)"
            ));
        }
        let board = Board::nexys2(&device);
        let (_, chip) = fabric.device(&device).map_err(|e| e.to_string())?;
        let edev = chip.expand_grid(&fabric.db.int);
        let graph = RoutingGraph::build(&edev);
        let bs = edev.parse_bitstream(payload, None);
        let bels = |pins: Vec<(String, &str)>| {
            pins.into_iter()
                .map(|(name, pin)| pad_bel(&fabric, &edev, &device, "fg320", pin).map(|b| (name, b)))
                .collect::<Result<Vec<_>, String>>()
        };
        // Every other user pin is an input too, held at 0: a design may read the expansion
        // connectors (or anything else the board model does not show).
        let mut inputs = bels(board.input_pins())?;
        let bond = fabric.device(&device).map_err(|e| e.to_string())?.0.bonds.get("fg320").map(|(_, b)| *b);
        let mut others: Vec<&String> =
            bond.map(|b| fabric.db.bonds[b].pins.keys().collect()).unwrap_or_default();
        others.sort();
        for pin in others {
            let pin = pin.to_ascii_uppercase();
            if board.input_pins().iter().any(|(_, p)| *p == pin) {
                continue;
            }
            if let Ok(bel) = pad_bel(&fabric, &edev, &device, "fg320", &pin) {
                inputs.push((pin, bel));
            }
        }
        let circuit = Circuit::extract(&edev, &graph, &bs, &inputs, &bels(board.output_pins())?)?;
        let unmodeled = (BOARD_INPUTS..inputs.len())
            .filter(|&i| circuit.reads_input(i))
            .map(|i| inputs[i].0.clone())
            .collect();
        let session = Box::new(circuit.session());
        let turbo = Some(Box::new(Turbo::new(&circuit)));
        let engine = Engine::Gates { circuit: Box::new(circuit), session, turbo };
        Ok(Emulator { board, engine, cycle: 0, digits: [None; 4], unmodeled })
    }

    /// Run the design's sources: Yosys's netlist of `top` (written after
    /// [`open_nexys_wordsim::yosys_commands`]), its ports on the pins `pins` gives
    /// ([`ucf_pins`]), on the Nexys 2 with this die (`xc3s500e` or `xc3s1200e`).
    pub fn from_netlist(
        json: &str,
        top: &str,
        pins: &[(String, Option<i64>, String)],
        device: &str,
    ) -> Result<Self, String> {
        let board = Board::nexys2(device);
        let clock = pins.iter().find(|(_, _, pin)| pin == "B8").map(|(port, _, _)| port.clone());
        let lower = |s: &str| s.to_ascii_lowercase();
        // The clock's port name as the netlist spells it.
        // A first look (interpreted): the ports' names, the clock's as spelled there.
        let probe =
            Sim::new(json, top, &open_nexys_wordsim::Options { interpret: true, ..Default::default() })?;
        let p = probe.program();
        let clock = clock.and_then(|c| p.inputs.iter().find(|q| lower(&q.name) == c)).map(|q| q.name.clone());
        let bit_on = |ports: &[open_nexys_wordsim::program::Port], pin: &str| -> Vec<(usize, u8)> {
            pins.iter()
                .filter(|(_, _, p)| p == pin)
                .filter_map(|(port, idx, _)| {
                    let i = ports.iter().position(|p| lower(&p.name) == *port)?;
                    Some((i, ports[i].bit(*idx)?))
                })
                .collect()
        };
        let inputs: Vec<Vec<(usize, u8)>> =
            board.input_pins().iter().map(|(_, pin)| bit_on(&p.inputs, pin)).collect();
        // The board's outputs as (port name, bit).
        let outs: Vec<Option<(String, u8)>> = board
            .output_pins()
            .iter()
            .map(|(_, pin)| bit_on(&p.outputs, pin).first().map(|&(i, b)| (p.outputs[i].name.clone(), b)))
            .collect();
        // Inputs on other pins (or none) read 0.
        let mut unmodeled = vec![];
        for port in &p.inputs {
            if Some(port.slot) == p.clock && clock.as_deref().is_none_or(|c| c == port.name) {
                continue;
            }
            let on_board = (0..port.w)
                .all(|b| inputs.iter().flatten().any(|&(i, bit)| p.inputs[i].name == port.name && bit == b));
            if !on_board && clock.as_deref() != Some(port.name.as_str()) {
                unmodeled.push(port.name.clone());
            }
        }
        // What the eye sees, counted by the compiled code: each LED on (1), each anode on
        // (0), each segment on (0) while its anode is.
        let mut watch = vec![];
        let mut terms = vec![];
        let mut term = |parts: Vec<Option<(String, u8, bool)>>| {
            terms.push(parts.iter().all(Option::is_some).then(|| {
                watch.push(parts.into_iter().flatten().collect());
                watch.len() - 1
            }));
        };
        let at = |i: usize, level: bool| outs[i].clone().map(|(n, b)| (n, b, level));
        for i in 0..8 {
            term(vec![at(LEDS + i, true)]);
        }
        for d in 0..4 {
            term(vec![at(ANODES + d, false)]);
        }
        for d in 0..4 {
            for k in 0..8 {
                term(vec![at(ANODES + d, false), at(SEGS + k, false)]);
            }
        }
        let opts = open_nexys_wordsim::Options { clock, watch, ..Default::default() };
        let sim = Sim::new(json, top, &opts)?;
        let map = Box::new(PortMap { inputs, terms });
        Ok(Emulator {
            board,
            engine: Engine::Words { sim: Box::new(sim), map },
            cycle: 0,
            digits: [None; 4],
            unmodeled,
        })
    }

    /// Which engine runs the design: `"netlist"` or `"bitstream"`.
    pub fn engine(&self) -> &'static str {
        match self.engine {
            Engine::Gates { .. } => "bitstream",
            Engine::Words { .. } => "netlist",
        }
    }

    /// Cycles run since loading or the last [`Emulator::reset`].
    pub fn cycle(&self) -> u64 {
        self.cycle
    }

    /// Simulated time in seconds.
    pub fn seconds(&self) -> f64 {
        self.cycle as f64 / CLOCK_HZ as f64
    }

    /// Logic nodes and flip-flops (bitstream), or operations and registers (netlist).
    pub fn stats(&self) -> (usize, usize) {
        match &self.engine {
            Engine::Gates { circuit, .. } => circuit.stats(),
            Engine::Words { sim, .. } => (sim.program().stats.ops, sim.program().stats.registers),
        }
    }

    /// Like pressing PROG: every register back to its initial value.
    pub fn reset(&mut self) {
        match &mut self.engine {
            Engine::Gates { circuit, session, .. } => **session = circuit.session(),
            Engine::Words { sim, .. } => {
                // (It settled once already: it settles again.)
                let _ = sim.reset();
            }
        }
        self.cycle = 0;
        self.digits = [None; 4];
    }

    /// Skip repeated stretches of cycles (bitstream; on by default; the results are the same
    /// either way). `window`: cycles watched before choosing what to skip (`None`: the default).
    pub fn set_turbo(&mut self, on: bool, window: Option<u64>) {
        if let Engine::Gates { circuit, turbo, .. } = &mut self.engine {
            *turbo = on.then(|| {
                Box::new(match window {
                    Some(w) => Turbo::with_window(circuit, w),
                    None => Turbo::new(circuit),
                })
            });
        }
    }

    /// How much skipping helps this design (`None`: turned off, or the netlist engine).
    pub fn turbo_stats(&self) -> Option<TurboStats> {
        match &self.engine {
            Engine::Gates { turbo, .. } => turbo.as_ref().map(|t| t.stats()),
            Engine::Words { .. } => None,
        }
    }

    /// Run `cycles` clock cycles with the controls held at `inputs`.
    pub fn run(&mut self, cycles: u64, inputs: Inputs) -> Frame {
        self.run_inner(cycles, inputs, false)
    }

    /// Like [`Emulator::run`], but a skipped stretch may run past `cycles` (by up to about
    /// a million cycles, 20 ms): for live display, where the frame says how long it ran.
    pub fn run_about(&mut self, cycles: u64, inputs: Inputs) -> Frame {
        self.run_inner(cycles, inputs, true)
    }

    fn run_inner(&mut self, cycles: u64, inputs: Inputs, overshoot: bool) -> Frame {
        let level =
            |i: usize| if i < 8 { inputs.switches >> i & 1 == 1 } else { inputs.buttons >> (i - 8) & 1 == 1 };
        let mut led_on = [0u64; 8];
        let mut an_on = [0u64; 4];
        let mut seg_on = [[0u64; 8]; 4];
        let mut add = |o: &[Out3], n: u64| {
            for (i, c) in led_on.iter_mut().enumerate() {
                *c += n * (o[LEDS + i] == Out3::One) as u64;
            }
            for d in 0..4 {
                if o[ANODES + d] == Out3::Zero {
                    an_on[d] += n;
                    for s in 0..8 {
                        seg_on[d][s] += n * (o[SEGS + s] == Out3::Zero) as u64;
                    }
                }
            }
        };
        let cycles = match &mut self.engine {
            Engine::Gates { circuit, session, turbo } => {
                for (i, v) in session.ins[..BOARD_INPUTS].iter_mut().enumerate() {
                    *v = level(i);
                }
                match turbo {
                    Some(t) => t.run(circuit, session, cycles, overshoot, &mut add),
                    None => {
                        for _ in 0..cycles {
                            circuit.eval(session);
                            add(&session.outs, 1);
                            circuit.step_edge(session);
                        }
                        cycles
                    }
                }
            }
            Engine::Words { sim, map } => {
                let mut vals: Vec<u64> = vec![0; sim.program().inputs.len()];
                for (i, bits) in map.inputs.iter().enumerate() {
                    for &(port, bit) in bits {
                        vals[port] |= (level(i) as u64) << bit;
                    }
                }
                for (i, v) in vals.into_iter().enumerate() {
                    sim.set_input(i, v);
                }
                // (An error, a design that does not settle: it stops.)
                let _ = sim.run(cycles);
                let counts = sim.take_counts();
                let n = |t: usize| map.terms[t].map_or(0, |k| counts[k]);
                for (i, c) in led_on.iter_mut().enumerate() {
                    *c = n(i);
                }
                for d in 0..4 {
                    an_on[d] = n(8 + d);
                    for (k, c) in seg_on[d].iter_mut().enumerate() {
                        *c = n(12 + d * 8 + k);
                    }
                }
                cycles
            }
        };
        self.cycle += cycles;
        let frac = |n: u64, of: u64| if of == 0 { 0.0 } else { n as f32 / of as f32 };
        for d in 0..4 {
            if an_on[d] > 0 {
                let s = seg_on[d];
                let mut digit = Digit { dp: frac(s[DP - SEGS], an_on[d]), ..Default::default() };
                for (k, v) in digit.segments.iter_mut().enumerate() {
                    *v = frac(s[k], an_on[d]);
                }
                self.digits[d] = Some(digit);
            }
        }
        Frame { leds: led_on.map(|n| frac(n, cycles)), digits: self.digits, cycles }
    }
}

/// The character a lit pattern shows, for text output ('?' when it is no digit or letter).
pub fn digit_char(d: &Digit) -> char {
    let bits = d.segments.iter().enumerate().fold(0u8, |a, (i, &v)| a | ((v >= 0.5) as u8) << i);
    const GLYPHS: [(u8, char); 23] = [
        (0x3f, '0'),
        (0x06, '1'),
        (0x5b, '2'),
        (0x4f, '3'),
        (0x66, '4'),
        (0x6d, '5'),
        (0x7d, '6'),
        (0x07, '7'),
        (0x7f, '8'),
        (0x6f, '9'),
        (0x77, 'A'),
        (0x7c, 'b'),
        (0x39, 'C'),
        (0x5e, 'd'),
        (0x79, 'E'),
        (0x71, 'F'),
        (0x00, ' '),
        (0x40, '-'),
        (0x76, 'H'),
        (0x38, 'L'),
        (0x73, 'P'),
        (0x3e, 'U'),
        (0x27, '7'),
    ];
    GLYPHS.iter().find(|(b, _)| *b == bits).map(|(_, c)| *c).unwrap_or('?')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boards_differ_only_in_the_upper_leds() {
        let (a, b) = (Board::nexys2("xc3s500e"), Board::nexys2("XC3S1200E"));
        assert_eq!(a.leds[..4], b.leds[..4]);
        assert_ne!(a.leds[4..], b.leds[4..]);
        assert_eq!((a.switches, a.buttons, a.anodes), (b.switches, b.buttons, b.anodes));
        assert_eq!(b.name, "Nexys 2 1200K");
    }

    #[test]
    fn pin_orders_match_the_output_indexes() {
        let b = Board::nexys2("xc3s500e");
        let outs = b.output_pins();
        assert_eq!(outs.len(), 20);
        assert_eq!(outs[LEDS], ("LD0".to_string(), "J14"));
        assert_eq!(outs[SEGS], ("CA".to_string(), "L18"));
        assert_eq!(outs[DP], ("DP".to_string(), "C17"));
        assert_eq!(outs[ANODES + 3], ("AN3".to_string(), "F15"));
        assert_eq!(b.input_pins()[8], ("BTN0".to_string(), "B18"));
    }

    #[test]
    fn reads_seven_segment_glyphs() {
        let mut d = Digit::default();
        for i in [0, 1, 2, 3, 4, 5] {
            d.segments[i] = 1.0;
        }
        assert_eq!(digit_char(&d), '0');
        d.segments = [0.0, 0.9, 0.9, 0.0, 0.0, 0.0, 0.0];
        assert_eq!(digit_char(&d), '1');
        d.segments = [0.2; 7];
        assert_eq!(digit_char(&d), ' ');
    }
}
