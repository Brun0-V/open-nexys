//! Board emulator: run a built `.bit` on a model of the Nexys 2's switches, buttons, LEDs
//! and seven-segment display.
//!
//! The bitstream itself is simulated, not the HDL: the fabric crate rebuilds the
//! configured logic from the configuration bits ([`open_nexys_fabric::pnr::gatesim`]) and
//! steps it one 50 MHz clock cycle at a time. Because the board's controls are found by
//! package pin, no UCF is needed and any Nexys 2 bitstream works, ours or ISE's.
//!
//! What the eye sees is computed over a window of cycles, as on the real board:
//! * an LED's brightness is the fraction of cycles it was on (a PWM'd LED looks dim);
//! * a digit of the multiplexed display shows, for each segment, the fraction of the
//!   cycles its anode was on during which the segment was on too. A digit whose anode was
//!   never on in the window keeps what it showed last (persistence of vision).
//!
//! The model is the fabric simulator's: one clock, every flip-flop ticks every cycle,
//! asynchronous set/reset acts like synchronous, DCM outputs are not followed.

use std::path::Path;

use open_nexys_fabric::pnr::gatesim::{pad_bel, Circuit, Out3, Session, Turbo, TurboStats};
use open_nexys_fabric::{bit_payload, device_for_part, graph::RoutingGraph, Fabric};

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

/// A running board.
pub struct Emulator {
    pub board: Board,
    circuit: Circuit,
    session: Session,
    /// Skips the stretches where only fast counter bits change (`None`: every cycle is run).
    turbo: Option<Turbo>,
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
        let session = circuit.session();
        let turbo = Some(Turbo::new(&circuit));
        Ok(Emulator { board, circuit, session, turbo, cycle: 0, digits: [None; 4], unmodeled })
    }

    /// Cycles run since loading or the last [`Emulator::reset`].
    pub fn cycle(&self) -> u64 {
        self.cycle
    }

    /// Simulated time in seconds.
    pub fn seconds(&self) -> f64 {
        self.cycle as f64 / CLOCK_HZ as f64
    }

    /// Logic nodes and flip-flops that drive the board's outputs.
    pub fn stats(&self) -> (usize, usize) {
        self.circuit.stats()
    }

    /// Like pressing PROG: every register back to its initial value.
    pub fn reset(&mut self) {
        self.session = self.circuit.session();
        self.cycle = 0;
        self.digits = [None; 4];
    }

    /// Skip repeated stretches of cycles (on by default; the results are the same either
    /// way). `window`: cycles watched before choosing what to skip (`None`: the default).
    pub fn set_turbo(&mut self, on: bool, window: Option<u64>) {
        self.turbo = on.then(|| match window {
            Some(w) => Turbo::with_window(&self.circuit, w),
            None => Turbo::new(&self.circuit),
        });
    }

    /// How much skipping helps this design (`None`: turned off).
    pub fn turbo_stats(&self) -> Option<TurboStats> {
        self.turbo.as_ref().map(|t| t.stats())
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
        for (i, v) in self.session.ins[..BOARD_INPUTS].iter_mut().enumerate() {
            *v = if i < 8 { inputs.switches >> i & 1 == 1 } else { inputs.buttons >> (i - 8) & 1 == 1 };
        }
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
        let cycles = match &mut self.turbo {
            Some(t) => t.run(&self.circuit, &mut self.session, cycles, overshoot, &mut add),
            None => {
                for _ in 0..cycles {
                    self.circuit.eval(&mut self.session);
                    add(&self.session.outs, 1);
                    self.circuit.step_edge(&mut self.session);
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
