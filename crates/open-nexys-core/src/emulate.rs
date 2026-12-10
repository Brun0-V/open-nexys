//! Board emulator: run a design on a model of the Nexys 2: its switches, buttons, LEDs and
//! seven-segment display, its VGA connector (a monitor, [`vga`]), its PS/2 port (a
//! keyboard, [`ps2`]), Pmod modules on its four Pmod connectors ([`pmod`]), and an
//! oscilloscope on any of those pins ([`scope`]).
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
//! The rest is fed by the engines' changes of the outputs, cycle by cycle (only those of
//! the pins something watches: the monitor, a module, the scope), and drives the inputs
//! the same way: the keyboard's and the encoders' lines change at their own cycles, a
//! keypad's rows answer its columns at once.
//!
//! The bitstream's model is the fabric simulator's: one clock, every flip-flop ticks every
//! cycle, asynchronous set/reset acts like synchronous, DCM outputs are not followed. The
//! netlist's has clocks made by the logic, asynchronous resets and latches; no DCMs either.

pub mod pmod;
pub mod ps2;
pub mod scope;
pub mod vga;

use std::path::Path;
use std::sync::Arc;

use open_nexys_fabric::pnr::gatesim::{pad_bel, Circuit, Out3, Session, Turbo, TurboStats};
use open_nexys_fabric::{bit_payload, device_for_part, graph::RoutingGraph, Fabric};
use open_nexys_wordsim::{Sim, TraceCb};

pub use pmod::{Module, Modules};
pub use scope::{Capture, Probe, Request as ScopeRequest, CHANNELS};
pub use vga::{Screen, Status as VgaStatus};

/// The board's oscillator on B8.
pub const CLOCK_HZ: u64 = 50_000_000;

// The board's outputs (the design drives them), bits of a `u64`.
pub const LEDS: usize = 0;
pub const SEGS: usize = 8;
pub const DP: usize = 15;
pub const ANODES: usize = 16;
/// RED0..RED2, GRN0..GRN2, BLU1, BLU2, HSYNC, VSYNC.
pub const VGA: usize = 20;
pub const HSYNC: usize = VGA + 8;
pub const VSYNC: usize = VGA + 9;
/// JA1..JA4, JA7..JA10, then JB, JC, JD.
pub const PMOD_OUT: usize = 30;
pub const OUTPUTS: usize = 62;

// The board's inputs (it drives them).
pub const SW: usize = 0;
pub const BTN: usize = 8;
pub const PS2C: usize = 12;
pub const PS2D: usize = 13;
pub const PMOD_IN: usize = 14;
pub const INPUTS: usize = 46;

const VGA_MASK: u64 = 0x3ff << VGA;

