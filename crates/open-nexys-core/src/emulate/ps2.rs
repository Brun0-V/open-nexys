//! A PS/2 keyboard on the board's PS/2 port: it sends scan code set 2, as keyboards do
//! by default, the device clocking (about 12.5 kHz): each byte a start bit (0), 8 data
//! bits LSB first, odd parity and a stop bit (1); the data changes while the clock is
//! high, the host reads it at the clock's falling edge. Both lines idle high.
//!
//! The host's side (the design pulling the clock low, commands to the keyboard) is not
//! modelled: the lines are inputs only.

use std::collections::VecDeque;

/// Cycles of the board's clock per PS/2 clock period (12.5 kHz).
pub const BIT: u64 = 4_000;
/// The data line changes this long after the clock's rising edge.
const SETUP: u64 = 1_000;
/// Between bytes.
const GAP: u64 = 2 * BIT;

/// A key's make code: (extended: `E0` first, the code).
pub type Code = (bool, u8);

/// The bytes a key's press or release sends.
pub fn bytes((ext, code): Code, release: bool) -> Vec<u8> {
    let mut v = vec![];
    if ext {
        v.push(0xe0);
    }
    if release {
        v.push(0xf0);
    }
    v.push(code);
    v
}

/// A key's set 2 make code by name: letters and digits as themselves, the others by the
/// names below (`"Enter"`, `"ArrowUp"`, `"F1"`, `"Shift"`, ...).
pub fn scancode(name: &str) -> Option<Code> {
    const LETTERS: [u8; 26] = [
        0x1c, 0x32, 0x21, 0x23, 0x24, 0x2b, 0x34, 0x33, 0x43, 0x3b, 0x42, 0x4b, 0x3a, 0x31, 0x44, 0x4d, 0x15,
        0x2d, 0x1b, 0x2c, 0x3c, 0x2a, 0x1d, 0x22, 0x35, 0x1a,
    ];
    const DIGITS: [u8; 10] = [0x45, 0x16, 0x1e, 0x26, 0x25, 0x2e, 0x36, 0x3d, 0x3e, 0x46];
    const F: [u8; 12] = [0x05, 0x06, 0x04, 0x0c, 0x03, 0x0b, 0x83, 0x0a, 0x01, 0x09, 0x78, 0x07];
    let b = name.as_bytes();
    if b.len() == 1 {
        let c = b[0].to_ascii_uppercase();
        if c.is_ascii_uppercase() {
            return Some((false, LETTERS[(c - b'A') as usize]));
        }
        if c.is_ascii_digit() {
            return Some((false, DIGITS[(c - b'0') as usize]));
        }
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<usize>().ok()) {
        return (1..=12).contains(&n).then(|| (false, F[n - 1]));
    }
    Some(match name {
        "Enter" => (false, 0x5a),
        "Escape" => (false, 0x76),
        "Backspace" => (false, 0x66),
        "Tab" => (false, 0x0d),
        "Space" => (false, 0x29),
        "Shift" => (false, 0x12),
        "RightShift" => (false, 0x59),
        "Ctrl" => (false, 0x14),
        "Alt" => (false, 0x11),
        "CapsLock" => (false, 0x58),
        "Minus" => (false, 0x4e),
        "Equals" => (false, 0x55),
        "OpenBracket" => (false, 0x54),
        "CloseBracket" => (false, 0x5b),
        "Backslash" => (false, 0x5d),
        "Semicolon" => (false, 0x4c),
        "Quote" => (false, 0x52),
        "Comma" => (false, 0x41),
        "Period" => (false, 0x49),
        "Slash" => (false, 0x4a),
        "Backtick" => (false, 0x0e),
        "ArrowUp" => (true, 0x75),
        "ArrowDown" => (true, 0x72),
        "ArrowLeft" => (true, 0x6b),
        "ArrowRight" => (true, 0x74),
        "Insert" => (true, 0x70),
        "Delete" => (true, 0x71),
        "Home" => (true, 0x6c),
        "End" => (true, 0x69),
        "PageUp" => (true, 0x7d),
        "PageDown" => (true, 0x7a),
        _ => return None,
    })
}

/// The keys that type a character on a US keyboard: (key name, with Shift).
pub fn keys_for(c: char) -> Option<(&'static str, bool)> {
    const PLAIN: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
    const NAMES: [&str; 36] = [
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T",
        "U", "V", "W", "X", "Y", "Z", "0", "1", "2", "3", "4", "5", "6", "7", "8", "9",
    ];
    if let Some(i) = PLAIN.find(c) {
        return Some((NAMES[i], false));
    }
    if c.is_ascii_uppercase() {
        return Some((NAMES[(c as u8 - b'A') as usize], true));
    }
    const SHIFTED: &str = ")!@#$%^&*(";
    if let Some(i) = SHIFTED.find(c) {
        return Some((NAMES[26 + i], true));
    }
    Some(match c {
        ' ' => ("Space", false),
        '\n' => ("Enter", false),
        '\t' => ("Tab", false),
        '-' => ("Minus", false),
        '_' => ("Minus", true),
        '=' => ("Equals", false),
        '+' => ("Equals", true),
        '[' => ("OpenBracket", false),
        '{' => ("OpenBracket", true),
        ']' => ("CloseBracket", false),
        '}' => ("CloseBracket", true),
        '\\' => ("Backslash", false),
        '|' => ("Backslash", true),
        ';' => ("Semicolon", false),
        ':' => ("Semicolon", true),
        '\'' => ("Quote", false),
        '"' => ("Quote", true),
        ',' => ("Comma", false),
        '<' => ("Comma", true),
        '.' => ("Period", false),
        '>' => ("Period", true),
        '/' => ("Slash", false),
        '?' => ("Slash", true),
        '`' => ("Backtick", false),
        '~' => ("Backtick", true),
        _ => return None,
    })
}

