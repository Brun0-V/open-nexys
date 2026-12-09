//! The oscilloscope's window: four channels, each on a pin of the board (the design's
//! outputs and the inputs it reads), a colour of the VGA connector or a PmodDA2's output;
//! a timebase in the 1-2-5 series; a trigger on an edge of a channel (Auto: the latest
//! stretch when there is no edge; Normal: only triggered screens; Single: one, then it
//! stops); each digital channel's frequency and duty cycle, each analog one's range.

use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use open_nexys_core::emulate::{Capture, Module, Modules, Probe, ScopeRequest, CHANNELS, CLOCK_HZ, PMODS};

use super::{Info, Shared};

const COLORS: [Color32; CHANNELS] = [
    Color32::from_rgb(0xf5, 0xd3, 0x2c),
    Color32::from_rgb(0x3c, 0xd2, 0xf0),
    Color32::from_rgb(0xf0, 0x5a, 0xc8),
    Color32::from_rgb(0x5a, 0xe6, 0x6e),
];
const DIVS: f32 = 10.0;
/// Seconds per division: 100 ns .. 1 s.
fn timebase(i: usize) -> f64 {
    let m = [1.0, 2.0, 5.0][i % 3];
    m * 1e-7 * 10f64.powi((i / 3) as i32)
}
const TIMEBASES: usize = 22;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    Normal,
    Single,
}

pub struct ScopeView {
    pub open: bool,
    tb: usize,
    /// Trigger channel and edge (rising: true); `None`: free running.
    trigger: Option<(usize, bool)>,
    level: f32,
    at: f32,
    mode: Mode,
    running: bool,
    /// The screen shown.
    shown: Option<Capture>,
    /// The canvas's width last drawn (the columns to ask for).
    width: f32,
    probes: [Probe; CHANNELS],
}

impl Default for ScopeView {
    fn default() -> Self {
        ScopeView {
            open: false,
            // 10 µs / div.
            tb: 6,
            trigger: Some((0, true)),
            level: 0.5,
            at: 0.5,
            mode: Mode::Auto,
            running: true,
            shown: None,
            width: 600.0,
            probes: [Probe::Off; CHANNELS],
        }
    }
}

