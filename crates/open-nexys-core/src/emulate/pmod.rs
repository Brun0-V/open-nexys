//! Digilent Pmod modules on the board's four Pmod connectors (JA..JD).
//!
//! A connector has two rows of 6 pins: signals 1..4 and 7..10 (5, 11 GND; 6, 12 VCC).
//! A 6-pin module goes in either row; a 12-pin one takes both. Pins are numbered here 0..8:
//! 1..4 are 0..3, 7..10 are 4..7.
//!
//! * [`Module::Led`] PmodLED: 4 LEDs, lit when driven 1.
//! * [`Module::Swt`] PmodSWT: 4 slide switches, up = 1.
//! * [`Module::Btn`] PmodBTN: 4 push buttons, pressed = 1.
//! * [`Module::Enc`] PmodENC: a rotary encoder, A (pin 1), B (2) normally high, a turn one
//!   quadrature cycle (clockwise: A falls first), its push button BTN (3, pressed = 1) and a
//!   slide switch SWT (4).
//! * [`Module::Ssd`] PmodSSD (12 pins): two seven-segment digits, segments AA..AG on pins
//!   1..4, 7..9 (lit when 1), the digit selected by C on pin 10 (0: the right one).
//! * [`Module::Kypd`] PmodKYPD (12 pins): a 4 x 4 keypad, COL4..COL1 on pins 1..4 (driven by
//!   the design), ROW4..ROW1 on 7..10 (pulled up; a pressed key ties its row to its column).
//! * [`Module::Da2`] PmodDA2: two 12-bit DACs (DAC121S101) on SPI: SYNC (pin 1), DINA (2),
//!   DINB (3), SCLK (4). SYNC falling starts a word of 16 bits read at SCLK's falling edges,
//!   MSB first: 2 ignored, 2 power-down bits, 12 of code; VOUT = 3.3 V x code / 4096.

/// A module on a row of a connector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Module {
    #[default]
    None,
    Led,
    Swt,
    Btn,
    Enc,
    Da2,
    /// 12 pins.
    Ssd,
    /// 12 pins.
    Kypd,
}

impl Module {
    pub const SIX: [Module; 6] =
        [Module::Led, Module::Swt, Module::Btn, Module::Enc, Module::Da2, Module::None];
    pub const TWELVE: [Module; 2] = [Module::Ssd, Module::Kypd];

    pub fn name(self) -> &'static str {
        match self {
            Module::None => "(none)",
            Module::Led => "PmodLED (4 LEDs)",
            Module::Swt => "PmodSWT (4 switches)",
            Module::Btn => "PmodBTN (4 buttons)",
            Module::Enc => "PmodENC (rotary encoder)",
            Module::Da2 => "PmodDA2 (2 DACs, SPI)",
            Module::Ssd => "PmodSSD (2-digit display)",
            Module::Kypd => "PmodKYPD (4x4 keypad)",
        }
    }

    pub fn wide(self) -> bool {
        matches!(self, Module::Ssd | Module::Kypd)
    }

    /// The pins (0..8 of the connector) the design drives, for a module in row `row`.
    pub fn outputs(self, row: usize) -> u8 {
        let r = 0x0f << (4 * row);
        match self {
            Module::Led | Module::Da2 => r,
            Module::Ssd => 0xff,
            Module::Kypd => 0x0f,
            _ => 0,
        }
    }

    /// The pins the design reads.
    pub fn inputs(self, row: usize) -> u8 {
        let r = 0x0f << (4 * row);
        match self {
            Module::Swt | Module::Btn | Module::Enc => r,
            Module::Kypd => 0xf0,
            _ => 0,
        }
    }
}

/// The modules on JA..JD: `[connector][row]` (a 12-pin module in row 0, row 1 empty).
pub type Modules = [[Module; 2]; 4];

/// The keypad's keys, `KEYS[row][col]`: ROW1 the top row, COL1 the left column.
pub const KEYS: [[char; 4]; 4] =
    [['1', '2', '3', 'A'], ['4', '5', '6', 'B'], ['7', '8', '9', 'C'], ['0', 'F', 'E', 'D']];

/// The keypad's rows (bits 4..7 of the connector: ROW4..ROW1) for its columns' levels
/// (bits 0..3: COL4..COL1, `driven` those the design drives) and the keys held (bit
/// `row * 4 + col` of `keys`).
pub fn keypad_rows(levels: u8, driven: u8, keys: u16) -> u8 {
    let mut rows = 0xf0u8;
    for r in 0..4 {
        for c in 0..4 {
            // COLc is pin 4 - c (bit 3 - c); ROWr pin 10 - r (bit 7 - r).
            let cb = 3 - c;
            let low = driven >> cb & 1 == 1 && levels >> cb & 1 == 0;
            if keys >> (r * 4 + c) & 1 == 1 && low {
                rows &= !(1 << (7 - r));
            }
        }
    }
    rows
}

