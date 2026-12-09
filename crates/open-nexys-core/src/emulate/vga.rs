//! A VGA monitor on the board's connector: it finds the picture in the sync signals as a
//! real monitor does, after Silinx's (core/compiled-vga.js).
//!
//! * A line starts at each leading edge of HSYNC, a frame at each leading edge of VSYNC.
//!   A sync's active level is its shorter one (either polarity works).
//! * The mode is told by the line's period: 1040 cycles of the board's 50 MHz is VESA
//!   800 x 600 at 72 Hz (a 50 MHz pixel clock); anything else is taken for the 640 x 480
//!   timing (800 pixels a line, 525 lines) at whatever pixel clock the line's period gives
//!   (25 MHz: 1600 cycles a line).
//! * The picture is kept at [`W`] x [`H`]: each of its pixels the average colour of the part
//!   of the screen it covers (a 640 x 480 picture's 2 x 2 pixels, a 320 x 240 one's own).
//!
//! The colours are the Nexys 2's resistor DAC: 3 bits of red, 3 of green, 2 of blue.

use std::sync::Arc;

/// The picture's size.
pub const W: usize = 320;
pub const H: usize = 240;

/// A finished frame: `W * H` pixels, RGB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub rgb: Vec<[u8; 3]>,
    /// Frames since the monitor saw a signal.
    pub frame: u64,
}

/// What the monitor says.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Status {
    /// No sync seen (yet, or for a while).
    #[default]
    NoSignal,
    /// The syncs change but give no picture: line period, lines per frame.
    OutOfRange { line_hz: f64, frame_hz: f64 },
    /// A picture: the mode's name ("640x480"), its rates.
    Mode { name: &'static str, line_hz: f64, frame_hz: f64 },
}

impl Status {
    pub fn text(&self) -> String {
        match self {
            Status::NoSignal => "No signal".into(),
            Status::OutOfRange { line_hz, frame_hz } => {
                format!("Out of range: {:.2} kHz / {:.1} Hz", line_hz / 1e3, frame_hz)
            }
            Status::Mode { name, line_hz, frame_hz } => {
                format!("{name} · {:.2} kHz / {:.2} Hz", line_hz / 1e3, frame_hz)
            }
        }
    }
}

/// The geometry of a mode, in pixels and lines from the syncs' leading edges.
struct Mode {
    name: &'static str,
    total_w: f64,
    before_x: f64,
    w: f64,
    before_y: i64,
    h: i64,
}

const VGA640: Mode =
    Mode { name: "640x480", total_w: 800.0, before_x: 144.0, w: 640.0, before_y: 35, h: 480 };
const SVGA800: Mode =
    Mode { name: "800x600", total_w: 1040.0, before_x: 184.0, w: 800.0, before_y: 29, h: 600 };

/// One sync signal's edges.
#[derive(Debug, Clone, Default)]
struct Sync {
    level: bool,
    rise: Option<u64>,
    fall: Option<u64>,
    high: u64,
    low: u64,
    /// The last leading edge.
    lead: Option<u64>,
    /// Cycles between the last two leading edges.
    period: u64,
}

impl Sync {
    /// The level changed at `t`: whether it is a leading edge.
    fn edge(&mut self, t: u64, level: bool) -> bool {
        if level == self.level {
            return false;
        }
        self.level = level;
        if level {
            if let Some(f) = self.fall {
                self.low = t - f;
            }
            self.rise = Some(t);
        } else {
            if let Some(r) = self.rise {
                self.high = t - r;
            }
            self.fall = Some(t);
        }
        // Active low until both levels were measured, then the shorter one.
        let active_high = self.high > 0 && self.low > 0 && self.high < self.low;
        if level == active_high {
            if let Some(l) = self.lead {
                self.period = t - l;
            }
            self.lead = Some(t);
            return true;
        }
        false
    }
}