impl ScopeView {
    pub fn show(&mut self, ctx: &egui::Context, shared: &Arc<Mutex<Shared>>, info: &Info, modules: &Modules) {
        let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
        if std::mem::take(&mut sh.show_scope) {
            self.open = true;
        }
        if !self.open {
            sh.scope = None;
            return;
        }
        if sh.probes != self.probes {
            // Changed elsewhere (a module's 📈) or here: a new record.
            self.probes = sh.probes;
            self.shown = None;
        }
        // The latest screen, per the mode.
        if let Some(c) = sh.capture.take() {
            if self.running && c.span == self.span() {
                match self.mode {
                    Mode::Auto => self.shown = Some(c),
                    Mode::Normal if c.triggered => self.shown = Some(c),
                    Mode::Single if c.triggered => {
                        self.shown = Some(c);
                        self.running = false;
                    }
                    _ => {}
                }
            }
        }
        let mut open = self.open;
        egui::Window::new("Oscilloscope")
            .id(egui::Id::new("emulator-scope-window"))
            .open(&mut open)
            .default_size([720.0, 520.0])
            .resizable(true)
            .show(ctx, |ui| self.contents(ui, &mut sh, info, modules));
        self.open = open;
        sh.probes = self.probes;
        sh.scope = (self.open && self.running).then(|| ScopeRequest {
            span: self.span(),
            trigger: self.trigger.filter(|(c, _)| self.probes[*c] != Probe::Off),
            level: self.level,
            at: self.at,
            columns: (self.width as usize).clamp(50, 2000),
        });
        if self.open && self.running {
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }

    fn span(&self) -> u64 {
        ((timebase(self.tb) * DIVS as f64 * CLOCK_HZ as f64).round() as u64).max(1)
    }

    fn contents(&mut self, ui: &mut egui::Ui, sh: &mut Shared, info: &Info, modules: &Modules) {
        // Channels.
        egui::Grid::new("scope-channels").num_columns(2).spacing([6.0, 3.0]).show(ui, |ui| {
            for k in 0..CHANNELS {
                ui.colored_label(COLORS[k], format!("CH{}", k + 1));
                let mut p = self.probes[k];
                egui::ComboBox::from_id_salt(("scope-ch", k))
                    .width(260.0)
                    .selected_text(probe_name(p, info))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut p, Probe::Off, "Off");
                        ui.separator();
                        for i in 0..open_nexys_core::emulate::OUTPUTS {
                            if info.drives >> i & 1 == 1 {
                                let o = Probe::Pin(i as u8);
                                ui.selectable_value(&mut p, o, probe_name(o, info));
                            }
                        }
                        ui.separator();
                        for i in 0..open_nexys_core::emulate::INPUTS {
                            if info.reads >> i & 1 == 1 {
                                let o = Probe::Pin(64 + i as u8);
                                ui.selectable_value(&mut p, o, probe_name(o, info));
                            }
                        }
                        if info.drives >> open_nexys_core::emulate::HSYNC & 1 == 1 {
                            ui.separator();
                            for c in 0..3 {
                                let o = Probe::Vga(c);
                                ui.selectable_value(&mut p, o, probe_name(o, info));
                            }
                        }
                        let mut da2 = vec![];
                        for (c, rows) in modules.iter().enumerate() {
                            for (r, m) in rows.iter().enumerate() {
                                if *m == Module::Da2 {
                                    da2.extend((0..2).map(|k| Probe::Da2(c as u8, r as u8, k)));
                                }
                            }
                        }
                        if !da2.is_empty() {
                            ui.separator();
                            for o in da2 {
                                ui.selectable_value(&mut p, o, probe_name(o, info));
                            }
                        }
                    });
                self.probes[k] = p;
                ui.end_row();
            }
        });
        ui.add_space(4.0);
        // Timebase and trigger.
        ui.horizontal_wrapped(|ui| {
            ui.label("Time/div");
            if ui.small_button("−").clicked() && self.tb > 0 {
                self.tb -= 1;
                self.shown = None;
            }
            ui.monospace(format!("{:>7}", fmt_time(timebase(self.tb))));
            if ui.small_button("+").clicked() && self.tb + 1 < TIMEBASES {
                self.tb += 1;
                self.shown = None;
            }
            ui.separator();
            ui.label("Trigger");
            let mut t = self.trigger;
            egui::ComboBox::from_id_salt("scope-trig")
                .width(70.0)
                .selected_text(match t {
                    None => "none".to_string(),
                    Some((c, _)) => format!("CH{}", c + 1),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut t, None, "none");
                    let edge = t.is_none_or(|x| x.1);
                    for c in 0..CHANNELS {
                        ui.selectable_value(&mut t, Some((c, edge)), format!("CH{}", c + 1));
                    }
                });
            if let Some((c, rising)) = t {
                if ui.selectable_label(rising, "↑").on_hover_text("Rising edge").clicked() {
                    t = Some((c, true));
                }
                if ui.selectable_label(!rising, "↓").on_hover_text("Falling edge").clicked() {
                    t = Some((c, false));
                }
                let volts = self.probes[c].volts();
                let mut v = self.level * volts;
                ui.add(
                    egui::DragValue::new(&mut v).speed(0.01).range(0.0..=volts).suffix(" V").max_decimals(2),
                )
                .on_hover_text("Trigger level");
                self.level = (v / volts).clamp(0.0, 1.0);
            }
            if t != self.trigger {
                self.trigger = t;
                self.shown = None;
            }
            ui.add(egui::Slider::new(&mut self.at, 0.0..=1.0).show_value(false).text("position"))
                .on_hover_text("Where on the screen the trigger is");
        });
        ui.horizontal(|ui| {
            for (m, name, tip) in [
                (Mode::Auto, "Auto", "Show the latest stretch when nothing triggers"),
                (Mode::Normal, "Normal", "Only show triggered screens"),
                (Mode::Single, "Single", "Wait for one trigger, then stop"),
            ] {
                if ui.selectable_label(self.mode == m, name).on_hover_text(tip).clicked() {
                    self.mode = m;
                    if m == Mode::Single {
                        self.running = true;
                        self.shown = None;
                    }
                }
            }
            ui.separator();
            let (label, col) = if self.running {
                ("⏸ Stop", Color32::from_rgb(0x5a, 0xe6, 0x6e))
            } else {
                ("⏵ Run", Color32::from_rgb(0xe6, 0x50, 0x50))
            };
            if ui.button(egui::RichText::new(label).color(col)).clicked() {
                self.running = !self.running;
            }
            let state = match (&self.shown, self.running) {
                (_, false) => "stopped",
                (None, true) if self.mode != Mode::Auto => "waiting for a trigger",
                (Some(c), true) if c.triggered => "triggered",
                (Some(_), true) if self.trigger.is_some() => "auto (no trigger)",
                _ => "running",
            };
            ui.weak(state);
        });
        ui.add_space(4.0);
        let active: Vec<usize> = (0..CHANNELS).filter(|k| self.probes[*k] != Probe::Off).collect();
        let w = ui.available_width().max(200.0);
        let h = (ui.available_height() - 60.0).clamp(160.0, 900.0);
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
        self.width = w;
        self.draw(ui, rect, &active, info, resp.hover_pos());
        // Measures.
        if let Some(c) = &self.shown {
            ui.horizontal_wrapped(|ui| {
                for &k in &active {
                    let p = self.probes[k];
                    let text = if p.digital() {
                        match c.measures[k] {
                            Some((f, duty)) => format!("{} · {:.1} %", fmt_freq(f), duty * 100.0),
                            None => "—".to_string(),
                        }
                    } else {
                        let (lo, hi) = c
                            .columns
                            .iter()
                            .map(|x| x[k])
                            .filter(|x| !x.0.is_nan())
                            .fold((f32::MAX, f32::MIN), |a, x| (a.0.min(x.0), a.1.max(x.1)));
                        if lo > hi {
                            "—".to_string()
                        } else {
                            let v = p.volts();
                            format!("{:.3}..{:.3} V (Vpp {:.3} V)", lo * v, hi * v, (hi - lo) * v)
                        }
                    };
                    ui.colored_label(COLORS[k], format!("CH{}: {text}", k + 1));
                    ui.add_space(8.0);
                }
            });
            if c.oldest > c.start {
                ui.weak(
                    "The record does not reach back this far yet (or has wrapped): the left part is empty.",
                );
            }
        }
        let _ = sh;
    }

    fn draw(&self, ui: &egui::Ui, rect: Rect, active: &[usize], info: &Info, hover: Option<Pos2>) {
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 4.0, Color32::from_rgb(0x0c, 0x10, 0x0e));
        let grid = Stroke::new(1.0_f32, Color32::from_rgb(0x26, 0x30, 0x2a));
        for i in 1..DIVS as usize {
            let x = rect.left() + rect.width() * i as f32 / DIVS;
            p.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], grid);
        }
        let font = FontId::monospace(11.0);
        if active.is_empty() {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "No channel on: pick a pin above",
                font,
                Color32::GRAY,
            );
            return;
        }
        let lane = rect.height() / active.len() as f32;
        let span = self.span();
        let cap = self.shown.as_ref();
        // The trigger's place.
        if self.trigger.is_some() {
            let x = rect.left() + rect.width() * self.at;
            p.line_segment(
                [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                Stroke::new(1.0_f32, Color32::from_rgb(0x60, 0x50, 0x20)),
            );
        }
        for (li, &k) in active.iter().enumerate() {
            let top = rect.top() + lane * li as f32;
            let (y0, y1) = (top + lane - 6.0, top + 14.0);
            let y = |v: f32| y0 + (y1 - y0) * v;
            if li > 0 {
                p.line_segment([Pos2::new(rect.left(), top), Pos2::new(rect.right(), top)], grid);
            }
            p.line_segment(
                [Pos2::new(rect.left(), y(0.0)), Pos2::new(rect.right(), y(0.0))],
                Stroke::new(1.0_f32, Color32::from_rgb(0x1c, 0x24, 0x20)),
            );
            p.text(
                Pos2::new(rect.left() + 4.0, top + 2.0),
                egui::Align2::LEFT_TOP,
                format!("CH{} {}", k + 1, probe_name(self.probes[k], info)),
                font.clone(),
                COLORS[k],
            );
            if let Some((tc, _)) = self.trigger {
                if tc == k {
                    let ly = y(self.level);
                    p.line_segment(
                        [Pos2::new(rect.right() - 10.0, ly), Pos2::new(rect.right(), ly)],
                        Stroke::new(2.0_f32, COLORS[k]),
                    );
                }
            }
            let Some(c) = cap else { continue };
            let n = c.columns.len().max(1);
            let dx = rect.width() / n as f32;
            let stroke = Stroke::new(1.5_f32, COLORS[k]);
            let mut prev: Option<(f32, f32)> = None;
            for (i, col) in c.columns.iter().enumerate() {
                let (lo, hi) = col[k];
                if lo.is_nan() {
                    prev = None;
                    continue;
                }
                let x = rect.left() + dx * (i as f32 + 0.5);
                if let Some((plo, phi)) = prev {
                    // Joined to the column before: flat where both are flat, an edge where not.
                    let a = lo.min(phi);
                    let b = hi.max(plo);
                    if plo == phi && lo == hi && plo == lo {
                        p.line_segment([Pos2::new(x - dx, y(lo)), Pos2::new(x, y(lo))], stroke);
                    } else {
                        p.line_segment(
                            [
                                Pos2::new(x - dx, y(phi.min(plo.max(lo)))),
                                Pos2::new(x, y(phi.min(plo.max(lo)))),
                            ],
                            stroke,
                        );
                        p.line_segment([Pos2::new(x, y(a)), Pos2::new(x, y(b))], stroke);
                    }
                } else if lo != hi {
                    p.line_segment([Pos2::new(x, y(lo)), Pos2::new(x, y(hi))], stroke);
                }
                prev = Some((lo, hi));
            }
        }
        // The timebase, and the time under the pointer (from the trigger).
        p.text(
            rect.right_bottom() - Vec2::new(4.0, 2.0),
            egui::Align2::RIGHT_BOTTOM,
            format!("{}/div", fmt_time(timebase(self.tb))),
            font.clone(),
            Color32::GRAY,
        );
        if let Some(h) = hover {
            let f = (h.x - rect.left()) / rect.width();
            p.line_segment(
                [Pos2::new(h.x, rect.top()), Pos2::new(h.x, rect.bottom())],
                Stroke::new(1.0_f32, Color32::from_gray(90)),
            );
            let secs = (f - self.at) as f64 * span as f64 / CLOCK_HZ as f64;
            p.text(
                Pos2::new(h.x + 4.0, rect.bottom() - 2.0),
                egui::Align2::LEFT_BOTTOM,
                format!("{}{}", if secs >= 0.0 { "+" } else { "−" }, fmt_time(secs.abs())),
                font,
                Color32::LIGHT_GRAY,
            );
        }
    }
}