/// The bytes that type `text`: each character's key pressed and released (Shift around).
pub fn type_text(text: &str) -> Vec<u8> {
    let shift = scancode("Shift").unwrap();
    let mut out = vec![];
    for c in text.chars() {
        let Some((name, shifted)) = keys_for(c) else { continue };
        let code = scancode(name).unwrap();
        if shifted {
            out.extend(bytes(shift, false));
        }
        out.extend(bytes(code, false));
        out.extend(bytes(code, true));
        if shifted {
            out.extend(bytes(shift, true));
        }
    }
    out
}

/// The keyboard's lines over time.
#[derive(Debug, Default)]
pub struct Keyboard {
    queue: VecDeque<u8>,
    /// The byte being sent: the 11 bits, the cycle it started.
    sending: Option<([bool; 11], u64)>,
    /// No byte starts before this cycle.
    ready_at: u64,
    /// Bytes sent so far.
    pub sent: u64,
}

impl Keyboard {
    pub fn send(&mut self, bytes: &[u8]) {
        self.queue.extend(bytes.iter().copied());
    }

    pub fn reset(&mut self) {
        *self = Keyboard::default();
    }

    /// Bytes not sent yet.
    pub fn pending(&self) -> usize {
        self.queue.len() + self.sending.is_some() as usize
    }

    /// Start the next byte at `t` when one is waiting.
    fn start(&mut self, t: u64) {
        if self.sending.is_none() && t >= self.ready_at {
            if let Some(b) = self.queue.pop_front() {
                let mut bits = [false; 11];
                for i in 0..8 {
                    bits[1 + i] = b >> i & 1 == 1;
                }
                bits[9] = b.count_ones() % 2 == 0;
                bits[10] = true;
                self.sending = Some((bits, t));
            }
        }
    }

    /// The lines (clock, data) at cycle `t`, and the next cycle they may change.
    pub fn lines(&mut self, t: u64) -> ((bool, bool), Option<u64>) {
        self.start(t);
        let Some((bits, t0)) = self.sending else {
            let next = (!self.queue.is_empty()).then_some(self.ready_at.max(t + 1));
            return ((true, true), next);
        };
        let dt = t - t0;
        let k = (dt / BIT) as usize;
        if k >= 11 {
            self.sending = None;
            self.sent += 1;
            self.ready_at = t0 + 11 * BIT + GAP;
            return self.lines(t);
        }
        // Bit k: data set at its start (SETUP after the last rising edge), the clock low
        // from SETUP to SETUP + BIT / 2.
        let into = dt % BIT;
        let data = bits[k];
        let clock = !(SETUP..SETUP + BIT / 2).contains(&into);
        let next = if into < SETUP {
            SETUP
        } else if into < SETUP + BIT / 2 {
            SETUP + BIT / 2
        } else {
            BIT
        };
        ((clock, data), Some(t0 + k as u64 * BIT + next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert_eq!(scancode("A"), Some((false, 0x1c)));
        assert_eq!(scancode("1"), Some((false, 0x16)));
        assert_eq!(scancode("F7"), Some((false, 0x83)));
        assert_eq!(scancode("ArrowLeft"), Some((true, 0x6b)));
        assert_eq!(bytes((true, 0x6b), true), [0xe0, 0xf0, 0x6b]);
        assert_eq!(type_text("a"), [0x1c, 0xf0, 0x1c]);
        assert_eq!(type_text("A"), [0x12, 0x1c, 0xf0, 0x1c, 0xf0, 0x12]);
    }

    /// A host reading at the clock's falling edges gets the bytes back, framed.
    #[test]
    fn frames_bytes() {
        let mut k = Keyboard::default();
        k.send(&[0x1c, 0xf0]);
        let mut t = 0;
        let mut was = true;
        let mut bits = vec![];
        while t < 200_000 {
            let ((c, d), next) = k.lines(t);
            if was && !c {
                bits.push(d);
            }
            was = c;
            t = next.unwrap_or(t + 1000).max(t + 1);
        }
        assert_eq!(bits.len(), 22);
        let byte = |b: &[bool]| {
            assert!(!b[0] && b[10], "start and stop bits");
            let v = (0..8).fold(0u8, |a, i| a | (b[1 + i] as u8) << i);
            assert_eq!((v.count_ones() + b[9] as u32) % 2, 1, "odd parity");
            v
        };
        assert_eq!(byte(&bits[..11]), 0x1c);
        assert_eq!(byte(&bits[11..]), 0xf0);
        assert_eq!(k.sent, 2);
        assert_eq!(k.pending(), 0);
    }
}