/// The monitor.
#[derive(Debug)]
pub struct Monitor {
    hs: Sync,
    vs: Sync,
    /// The colour on the pins (RGB 3:3:2 as the DAC: r 0..7, g 0..7, b 0..3) since `since`.
    color: (u8, u8, u8),
    since: u64,
    /// The row of the picture being drawn (`None`: outside it).
    row: Option<usize>,
    /// Per pixel: red, green, blue sums weighted by time, and the time.
    acc: Vec<[f32; 4]>,
    /// The last finished frame.
    pub screen: Option<Arc<Screen>>,
    pub status: Status,
    frames: u64,
    /// The last time the syncs changed.
    last_sync: u64,
}

impl Default for Monitor {
    fn default() -> Self {
        Monitor {
            hs: Sync::default(),
            vs: Sync::default(),
            color: (0, 0, 0),
            since: 0,
            row: None,
            acc: vec![[0.0; 4]; W * H],
            screen: None,
            status: Status::NoSignal,
            frames: 0,
            last_sync: 0,
        }
    }
}

impl Monitor {
    fn mode(&self) -> Option<&'static Mode> {
        let l = self.hs.period;
        if l == 0 {
            return None;
        }
        Some(if (1000..=1080).contains(&l) && self.lines() > 600 { &SVGA800 } else { &VGA640 })
    }

    /// Lines per frame (0: not measured).
    fn lines(&self) -> u64 {
        if self.hs.period == 0 {
            0
        } else {
            (self.vs.period as f64 / self.hs.period as f64).round() as u64
        }
    }

    /// The pins changed at cycle `t`: HSYNC, VSYNC, the colour (r 0..7, g 0..7, b 0..3).
    pub fn feed(&mut self, t: u64, hs: bool, vs: bool, color: (u8, u8, u8)) {
        self.paint(t);
        self.color = color;
        if vs != self.vs.level {
            self.last_sync = t;
            if self.vs.edge(t, vs) {
                self.frame_done();
            }
        }
        if hs != self.hs.level {
            self.last_sync = t;
            if self.hs.edge(t, hs) {
                self.new_line(t);
            }
        }
    }

    /// Nothing changed until `t`: the picture so far, the signal lost after 100 ms of no sync.
    pub fn flush(&mut self, t: u64) {
        self.paint(t);
        if t.saturating_sub(self.last_sync) > super::CLOCK_HZ / 10 && self.status != Status::NoSignal {
            self.status = Status::NoSignal;
            self.screen = None;
            self.frames = 0;
        }
    }

    fn new_line(&mut self, t: u64) {
        let (Some(mode), Some(vlead)) = (self.mode(), self.vs.lead) else {
            self.row = None;
            return;
        };
        let l = self.hs.period;
        let line = ((t - vlead) / l) as i64 + 1 - mode.before_y;
        self.row = (0..mode.h).contains(&line).then(|| (line as usize * H) / mode.h as usize);
    }

    /// The colour since `since`, on the current line, up to `t`.
    fn paint(&mut self, t: u64) {
        let from = std::mem::replace(&mut self.since, t);
        let (Some(row), Some(mode), Some(lead)) = (self.row, self.mode(), self.hs.lead) else { return };
        if t <= from || from < lead {
            return;
        }
        // Pixels of the picture's row per cycle.
        let l = self.hs.period as f64;
        let px = mode.total_w / l * W as f64 / mode.w;
        let x0 = ((from - lead) as f64 * mode.total_w / l - mode.before_x) * W as f64 / mode.w;
        let x1 = x0 + (t - from) as f64 * px;
        let (a, b) = (x0.max(0.0), x1.min(W as f64));
        if a >= b {
            return;
        }
        let (r, g, bl) = self.color;
        let c = [r as f32 / 7.0, g as f32 / 7.0, bl as f32 / 3.0];
        let base = row * W;
        let mut x = a;
        while x < b {
            let i = x.floor() as usize;
            let next = (i as f64 + 1.0).min(b);
            let wgt = (next - x) as f32;
            let p = &mut self.acc[base + i.min(W - 1)];
            p[0] += c[0] * wgt;
            p[1] += c[1] * wgt;
            p[2] += c[2] * wgt;
            p[3] += wgt;
            x = next;
        }
    }

    fn frame_done(&mut self) {
        let lines = self.lines();
        let line_hz = if self.hs.period > 0 { super::CLOCK_HZ as f64 / self.hs.period as f64 } else { 0.0 };
        let frame_hz = if self.vs.period > 0 { super::CLOCK_HZ as f64 / self.vs.period as f64 } else { 0.0 };
        let mode = self.mode();
        // A monitor's range: 15 to 100 kHz lines, 40 to 120 Hz frames, enough lines.
        let ok = mode.is_some_and(|m| lines as i64 >= m.before_y + m.h)
            && (15e3..100e3).contains(&line_hz)
            && (40.0..120.0).contains(&frame_hz);
        if ok {
            let m = mode.unwrap();
            self.frames += 1;
            let rgb = self
                .acc
                .iter()
                .map(|p| {
                    if p[3] <= 0.0 {
                        [0, 0, 0]
                    } else {
                        let f = |k: usize| ((p[k] / p[3]).clamp(0.0, 1.0) * 255.0).round() as u8;
                        [f(0), f(1), f(2)]
                    }
                })
                .collect();
            self.screen = Some(Arc::new(Screen { rgb, frame: self.frames }));
            self.status = Status::Mode { name: m.name, line_hz, frame_hz };
        } else if self.vs.period > 0 {
            self.status = Status::OutOfRange { line_hz, frame_hz };
            self.screen = None;
        }
        for p in self.acc.iter_mut() {
            *p = [0.0; 4];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 640 x 480 at 60 Hz picture (25 MHz pixels: 2 cycles each), active-low syncs,
    /// counters from the start of the visible part as most designs have them; the colour
    /// of pixel (x, y) from `f`.
    fn frames(m: &mut Monitor, n: usize, f: impl Fn(u32, u32) -> (u8, u8, u8)) {
        let mut t = 0u64;
        let mut last = (true, true, (9, 9, 9));
        for _ in 0..n {
            for y in 0..525u32 {
                for x in 0..800u32 {
                    let hs = !(656..752).contains(&x);
                    let vs = !(490..492).contains(&y);
                    let c = if x < 640 && y < 480 { f(x, y) } else { (0, 0, 0) };
                    if (hs, vs, c) != last {
                        m.feed(t, hs, vs, c);
                        last = (hs, vs, c);
                    }
                    t += 2;
                }
            }
        }
        m.flush(t);
    }

    #[test]
    fn finds_a_640x480_picture() {
        let mut m = Monitor::default();
        // Left half red, right half blue; a one-pixel white line at y = 100.
        frames(&mut m, 3, |x, y| {
            if y == 100 {
                (7, 7, 3)
            } else if x < 320 {
                (7, 0, 0)
            } else {
                (0, 0, 3)
            }
        });
        assert!(matches!(m.status, Status::Mode { name: "640x480", .. }), "{:?}", m.status);
        let s = m.screen.clone().unwrap();
        let at = |x: usize, y: usize| s.rgb[y * W + x];
        assert_eq!(at(10, 10), [255, 0, 0]);
        assert_eq!(at(300, 200), [0, 0, 255]);
        assert_eq!(at(0, 0), [255, 0, 0], "the first pixel");
        assert_eq!(at(W - 1, H - 1), [0, 0, 255], "the last pixel");
        // The white line is half of picture row 50 (two lines): half white.
        assert_eq!(at(10, 50), [255, 128, 128]);
        if let Status::Mode { frame_hz, .. } = m.status {
            assert!((frame_hz - 59.52).abs() < 0.1, "{frame_hz}");
        }
    }

    #[test]
    fn no_signal_then_out_of_range() {
        let mut m = Monitor::default();
        m.flush(10_000_000);
        assert_eq!(m.status, Status::NoSignal);
        // A line every 100 cycles: 500 kHz.
        let mut t = 0;
        for k in 0..100_000u64 {
            m.feed(t, k % 2 == 0, (k / 1000) % 2 == 0, (0, 0, 0));
            t += 50;
        }
        assert!(matches!(m.status, Status::OutOfRange { .. }), "{:?}", m.status);
        assert!(m.screen.is_none());
    }
}