/// A quadrature encoder's turns, played out over time.
#[derive(Debug, Clone, Default)]
pub struct Encoder {
    /// Detents still to turn (> 0: clockwise).
    pending: i64,
    /// The phase (0..4) and when the next step is due.
    phase: u8,
    next: u64,
    /// The knob's position, in detents.
    pub position: i64,
}

/// Cycles between the quadrature steps (2 ms: 8 ms a detent).
pub const ENC_STEP: u64 = 100_000;

impl Encoder {
    pub fn turn(&mut self, detents: i64) {
        self.pending += detents;
    }

    /// (A, B) in phase: rest high; clockwise A falls, then B, then A rises, then B.
    fn ab(phase: u8) -> (bool, bool) {
        match phase {
            0 => (true, true),
            1 => (false, true),
            2 => (false, false),
            _ => (true, false),
        }
    }

    /// The lines at cycle `t` and when they may change next.
    pub fn lines(&mut self, t: u64) -> ((bool, bool), Option<u64>) {
        while self.pending != 0 && t >= self.next {
            let cw = self.pending > 0;
            self.phase = if cw { (self.phase + 1) % 4 } else { (self.phase + 3) % 4 };
            if self.phase == 0 {
                self.pending -= if cw { 1 } else { -1 };
                self.position += if cw { 1 } else { -1 };
            }
            self.next = t + ENC_STEP;
        }
        (Self::ab(self.phase), (self.pending != 0).then_some(self.next.max(t + 1)))
    }
}

/// A DAC121S101 reading SPI.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dac {
    word: u16,
    /// Bits read in the current word (`None`: SYNC high).
    n: Option<u8>,
    /// The output: its code, power-down bits.
    pub code: u16,
    pub pd: u8,
}

impl Dac {
    /// The pins' levels after a change: whether the output changed.
    pub fn step(&mut self, (was_sync, was_sclk): (bool, bool), sync: bool, sclk: bool, din: bool) -> bool {
        if was_sync && !sync {
            self.word = 0;
            self.n = Some(0);
        }
        if sync {
            self.n = None;
        } else if let Some(n) = self.n {
            if was_sclk && !sclk {
                self.word = self.word << 1 | din as u16;
                if n + 1 == 16 {
                    self.n = None;
                    let (code, pd) = (self.word & 0xfff, (self.word >> 12 & 3) as u8);
                    let changed = (code, pd) != (self.code, self.pd);
                    (self.code, self.pd) = (code, pd);
                    return changed;
                }
                self.n = Some(n + 1);
            }
        }
        false
    }

    /// Volts out (3.3 V reference; powered down: 0).
    pub fn volts(&self) -> f32 {
        if self.pd == 0 {
            3.3 * self.code as f32 / 4096.0
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keypad_ties_rows_to_driven_low_columns() {
        // Key '5' (row 1, col 1): COL2 is pin 3 (bit 2), ROW2 pin 9 (bit 6).
        let keys = 1 << 5;
        assert_eq!(keypad_rows(0x0f, 0x0f, keys), 0xf0, "all columns high");
        assert_eq!(keypad_rows(0x0b, 0x0f, keys), 0xb0, "COL2 low: ROW2 low");
        assert_eq!(keypad_rows(0x0b, 0x0b, keys), 0xf0, "COL2 not driven");
        assert_eq!(keypad_rows(0x00, 0x0f, 0), 0xf0, "no key");
    }

    #[test]
    fn encoder_quadrature() {
        let mut e = Encoder::default();
        assert_eq!(e.lines(0), ((true, true), None));
        e.turn(1);
        let mut seen = vec![];
        let mut t = 0;
        loop {
            let (ab, next) = e.lines(t);
            if seen.last() != Some(&ab) {
                seen.push(ab);
            }
            match next {
                Some(n) => t = n,
                None => break,
            }
        }
        assert_eq!(seen, [(false, true), (false, false), (true, false), (true, true)]);
        assert_eq!(e.position, 1);
    }

    #[test]
    fn dac_reads_a_word() {
        let mut d = Dac::default();
        let word: u16 = 0x0abc;
        let mut was = (true, true);
        let mut set = |d: &mut Dac, sync: bool, sclk: bool, din: bool| {
            let c = d.step(was, sync, sclk, din);
            was = (sync, sclk);
            c
        };
        set(&mut d, false, true, false);
        let mut changed = false;
        for i in (0..16).rev() {
            let b = word >> i & 1 == 1;
            set(&mut d, false, true, b);
            changed |= set(&mut d, false, false, b);
        }
        set(&mut d, true, true, false);
        assert!(changed);
        assert_eq!((d.code, d.pd), (0xabc, 0));
        assert!((d.volts() - 3.3 * 2748.0 / 4096.0).abs() < 1e-4);
    }
}
