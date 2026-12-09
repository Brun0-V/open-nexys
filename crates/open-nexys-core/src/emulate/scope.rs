//! An oscilloscope on the board: up to [`CHANNELS`] probes, each on a pin (any of the
//! board's: the design's outputs and the inputs the board drives), a colour of the VGA
//! connector (its DAC's level) or a PmodDA2's output. The emulator records each change of
//! the probed values with its cycle; a capture is the stretch of that record a screen of
//! the scope shows, from a trigger (an edge of a channel) or the latest.

use std::collections::VecDeque;

pub const CHANNELS: usize = 4;
/// Changes kept at most (the scope's memory depth).
pub const DEPTH: usize = 1 << 20;

/// What a channel measures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Probe {
    #[default]
    Off,
    /// A pin: 0..64 the board's outputs ([`super::OUT_NAMES`]), 64.. its inputs.
    Pin(u8),
    /// VGA red, green or blue (0, 1, 2): the DAC's level.
    Vga(u8),
    /// A PmodDA2's output: connector, row, channel (A 0, B 1).
    Da2(u8, u8, u8),
}

impl Probe {
    /// The full-scale value in volts.
    pub fn volts(self) -> f32 {
        match self {
            Probe::Vga(_) => 0.7,
            _ => 3.3,
        }
    }

    pub fn digital(self) -> bool {
        matches!(self, Probe::Pin(_))
    }
}

/// One change: the cycle, and every channel's value from then on (0..=`u16::MAX` of full
/// scale).
pub type Sample = (u64, [u16; CHANNELS]);

/// The record.
#[derive(Debug, Default)]
pub struct Recorder {
    pub probes: [Probe; CHANNELS],
    pub log: VecDeque<Sample>,
    /// The values now.
    pub now: [u16; CHANNELS],
}

/// How the screen is taken.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Request {
    /// Cycles across the screen (ten divisions).
    pub span: u64,
    /// Trigger: channel and edge (rising: true); `None`: free running (the latest).
    pub trigger: Option<(usize, bool)>,
    /// The trigger's level, 0..=1 of full scale.
    pub level: f32,
    /// The trigger's place on the screen, 0..=1 (0.5: the middle).
    pub at: f32,
    /// Columns to draw.
    pub columns: usize,
}

/// A screen: per channel and column, the lowest and highest value (0..=1) there.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capture {
    /// The cycle at the screen's left edge.
    pub start: u64,
    pub span: u64,
    pub columns: Vec<[(f32, f32); CHANNELS]>,
    /// Whether the trigger was found (else: the latest stretch).
    pub triggered: bool,
    /// Per channel: frequency (Hz) and duty cycle over the screen (digital channels with at
    /// least two rising edges there).
    pub measures: [Option<(f64, f64)>; CHANNELS],
    /// The record's first cycle (what is left of it is empty).
    pub oldest: u64,
}

impl Recorder {
    pub fn set_probes(&mut self, probes: [Probe; CHANNELS]) {
        if probes != self.probes {
            self.probes = probes;
            self.log.clear();
        }
    }

    pub fn active(&self) -> bool {
        self.probes.iter().any(|p| *p != Probe::Off)
    }

    pub fn clear(&mut self) {
        self.log.clear();
    }

    /// The values are `v` from cycle `t` on.
    pub fn record(&mut self, t: u64, v: [u16; CHANNELS]) {
        if v == self.now && !self.log.is_empty() {
            return;
        }
        self.now = v;
        if let Some(last) = self.log.back_mut() {
            if last.0 == t {
                last.1 = v;
                return;
            }
        }
        if self.log.len() >= DEPTH {
            self.log.pop_front();
        }
        self.log.push_back((t, v));
    }