/// A probe's name: the board's for the pin, and the design's port on it.
fn probe_name(p: Probe, info: &Info) -> String {
    match p {
        Probe::Off => "Off".to_string(),
        Probe::Pin(i) if (i as usize) < 64 => {
            let i = i as usize;
            let pins = info.board.output_pins();
            let (name, pin) = pins.get(i).cloned().unwrap_or_default();
            match info.out_ports.get(i).cloned().flatten() {
                Some(port) => format!("{name} ({pin}) · {port}"),
                None => format!("{name} ({pin})"),
            }
        }
        Probe::Pin(i) => {
            let i = i as usize - 64;
            let pins = info.board.input_pins();
            let (name, pin) = pins.get(i).cloned().unwrap_or_default();
            match info.in_ports.get(i).cloned().flatten() {
                Some(port) => format!("{name} ({pin}) · {port}"),
                None => format!("{name} ({pin})"),
            }
        }
        Probe::Vga(c) => format!("VGA {} (analog)", ["red", "green", "blue"][c as usize % 3]),
        Probe::Da2(c, r, k) => format!(
            "{} DA2 {} out {}",
            PMODS[c as usize % 4],
            if r == 0 { "1–4" } else { "7–10" },
            if k == 0 { "A" } else { "B" }
        ),
    }
}

fn fmt_time(s: f64) -> String {
    let (v, u) = if s >= 1.0 {
        (s, "s")
    } else if s >= 1e-3 {
        (s * 1e3, "ms")
    } else if s >= 1e-6 {
        (s * 1e6, "µs")
    } else {
        (s * 1e9, "ns")
    };
    let t = format!("{v:.3}");
    let t = t.trim_end_matches('0').trim_end_matches('.');
    format!("{t} {u}")
}

fn fmt_freq(f: f64) -> String {
    if f >= 1e6 {
        format!("{:.4} MHz", f / 1e6)
    } else if f >= 1e3 {
        format!("{:.4} kHz", f / 1e3)
    } else {
        format!("{f:.3} Hz")
    }
}