/// Cycles a digit stays shown after it was last lit (50 ms: longer than any refresh).
const DIGIT_OFF: u64 = 2_500_000;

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
    /// RED0..RED2, GRN0..GRN2, BLU1, BLU2, HSYNC, VSYNC.
    pub vga: [&'static str; 10],
    /// PS2C, PS2D.
    pub ps2: [&'static str; 2],
    /// JA..JD, pins 1..4 and 7..10 (JD7..JD10 are LD3..LD0's pins).
    pub pmods: [[&'static str; 8]; 4],
}

/// Connector names.
pub const PMODS: [&str; 4] = ["JA", "JB", "JC", "JD"];

/// A Pmod pin's number on its connector (0..8: 1..4, 7..10).
pub fn pmod_pin_number(p: usize) -> usize {
    if p < 4 {
        p + 1
    } else {
        p + 3
    }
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
            vga: ["R9", "T8", "R8", "N8", "P8", "P6", "U5", "U4", "T4", "U3"],
            ps2: ["R12", "P11"],
            pmods: [
                ["L15", "K12", "L17", "M15", "K13", "L16", "M14", "M16"],
                ["M13", "R18", "R15", "T17", "P17", "R16", "T18", "U18"],
                ["G15", "J16", "G13", "H16", "H15", "F14", "G16", "J12"],
                ["J13", "M18", "N18", "P18", "K14", "K15", "J15", "J14"],
            ],
        }
    }

    /// Input pins in the order of the board's inputs ([`SW`], [`BTN`], ...).
    pub fn input_pins(&self) -> Vec<(String, &'static str)> {
        let sw = self.switches.iter().enumerate().map(|(i, p)| (format!("SW{i}"), *p));
        let btn = self.buttons.iter().enumerate().map(|(i, p)| (format!("BTN{i}"), *p));
        let ps2 = [("PS2C".to_string(), self.ps2[0]), ("PS2D".to_string(), self.ps2[1])];
        sw.chain(btn).chain(ps2).chain(self.pmod_pins()).collect()
    }

    /// Output pins in the order of the board's outputs ([`LEDS`], [`SEGS`], ...).
    pub fn output_pins(&self) -> Vec<(String, &'static str)> {
        let led = self.leds.iter().enumerate().map(|(i, p)| (format!("LD{i}"), *p));
        let seg = self.segments.iter().zip("ABCDEFG".chars()).map(|(p, c)| (format!("C{c}"), *p));
        let an = self.anodes.iter().enumerate().map(|(i, p)| (format!("AN{i}"), *p));
        const VGA_NAMES: [&str; 10] =
            ["RED0", "RED1", "RED2", "GRN0", "GRN1", "GRN2", "BLU1", "BLU2", "HSYNC", "VSYNC"];
        let vga = VGA_NAMES.iter().zip(self.vga).map(|(n, p)| (n.to_string(), p));
        led.chain(seg)
            .chain([("DP".to_string(), self.dp)])
            .chain(an)
            .chain(vga)
            .chain(self.pmod_pins())
            .collect()
    }

    fn pmod_pins(&self) -> Vec<(String, &'static str)> {
        (0..4)
            .flat_map(|c| {
                (0..8).map(move |p| (format!("{}{}", PMODS[c], pmod_pin_number(p)), self.pmods[c][p]))
            })
            .collect()
    }
}

/// The controls' positions: bit `i` is SW`i` / BTN`i`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Inputs {
    pub switches: u8,
    pub buttons: u8,
    /// Per Pmod connector, its modules' controls: a PmodSWT's or PmodBTN's in the bits of
    /// its pins (0..4 the top row, 4..8 the bottom one), a PmodENC's button and switch in
    /// those of its pins 3 and 4, a PmodKYPD's keys (bit `row * 4 + col`, [`pmod::KEYS`]).
    pub pmod: [u16; 4],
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
    /// Per Pmod pin (JA1..JD10, as [`PMOD_OUT`]), the fraction of the window it was driven
    /// high, for the pins a module shows (LEDs).
    pub pmod: [f32; 32],
    /// The PmodSSDs' digits, `[connector][0: right, 1: left]`.
    pub ssd: [[Option<Digit>; 2]; 4],
    /// The PmodDA2s' outputs in volts, `[connector][row][A, B]`.
    pub da2: [[[f32; 2]; 2]; 4],
    /// The monitor's last frame (`None`: no picture).
    pub vga: Option<Arc<Screen>>,
    pub vga_status: VgaStatus,
    /// The PmodENCs' positions in detents, `[connector][row]`.
    pub encoders: [[i64; 2]; 4],
    /// Keyboard bytes not sent yet.
    pub ps2_pending: usize,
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

/// Where the board's pins are in the design's ports.
struct PortMap {
    /// Per board input: the (input, bit)s on its pin.
    inputs: Vec<Vec<(usize, u8)>>,
    /// Per board output: the (output, bit) on its pin.
    outputs: Vec<Option<(usize, u8)>>,
    /// The watch terms ([`open_nexys_wordsim::Options::watch`]) of LD0..LD7 on, AN0..AN3
    /// on, and each anode's CA..CG, DP on (`None`: a pin the design does not drive).
    terms: Vec<Option<usize>>,
    /// The traced outputs: (output, bit, board output).
    gather: Vec<(usize, u8, u8)>,
}

impl PortMap {
    fn levels(&self, outs: &[u64], mut levels: u64) -> u64 {
        for &(o, b, k) in &self.gather {
            levels = (levels & !(1 << k)) | ((outs[o] >> b & 1) << k);
        }
        levels
    }
}

/// What the board's peripherals keep.
#[derive(Debug, Default)]
struct Periph {
    modules: Modules,
    keyboard: ps2::Keyboard,
    encoders: [[pmod::Encoder; 2]; 4],
    dacs: [[[pmod::Dac; 2]; 2]; 4],
    monitor: vga::Monitor,
    scope: scope::Recorder,
    /// The outputs as last seen (the traced ones up to date), the inputs as last driven.
    levels: u64,
    ins: u64,
    /// The outputs the design drives (each is driven, or high impedance in the bitstream).
    driven: u64,
    /// The outputs the engine reports.
    traced: u64,
    /// The Pmod pins watched for their modules: LEDs and displays, keypad columns, DACs.
    pmod_watch: u64,
    kypd_cols: u64,
    keys_held: bool,
    /// Since when the Pmod pins' levels are counted: cycles high per pin, per PmodSSD the
    /// cycles each digit was selected and each segment on while it was.
    pm_since: u64,
    pm_on: [u64; 32],
    ssd_on: [[[u64; 8]; 2]; 4],
    ssd: [[Option<Digit>; 2]; 4],
}

impl Periph {
    fn reset(&mut self) {
        self.keyboard.reset();
        self.encoders = Default::default();
        self.dacs = Default::default();
        self.monitor = vga::Monitor::default();
        self.scope.clear();
        self.levels = 0;
        self.ins = 0;
        self.pm_since = 0;
        self.pm_on = [0; 32];
        self.ssd_on = Default::default();
        self.ssd = Default::default();
    }

    /// The pins traced for the peripherals.
    fn trace(&self) -> u64 {
        let mut t = self.pmod_watch;
        if self.driven >> HSYNC & 1 == 1 || self.driven >> VSYNC & 1 == 1 {
            t |= VGA_MASK;
        }
        for p in self.scope.probes {
            match p {
                Probe::Pin(i) if (i as usize) < OUTPUTS => t |= 1 << i,
                Probe::Vga(_) => t |= VGA_MASK,
                _ => {}
            }
        }
        t & self.driven
    }

    /// The Pmod pins' levels held from `pm_since` to `t`, counted.
    fn count_pmods(&mut self, t: u64) {
        let dt = t.saturating_sub(self.pm_since);
        self.pm_since = t;
        if dt == 0 || self.pmod_watch == 0 {
            return;
        }
        let l = self.levels >> PMOD_OUT;
        for (p, c) in self.pm_on.iter_mut().enumerate() {
            if l >> p & 1 == 1 {
                *c += dt;
            }
        }
        for (c, m) in self.modules.iter().enumerate() {
            if m[0] == Module::Ssd {
                let pins = (l >> (c * 8)) as u8;
                let digit = (pins >> 7 & 1) as usize;
                let on = &mut self.ssd_on[c][digit];
                on[7] += dt;
                for (s, x) in on.iter_mut().take(7).enumerate() {
                    if pins >> s & 1 == 1 {
                        *x += dt;
                    }
                }
            }
        }
    }

    /// The probes' values now.
    fn probe_values(&self) -> [u16; CHANNELS] {
        let bit = |v: u64, i: usize| if v >> i & 1 == 1 { u16::MAX } else { 0 };
        self.scope.probes.map(|p| match p {
            Probe::Off => 0,
            Probe::Pin(i) if (i as usize) < 64 => bit(self.levels, i as usize),
            Probe::Pin(i) => bit(self.ins, i as usize - 64),
            Probe::Vga(c) => {
                let (r, g, b) = vga_color(self.levels);
                let (v, full) = match c {
                    0 => (r, 7),
                    1 => (g, 7),
                    _ => (b, 3),
                };
                (v as u32 * u16::MAX as u32 / full) as u16
            }
            Probe::Da2(c, r, ch) => {
                let d = &self.dacs[c as usize % 4][r as usize % 2][ch as usize % 2];
                if d.pd == 0 {
                    (d.code as u32 * u16::MAX as u32 / 4095) as u16
                } else {
                    0
                }
            }
        })
    }

    /// The traced outputs are `levels` from cycle `t` on: whether the run must stop (a
    /// keypad's columns changed while a key is held: its rows change at once).
    fn outputs(&mut self, t: u64, levels: u64) -> bool {
        let levels = (levels & self.traced) | (self.levels & !self.traced);
        let ch = levels ^ self.levels;
        if ch == 0 {
            return false;
        }
        if ch & self.pmod_watch != 0 {
            self.count_pmods(t);
        }
        let was = self.levels;
        self.levels = levels;
        if ch & VGA_MASK != 0 {
            let (r, g, b) = vga_color(levels);
            self.monitor.feed(t, levels >> HSYNC & 1 == 1, levels >> VSYNC & 1 == 1, (r, g, b));
        }
        let mut dac = false;
        for (c, m) in self.modules.iter().enumerate() {
            for (row, &m) in m.iter().enumerate() {
                if m != Module::Da2 {
                    continue;
                }
                let sh = PMOD_OUT + c * 8 + row * 4;
                if ch >> sh & 0xf == 0 {
                    continue;
                }
                let pins = |v: u64| {
                    (v >> sh & 1 == 1, v >> (sh + 1) & 1 == 1, v >> (sh + 2) & 1 == 1, v >> (sh + 3) & 1 == 1)
                };
                let (ws, _, _, wc) = pins(was);
                let (sync, a, b, sclk) = pins(levels);
                dac |= self.dacs[c][row][0].step((ws, wc), sync, sclk, a);
                dac |= self.dacs[c][row][1].step((ws, wc), sync, sclk, b);
            }
        }
        if self.scope.active() {
            let probed = self.scope.probes.iter().any(|p| match *p {
                Probe::Pin(i) => (i as usize) < OUTPUTS && ch >> i & 1 == 1,
                Probe::Vga(_) => ch & VGA_MASK != 0,
                Probe::Da2(..) => dac,
                Probe::Off => false,
            });
            if probed {
                let v = self.probe_values();
                self.scope.record(t, v);
            }
        }
        self.keys_held && ch & self.kypd_cols != 0
    }

    /// The inputs are `ins` from cycle `t` on.
    fn inputs(&mut self, t: u64, ins: u64) {
        let ch = ins ^ self.ins;
        self.ins = ins;
        if ch != 0
            && self
                .scope
                .probes
                .iter()
                .any(|p| matches!(*p, Probe::Pin(i) if i >= 64 && ch >> (i - 64) & 1 == 1))
        {
            let v = self.probe_values();
            self.scope.record(t, v);
        }
    }

    /// The inputs at cycle `t`, and the next cycle they change by themselves.
    fn input_levels(&mut self, t: u64, inp: &Inputs) -> (u64, Option<u64>) {
        let mut ins = inp.switches as u64 | (inp.buttons as u64 & 0xf) << BTN;
        let ((c, d), mut next) = self.keyboard.lines(t);
        ins |= (c as u64) << PS2C | (d as u64) << PS2D;
        let mut held = false;
        for (k, m) in self.modules.iter().enumerate() {
            let base = PMOD_IN + k * 8;
            let ctl = inp.pmod[k];
            for (row, &m) in m.iter().enumerate() {
                let sh = base + row * 4;
                match m {
                    Module::Swt | Module::Btn => ins |= ((ctl >> (row * 4)) as u64 & 0xf) << sh,
                    Module::Enc => {
                        let ((a, b), n) = self.encoders[k][row].lines(t);
                        next = match (next, n) {
                            (Some(x), Some(y)) => Some(x.min(y)),
                            (x, y) => x.or(y),
                        };
                        let bs = (ctl >> (row * 4 + 2)) as u64 & 3;
                        ins |= (a as u64 | (b as u64) << 1 | bs << 2) << sh;
                    }
                    Module::Kypd if row == 0 => {
                        let cols = (self.levels >> (PMOD_OUT + k * 8)) as u8 & 0x0f;
                        let driven = (self.driven >> (PMOD_OUT + k * 8)) as u8 & 0x0f;
                        let rows = pmod::keypad_rows(cols, driven, ctl);
                        ins |= (rows as u64) << base;
                        held |= ctl != 0;
                    }
                    _ => {}
                }
            }
        }
        self.keys_held = held;
        (ins, next)
    }

    /// The window from `start` ended at `t`: what the modules show.
    fn frame(&mut self, f: &mut Frame, start: u64, t: u64) {
        self.count_pmods(t);
        self.monitor.flush(t);
        let span = t.saturating_sub(start).max(1) as f32;
        for (p, c) in self.pm_on.iter_mut().enumerate() {
            f.pmod[p] = std::mem::take(c) as f32 / span;
        }
        for (c, on) in self.ssd_on.iter_mut().enumerate() {
            for d in 0..2 {
                let o = std::mem::take(&mut on[d]);
                if o[7] > 0 {
                    let mut digit = Digit::default();
                    for s in 0..7 {
                        digit.segments[s] = o[s] as f32 / o[7] as f32;
                    }
                    self.ssd[c][d] = Some(digit);
                }
            }
        }
        f.ssd = self.ssd;
        f.da2 = std::array::from_fn(|c| {
            std::array::from_fn(|r| [self.dacs[c][r][0].volts(), self.dacs[c][r][1].volts()])
        });
        f.vga = self.monitor.screen.clone();
        f.vga_status = self.monitor.status.clone();
        f.encoders = std::array::from_fn(|c| [self.encoders[c][0].position, self.encoders[c][1].position]);
        f.ps2_pending = self.keyboard.pending();
    }
}

/// The VGA DAC's inputs: (red 0..7, green 0..7, blue 0..3).
fn vga_color(levels: u64) -> (u8, u8, u8) {
    let v = (levels >> VGA) as u32;
    ((v & 7) as u8, (v >> 3 & 7) as u8, (v >> 6 & 3) as u8)
}

/// A running board.
pub struct Emulator {
    pub board: Board,
    engine: Engine,
    cycle: u64,
    digits: [Option<Digit>; 4],
    /// The cycle each digit was last lit at.
    lit_at: [u64; 4],
    /// Package pins the design reads that are not on the board model (they read 0).
    pub unmodeled: Vec<String>,
    /// The inputs the design reads.
    reads: u64,
    /// The design's port on each board output and input (netlist; `None` from a bitstream).
    out_ports: Vec<Option<String>>,
    in_ports: Vec<Option<String>>,
    p: Periph,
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

/// Bits set in a `u64` for an iterator of indexes.
fn bits(i: impl IntoIterator<Item = usize>) -> u64 {
    i.into_iter().fold(0, |a, k| a | 1 << k)
}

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
        let board_ins = board.input_pins();
        let mut inputs = bels(board_ins.clone())?;
        let bond = fabric.device(&device).map_err(|e| e.to_string())?.0.bonds.get("fg320").map(|(_, b)| *b);
        let mut others: Vec<&String> =
            bond.map(|b| fabric.db.bonds[b].pins.keys().collect()).unwrap_or_default();
        others.sort();
        for pin in others {
            let pin = pin.to_ascii_uppercase();
            if board_ins.iter().any(|(_, p)| *p == pin) {
                continue;
            }
            if let Ok(bel) = pad_bel(&fabric, &edev, &device, "fg320", &pin) {
                inputs.push((pin, bel));
            }
        }
        let circuit = Circuit::extract(&edev, &graph, &bs, &inputs, &bels(board.output_pins())?)?;
        let unmodeled =
            (INPUTS..inputs.len()).filter(|&i| circuit.reads_input(i)).map(|i| inputs[i].0.clone()).collect();
        let reads = bits((0..INPUTS).filter(|&i| circuit.reads_input(i)));
        // An output whose enable is the constant 1 is never driven.
        let driven = bits(
            circuit
                .outputs
                .iter()
                .enumerate()
                .filter(|(_, (_, _, t))| !t.is_some_and(|t| t.node == 1 && !t.inv))
                .map(|(i, _)| i),
        );
        let session = Box::new(circuit.session());
        let turbo = Some(Box::new(Turbo::new(&circuit)));
        let engine = Engine::Gates { circuit: Box::new(circuit), session, turbo };
        let p = Periph { driven, ..Default::default() };
        let mut emu = Emulator {
            board,
            engine,
            cycle: 0,
            digits: [None; 4],
            lit_at: [0; 4],
            unmodeled,
            reads,
            out_ports: vec![None; OUTPUTS],
            in_ports: vec![None; INPUTS],
            p,
        };
        emu.retrace();
        Ok(emu)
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
        let label = |ports: &[open_nexys_wordsim::program::Port], (i, b): (usize, u8)| {
            let q = &ports[i];
            if q.w == 1 {
                q.name.clone()
            } else {
                let idx = if q.upto { q.offset + (q.w - 1 - b) as i64 } else { q.offset + b as i64 };
                format!("{}({idx})", q.name)
            }
        };
        let inputs: Vec<Vec<(usize, u8)>> =
            board.input_pins().iter().map(|(_, pin)| bit_on(&p.inputs, pin)).collect();
        let in_ports = inputs.iter().map(|v| v.first().map(|&x| label(&p.inputs, x))).collect();
        let outputs: Vec<Option<(usize, u8)>> =
            board.output_pins().iter().map(|(_, pin)| bit_on(&p.outputs, pin).first().copied()).collect();
        let out_ports = outputs.iter().map(|v| v.map(|x| label(&p.outputs, x))).collect();
        let outs: Vec<Option<(String, u8)>> =
            outputs.iter().map(|o| o.map(|(i, b)| (p.outputs[i].name.clone(), b))).collect();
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
        let driven = bits((0..OUTPUTS).filter(|&i| outputs[i].is_some()));
        let reads = bits((0..INPUTS).filter(|&i| !inputs[i].is_empty()));
        let map = Box::new(PortMap { inputs, outputs, terms, gather: vec![] });
        let mut emu = Emulator {
            board,
            engine: Engine::Words { sim: Box::new(sim), map },
            cycle: 0,
            digits: [None; 4],
            lit_at: [0; 4],
            unmodeled,
            reads,
            out_ports,
            in_ports,
            p: Periph { driven, ..Default::default() },
        };
        emu.retrace();
        Ok(emu)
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

    /// The board outputs the design drives (bits as [`LEDS`], ...).
    pub fn drives(&self) -> u64 {
        self.p.driven
    }

    /// The board inputs the design reads (bits as [`SW`], ...).
    pub fn reads(&self) -> u64 {
        self.reads
    }

    /// Whether the design drives the VGA connector's syncs.
    pub fn drives_vga(&self) -> bool {
        self.p.driven & (1 << HSYNC | 1 << VSYNC) != 0
    }

    /// The design's port on a board output / input, as "name" or "name(3)" (netlist only).
    pub fn output_port(&self, i: usize) -> Option<&str> {
        self.out_ports.get(i)?.as_deref()
    }

    pub fn input_port(&self, i: usize) -> Option<&str> {
        self.in_ports.get(i)?.as_deref()
    }

    pub fn modules(&self) -> Modules {
        self.p.modules
    }

    /// Plug modules into the Pmod connectors.
    pub fn set_modules(&mut self, m: Modules) {
        if m == self.p.modules {
            return;
        }
        let mut m = m;
        for c in m.iter_mut() {
            if c[0].wide() || c[1].wide() {
                *c = [if c[0].wide() { c[0] } else { c[1] }, Module::None];
            }
        }
        self.p.count_pmods(self.cycle);
        self.p.modules = m;
        let mut watch = 0u64;
        let mut cols = 0u64;
        for (c, m) in m.iter().enumerate() {
            for (row, &md) in m.iter().enumerate() {
                watch |= (md.outputs(row) as u64) << (PMOD_OUT + c * 8);
                if md == Module::Kypd {
                    cols |= 0x0f << (PMOD_OUT + c * 8);
                }
            }
        }
        self.p.pmod_watch = watch;
        self.p.kypd_cols = cols;
        self.retrace();
    }

    /// Modules that fit the design's use of each Pmod row: a 12-pin keypad for 4 outputs
    /// over 4 inputs, a display for 8 outputs named for segments, LEDs for outputs, switches for inputs (the
    /// netlist's port names may say buttons, an encoder or a DAC).
    pub fn suggested_modules(&self) -> Modules {
        let mut m = Modules::default();
        for (c, conn) in m.iter_mut().enumerate() {
            let out = (self.p.driven >> (PMOD_OUT + c * 8)) as u8;
            let inp = (self.reads >> (PMOD_IN + c * 8)) as u8;
            let names = |row: usize| -> String {
                (row * 4..row * 4 + 4)
                    .filter_map(|p| {
                        self.output_port(PMOD_OUT + c * 8 + p).or(self.input_port(PMOD_IN + c * 8 + p))
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase()
            };
            if out & 0x0f != 0 && inp & 0xf0 != 0 && out & 0xf0 == 0 && inp & 0x0f == 0 {
                *conn = [Module::Kypd, Module::None];
                continue;
            }
            let all = format!("{} {}", names(0), names(1));
            if out == 0xff && (all.contains("seg") || all.contains("ssd")) {
                *conn = [Module::Ssd, Module::None];
                continue;
            }
            for (row, slot) in conn.iter_mut().enumerate() {
                let (o, i) = (out >> (row * 4) & 0xf, inp >> (row * 4) & 0xf);
                let n = names(row);
                *slot = if o != 0 && i == 0 {
                    if n.contains("sclk") || n.contains("sync") || n.contains("din") {
                        Module::Da2
                    } else {
                        Module::Led
                    }
                } else if i != 0 && o == 0 {
                    if ["enc", "rot", "quad"].iter().any(|k| n.contains(k)) {
                        Module::Enc
                    } else if n.contains("btn") || n.contains("button") {
                        Module::Btn
                    } else {
                        Module::Swt
                    }
                } else {
                    Module::None
                };
            }
        }
        m
    }

    /// Type on the PS/2 keyboard: bytes of scan code set 2 ([`ps2::bytes`], [`ps2::type_text`]).
    pub fn ps2_send(&mut self, bytes: &[u8]) {
        self.p.keyboard.send(bytes);
    }

    /// Turn a PmodENC's knob (clockwise > 0).
    pub fn turn_encoder(&mut self, connector: usize, row: usize, detents: i64) {
        self.p.encoders[connector % 4][row % 2].turn(detents);
    }

    /// Put the scope's probes (its record starts again when they change).
    pub fn set_probes(&mut self, probes: [Probe; CHANNELS]) {
        if probes == self.p.scope.probes {
            return;
        }
        self.p.scope.set_probes(probes);
        self.retrace();
        let v = self.p.probe_values();
        self.p.scope.record(self.cycle, v);
    }

    pub fn probes(&self) -> [Probe; CHANNELS] {
        self.p.scope.probes
    }

    /// A screen of the scope from its record ([`scope::Recorder::capture`]).
    pub fn scope_capture(&self, r: &ScopeRequest) -> Capture {
        self.p.scope.capture(self.cycle, r)
    }

    /// The outputs the engine reports, from the peripherals' needs.
    fn retrace(&mut self) {
        let t = self.p.trace();
        if t == self.p.traced {
            return;
        }
        self.p.traced = t;
        if let Engine::Words { sim, map } = &mut self.engine {
            let mut masks = vec![0u64; sim.program().outputs.len()];
            map.gather.clear();
            for k in 0..OUTPUTS {
                if t >> k & 1 == 1 {
                    if let Some((o, b)) = map.outputs[k] {
                        masks[o] |= 1 << b;
                        map.gather.push((o, b, k as u8));
                    }
                }
            }
            for (o, m) in masks.into_iter().enumerate() {
                sim.set_trace(o, m);
            }
            // The newly traced pins' levels now.
            self.p.levels = map.levels(sim.outputs(), self.p.levels);
        }
    }

    /// Like pressing PROG: every register back to its initial value.
    pub fn reset(&mut self) {
        match &mut self.engine {
            Engine::Gates { circuit, session, .. } => **session = circuit.session(),
            Engine::Words { sim, map } => {
                // (It settled once already: it settles again.)
                let _ = sim.reset();
                self.p.levels = map.levels(sim.outputs(), 0);
            }
        }
        self.cycle = 0;
        self.digits = [None; 4];
        self.lit_at = [0; 4];
        let levels = self.p.levels;
        self.p.reset();
        self.p.levels = levels;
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
        let start = self.cycle;
        let end = start + cycles;
        self.p.pm_since = self.p.pm_since.max(start);
        let traced = self.p.traced;
        while self.cycle < end {
            let now = self.cycle;
            let (ins, next) = self.p.input_levels(now, &inputs);
            self.p.inputs(now, ins);
            let stop_end = next.map_or(end, |n| n.clamp(now + 1, end));
            let n = stop_end - now;
            let last = stop_end == end;
            // A keypad answering needs every cycle; else whole stretches skipped.
            let stoppable = self.p.keys_held;
            let p = &mut self.p;
            let mut on_change = |off: u64, levels: u64| p.outputs(now + off, levels);
            let ran = match &mut self.engine {
                Engine::Gates { circuit, session, turbo } => {
                    for (i, v) in session.ins[..INPUTS].iter_mut().enumerate() {
                        *v = ins >> i & 1 == 1;
                    }
                    let level = |o: &[Out3]| {
                        let mut l = 0u64;
                        for (k, x) in o.iter().enumerate().take(OUTPUTS) {
                            if traced >> k & 1 == 1 && *x == Out3::One {
                                l |= 1 << k;
                            }
                        }
                        l
                    };
                    match turbo.as_mut().filter(|_| !stoppable) {
                        Some(t) => {
                            let mut off = 0u64;
                            let mut was = 0u64;
                            let mut first = true;
                            t.run(circuit, session, n, overshoot && last, &mut |o, k| {
                                add(o, k);
                                if traced != 0 {
                                    let l = level(o);
                                    if first || l != was {
                                        on_change(off, l);
                                    }
                                    was = l;
                                    first = false;
                                }
                                off += k;
                            })
                        }
                        None => {
                            let mut was = 0u64;
                            let mut ran = n;
                            for i in 0..n {
                                circuit.eval(session);
                                if traced != 0 {
                                    let l = level(&session.outs);
                                    // (Stopped: this cycle is the next run's first.)
                                    if (i == 0 || l != was) && on_change(i, l) && i > 0 {
                                        ran = i;
                                        break;
                                    }
                                    was = l;
                                }
                                add(&session.outs, 1);
                                circuit.step_edge(session);
                            }
                            ran
                        }
                    }
                }
                Engine::Words { sim, map } => {
                    let mut vals: Vec<u64> = vec![0; sim.program().inputs.len()];
                    for (i, b) in map.inputs.iter().enumerate() {
                        for &(port, bit) in b {
                            vals[port] |= (ins >> i & 1) << bit;
                        }
                    }
                    for (i, v) in vals.into_iter().enumerate() {
                        sim.set_input(i, v);
                    }
                    let gather = &map.gather;
                    let mut f = |off: u64, outs: &[u64]| {
                        let mut l = 0u64;
                        for &(o, b, k) in gather {
                            l |= (outs[o] >> b & 1) << k;
                        }
                        on_change(off, l)
                    };
                    let outputs = sim.program().outputs.len();
                    let r = if traced != 0 {
                        sim.run_traced(n, Some(&mut TraceCb { outputs, f: &mut f }))
                    } else {
                        sim.run_traced(n, None)
                    };
                    // (An error, a design that does not settle: it stops.)
                    r.unwrap_or(n).max(1)
                }
            };
            self.cycle += ran;
            if !last && ran == 0 {
                break;
            }
        }
        if let Engine::Words { sim, map } = &mut self.engine {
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
        }
        let cycles = self.cycle - start;
        let frac = |n: u64, of: u64| if of == 0 { 0.0 } else { n as f32 / of as f32 };
        for d in 0..4 {
            // A digit lit for under 1/256 of the window (the cycle or two the anodes are low
            // at power-up, before the design drives them) is not seen.
            if an_on[d] > 0 && an_on[d] * 256 >= cycles {
                let s = seg_on[d];
                let mut digit = Digit { dp: frac(s[DP - SEGS], an_on[d]), ..Default::default() };
                for (k, v) in digit.segments.iter_mut().enumerate() {
                    *v = frac(s[k], an_on[d]);
                }
                self.digits[d] = Some(digit);
                self.lit_at[d] = self.cycle;
            } else if self.cycle - self.lit_at[d] > DIGIT_OFF {
                // Kept between windows too short to see each digit of a multiplexed display
                // lit, but a digit the design has left dark for long is dark.
                self.digits[d] = None;
            }
        }
        let mut f = Frame {
            leds: led_on.map(|n| frac(n, cycles)),
            digits: self.digits,
            cycles,
            ..Default::default()
        };
        self.p.frame(&mut f, start, self.cycle);
        f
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
        assert_eq!(outs.len(), OUTPUTS);
        assert_eq!(b.input_pins().len(), INPUTS);
        assert_eq!(outs[HSYNC], ("HSYNC".to_string(), "T4"));
        assert_eq!(outs[PMOD_OUT + 31], ("JD10".to_string(), "J14"));
        assert_eq!(b.input_pins()[PS2D], ("PS2D".to_string(), "P11"));
        assert_eq!(b.input_pins()[PMOD_IN + 4], ("JA7".to_string(), "K13"));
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