    /// The screen for `r`, the record ending at cycle `now`.
    pub fn capture(&self, now: u64, r: &Request) -> Capture {
        let span = r.span.max(1);
        let oldest = self.log.front().map_or(now, |s| s.0);
        let pre = (span as f64 * r.at.clamp(0.0, 1.0) as f64) as u64;
        let post = span - pre;
        let mut start = now.saturating_sub(span);
        let mut triggered = false;
        if let Some((ch, rising)) = r.trigger {
            let lvl = (r.level.clamp(0.0, 1.0) * u16::MAX as f32) as u16;
            // The latest crossing with a full screen after it.
            let n = self.log.len();
            for i in (1..n).rev() {
                let (t, v) = self.log[i];
                let x0 = self.log[i - 1].1[ch];
                let x1 = v[ch];
                let crossed = if rising { x0 < lvl && x1 >= lvl } else { x0 >= lvl && x1 < lvl };
                if crossed && t + post <= now && t >= pre {
                    start = t - pre;
                    triggered = true;
                    break;
                }
            }
        }
        let cols = r.columns.max(1);
        let mut columns = vec![[(f32::MAX, f32::MIN); CHANNELS]; cols];
        let end = start + span;
        // The values at `start`: the last change before it.
        let first = self.log.partition_point(|s| s.0 <= start);
        let mut cur = if first > 0 { Some(self.log[first - 1].1) } else { None };
        let col_of = |t: u64| (((t - start) as u128 * cols as u128) / span as u128) as usize;
        let mut t = start;
        let mut i = first;
        let mut high = [0u64; CHANNELS];
        let mut rises = [vec![], vec![], vec![], vec![]];
        let half = u16::MAX / 2;
        loop {
            let next = if i < self.log.len() { self.log[i].0.min(end) } else { end.min(now.max(start)) };
            if let Some(v) = cur {
                // From t to next: the columns it spans.
                if next > t {
                    let (c0, c1) = (col_of(t), col_of(next - 1).min(cols - 1));
                    for c in columns.iter_mut().take(c1 + 1).skip(c0) {
                        for k in 0..CHANNELS {
                            let x = v[k] as f32 / u16::MAX as f32;
                            c[k].0 = c[k].0.min(x);
                            c[k].1 = c[k].1.max(x);
                        }
                    }
                    for k in 0..CHANNELS {
                        if v[k] > half {
                            high[k] += next - t;
                        }
                    }
                }
            }
            if i >= self.log.len() || self.log[i].0 >= end {
                break;
            }
            let (ti, v) = self.log[i];
            if let Some(p) = cur {
                for k in 0..CHANNELS {
                    if p[k] <= half && v[k] > half {
                        rises[k].push(ti);
                    }
                }
            }
            cur = Some(v);
            t = ti.max(start);
            i += 1;
        }
        for c in columns.iter_mut() {
            for k in c.iter_mut() {
                if k.0 > k.1 {
                    *k = (f32::NAN, f32::NAN);
                }
            }
        }
        let shown = end.min(now).saturating_sub(start.max(oldest)).max(1);
        let measures = std::array::from_fn(|k| {
            let r = &rises[k];
            (self.probes[k].digital() && r.len() >= 2).then(|| {
                let period = (r[r.len() - 1] - r[0]) as f64 / (r.len() - 1) as f64;
                (super::CLOCK_HZ as f64 / period, high[k] as f64 / shown as f64)
            })
        });
        Capture { start, span, columns, triggered, measures, oldest }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers_on_an_edge_and_measures() {
        let mut r =
            Recorder { probes: [Probe::Pin(0), Probe::Off, Probe::Off, Probe::Off], ..Default::default() };
        // A square wave: 100 cycles high, 300 low (period 400: 125 kHz, duty 25%).
        let mut t = 0;
        while t < 100_000 {
            r.record(t, [u16::MAX, 0, 0, 0]);
            r.record(t + 100, [0, 0, 0, 0]);
            t += 400;
        }
        let req = Request { span: 4000, trigger: Some((0, true)), level: 0.5, at: 0.5, columns: 40 };
        let c = r.capture(100_000, &req);
        assert!(c.triggered);
        // The middle of the screen is a rising edge.
        assert_eq!((c.start + 2000) % 400, 0);
        let (f, duty) = c.measures[0].unwrap();
        assert!((f - 125e3).abs() < 1.0, "{f}");
        assert!((duty - 0.25).abs() < 0.02, "{duty}");
        // 10 columns a period: one high column, three low.
        let mid = 20;
        assert_eq!(c.columns[mid][0], (1.0, 1.0));
        assert_eq!(c.columns[mid + 1][0], (0.0, 0.0));
        // Untriggered (no edge on a flat channel): the latest.
        let req = Request { trigger: Some((1, true)), ..req };
        let c = r.capture(100_000, &req);
        assert!(!c.triggered);
        assert_eq!(c.start, 96_000);
    }
}
