//! The waveform window: the signals of a simulation over time, with a cursor that reads
//! their values, and the testbench's `assert`/`report` messages marked where they fired.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Shape, Stroke, Vec2};
use open_nexys_core::sim::{Report, ReportSeverity};
use open_nexys_core::wave::{format_tick, format_time, tick_step, Level, Radix, ScopeKind, SignalKind, Wave};

const ROW_H: f32 = 26.0;
const RULER_H: f32 = 22.0;
const MAX_MATCHES: usize = 300;

struct Row {
    sig: usize,
    radix: Radix,
}

enum Drag {
    Pan,
    /// Moving a row by its name.
    Row(usize),
}

pub struct WaveView {
    pub open: bool,
    wave: Wave,
    path: PathBuf,
    title: String,
    reports: Vec<Report>,
    rows: Vec<Row>,
    selected: Option<usize>,
    filter: String,
    /// Time at the left edge and across the plot, in fs.
    t0: f64,
    span: f64,
    /// Show the whole run next frame.
    fit: bool,
    cursor: Option<u64>,
    /// Rows scrolled out of view at the top, in points.
    scroll: f32,
    drag: Option<Drag>,
    /// The row a context menu is open for.
    menu_row: Option<usize>,
    /// The last click was inside this window: arrow keys and Delete act on it.
    focused: bool,
    /// Surfer or GTKWave, when installed.
    viewer: Option<PathBuf>,
}

struct Palette {
    bg: Color32,
    ruler: Color32,
    row_alt: Color32,
    selected: Color32,
    grid: Color32,
    text: Color32,
    weak: Color32,
    wave: Color32,
    high_fill: Color32,
    bus_fill: Color32,
    unknown: Color32,
    unknown_fill: Color32,
    z: Color32,
    dense: Color32,
    cursor: Color32,
    warning: Color32,
    note: Color32,
}

impl Palette {
    fn new(dark: bool) -> Self {
        if dark {
            Palette {
                bg: Color32::from_rgb(24, 26, 30),
                ruler: Color32::from_rgb(36, 39, 45),
                row_alt: Color32::from_rgb(29, 31, 36),
                selected: Color32::from_rgb(42, 52, 72),
                grid: Color32::from_gray(48),
                text: Color32::from_gray(225),
                weak: Color32::from_gray(150),
                wave: Color32::from_rgb(90, 210, 130),
                high_fill: Color32::from_rgba_unmultiplied(90, 210, 130, 36),
                bus_fill: Color32::from_rgb(34, 62, 46),
                unknown: Color32::from_rgb(240, 90, 90),
                unknown_fill: Color32::from_rgba_unmultiplied(240, 90, 90, 60),
                z: Color32::from_rgb(230, 200, 80),
                dense: Color32::from_rgba_unmultiplied(90, 210, 130, 110),
                cursor: Color32::from_rgb(255, 210, 60),
                warning: Color32::from_rgb(240, 160, 60),
                note: Color32::from_rgb(110, 150, 210),
            }
        } else {
            Palette {
                bg: Color32::from_rgb(250, 250, 252),
                ruler: Color32::from_rgb(234, 236, 240),
                row_alt: Color32::from_rgb(243, 244, 247),
                selected: Color32::from_rgb(214, 228, 250),
                grid: Color32::from_gray(222),
                text: Color32::from_gray(25),
                weak: Color32::from_gray(100),
                wave: Color32::from_rgb(20, 130, 60),
                high_fill: Color32::from_rgba_unmultiplied(20, 130, 60, 30),
                bus_fill: Color32::from_rgb(222, 242, 228),
                unknown: Color32::from_rgb(200, 40, 40),
                unknown_fill: Color32::from_rgba_unmultiplied(200, 40, 40, 45),
                z: Color32::from_rgb(170, 125, 0),
                dense: Color32::from_rgba_unmultiplied(20, 130, 60, 90),
                cursor: Color32::from_rgb(220, 110, 0),
                warning: Color32::from_rgb(200, 110, 0),
                note: Color32::from_rgb(60, 100, 165),
            }
        }
    }

    fn report(&self, s: ReportSeverity) -> Color32 {
        match s {
            ReportSeverity::Note => self.note,
            ReportSeverity::Warning => self.warning,
            ReportSeverity::Error | ReportSeverity::Failure => self.unknown,
        }
    }
}

impl WaveView {
    /// Open a waveform file; `stop` (fs) extends the view to the simulation's stop time.
    pub fn open_file(path: &Path, reports: Vec<Report>, stop: Option<u64>) -> Result<Self, String> {
        let wave = Wave::open(path)?;
        Ok(Self::new(wave, path, reports, stop))
    }

    pub fn new(mut wave: Wave, path: &Path, reports: Vec<Report>, stop: Option<u64>) -> Self {
        extend_end(&mut wave, &reports, stop);
        let rows: Vec<Row> =
            wave.default_signals().into_iter().map(|sig| Row { sig, radix: Radix::Hex }).collect();
        let mut v = WaveView {
            open: true,
            title: title_of(&wave, path),
            wave,
            path: path.to_path_buf(),
            reports,
            rows,
            selected: None,
            filter: String::new(),
            t0: 0.0,
            span: 1.0,
            fit: true,
            cursor: None,
            scroll: 0.0,
            drag: None,
            menu_row: None,
            focused: false,
            viewer: open_nexys_core::sim::find_viewer(),
        };
        v.load_rows();
        v
    }

    /// A new run of the simulation: keep the signals shown (by name), the radixes and the view.
    pub fn replace(&mut self, mut wave: Wave, path: &Path, reports: Vec<Report>, stop: Option<u64>) {
        extend_end(&mut wave, &reports, stop);
        let mut rows: Vec<Row> = self
            .rows
            .iter()
            .filter_map(|r| wave.find(&self.wave.signals[r.sig].path).map(|sig| Row { sig, radix: r.radix }))
            .collect();
        if rows.is_empty() {
            rows = wave.default_signals().into_iter().map(|sig| Row { sig, radix: Radix::Hex }).collect();
            self.fit = true;
        }
        if self.t0 > wave.end as f64 {
            self.fit = true;
        }
        self.title = title_of(&wave, path);
        self.wave = wave;
        self.path = path.to_path_buf();
        self.reports = reports;
        self.rows = rows;
        self.selected = self.selected.filter(|&s| s < self.rows.len());
        self.cursor = self.cursor.filter(|&c| c <= self.wave.end);
        self.drag = None;
        self.open = true;
        self.load_rows();
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_rows(&mut self) {
        let sigs: Vec<usize> = self.rows.iter().map(|r| r.sig).collect();
        self.wave.load(&sigs);
    }

    fn toggle(&mut self, sig: usize) {
        if let Some(i) = self.rows.iter().position(|r| r.sig == sig) {
            self.remove_row(i);
        } else {
            self.add(&[sig]);
        }
    }

    fn add(&mut self, sigs: &[usize]) {
        let new: Vec<usize> =
            sigs.iter().copied().filter(|s| !self.rows.iter().any(|r| r.sig == *s)).collect();
        self.wave.load(&new);
        self.rows.extend(new.into_iter().map(|sig| Row { sig, radix: Radix::Hex }));
    }

    fn remove_row(&mut self, i: usize) {
        self.rows.remove(i);
        self.selected = match self.selected {
            Some(s) if s == i => None,
            Some(s) if s > i => Some(s - 1),
            s => s,
        };
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        let shown = egui::Window::new(format!("Waveform: {}", self.title))
            .id(egui::Id::new("wave-window"))
            .open(&mut open)
            .default_size((ctx.screen_rect().size() * 0.9).min(egui::vec2(1500.0, 800.0)))
            .resizable(true)
            .collapsible(true)
            .show(ctx, |ui| {
                self.toolbar(ui);
                ui.separator();
                egui::SidePanel::left("wave-signals")
                    .resizable(true)
                    .default_width(210.0)
                    .show_inside(ui, |ui| self.tree(ui));
                egui::CentralPanel::default().show_inside(ui, |ui| self.canvas(ui));
            });
        if let Some(r) = shown {
            if ctx.input(|i| i.pointer.any_pressed()) {
                let p = ctx.input(|i| i.pointer.interact_pos());
                self.focused = p.is_some_and(|p| r.response.rect.contains(p));
            }
        }
        self.open = open;
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("⬌ Fit").on_hover_text("Show the whole run (F)").clicked() {
                self.fit = true;
            }
            if ui.button("➕").on_hover_text("Zoom in (+, or Ctrl+scroll)").clicked() {
                self.zoom_by(0.5, None);
            }
            if ui.button("➖").on_hover_text("Zoom out (-)").clicked() {
                self.zoom_by(2.0, None);
            }
            ui.separator();
            match self.cursor {
                Some(c) => {
                    ui.label(format!("Cursor {}", format_time(c)));
                }
                None => {
                    ui.weak("Click the waveform to place the cursor");
                }
            }
            if let Some(r) = self.selected.and_then(|i| self.rows.get(i)) {
                let sig = r.sig;
                let name = self.wave.signals[sig].name.clone();
                if ui.small_button("◀").on_hover_text(format!("Previous change of {name} (←)")).clicked()
                {
                    self.step_change(false);
                }
                if ui.small_button("▶").on_hover_text(format!("Next change of {name} (→)")).clicked() {
                    self.step_change(true);
                }
                if is_bus(self.wave.signals[sig].kind) {
                    let i = self.selected.unwrap();
                    egui::ComboBox::from_id_salt("wave-radix")
                        .selected_text(self.rows[i].radix.label())
                        .show_ui(ui, |ui| {
                            for r in Radix::ALL {
                                ui.selectable_value(&mut self.rows[i].radix, r, r.label());
                            }
                        });
                }
            }
            if !self.reports.is_empty() {
                ui.separator();
                let worst = self.reports.iter().map(|r| r.severity).max().unwrap();
                let pal = Palette::new(ui.visuals().dark_mode);
                let n = self.reports.len();
                ui.label(
                    RichText::new(format!("{n} report{}", if n == 1 { "" } else { "s" }))
                        .color(pal.report(worst)),
                )
                .on_hover_text("assert/report messages; they are marked on the time ruler");
                if ui.small_button("◀").on_hover_text("Previous report").clicked() {
                    self.step_report(false);
                }
                if ui.small_button("▶").on_hover_text("Next report").clicked() {
                    self.step_report(true);
                }
            }
            if let Some(v) = self.viewer.clone() {
                ui.separator();
                let name = v.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                if ui.button(format!("Open in {name}")).clicked() {
                    let _ = open_nexys_core::sim::open_viewer(&v, &self.path);
                }
            }
        });
    }

    fn tree(&mut self, ui: &mut egui::Ui) {
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text("Filter signals")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);
        let mut toggle = None;
        let mut add_all = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let filter = self.filter.trim().to_ascii_lowercase();
            if !filter.is_empty() {
                let hits: Vec<usize> = (0..self.wave.signals.len())
                    .filter(|&i| self.wave.signals[i].path.to_ascii_lowercase().contains(&filter))
                    .take(MAX_MATCHES)
                    .collect();
                if hits.is_empty() {
                    ui.weak("No signal matches");
                }
                for i in hits {
                    let shown = self.rows.iter().any(|r| r.sig == i);
                    let s = &self.wave.signals[i];
                    if ui.selectable_label(shown, &s.path).on_hover_text(describe(s)).clicked() {
                        toggle = Some(i);
                    }
                }
                return;
            }
            for (n, &root) in self.wave.roots.iter().enumerate() {
                let s = &self.wave.scopes[root];
                if s.kind == ScopeKind::Package && s.signals.is_empty() && s.scopes.is_empty() {
                    continue;
                }
                self.scope_ui(ui, root, n == 0 || s.kind == ScopeKind::Design, &mut toggle, &mut add_all);
            }
        });
        if let Some(i) = toggle {
            self.toggle(i);
        }
        if let Some(sigs) = add_all {
            self.add(&sigs);
        }
    }

    fn scope_ui(
        &self,
        ui: &mut egui::Ui,
        scope: usize,
        open: bool,
        toggle: &mut Option<usize>,
        add_all: &mut Option<Vec<usize>>,
    ) {
        let s = &self.wave.scopes[scope];
        let icon = match s.kind {
            ScopeKind::Design => "▣",
            ScopeKind::Process => "⚙",
            ScopeKind::Package => "📦",
            _ => "▫",
        };
        egui::CollapsingHeader::new(format!("{icon} {}", s.name))
            .id_salt(("wave-scope", &s.path))
            .default_open(open)
            .show(ui, |ui| {
                if s.signals.len() > 1 && ui.small_button("Show all").clicked() {
                    *add_all = Some(s.signals.clone());
                }
                for &i in &s.signals {
                    let sig = &self.wave.signals[i];
                    let shown = self.rows.iter().any(|r| r.sig == i);
                    let label = match sig.range {
                        Some((m, l)) => format!("{} [{m}:{l}]", sig.name),
                        None => sig.name.clone(),
                    };
                    if ui.selectable_label(shown, label).on_hover_text(describe(sig)).clicked() {
                        *toggle = Some(i);
                    }
                }
                for &c in &s.scopes {
                    self.scope_ui(ui, c, false, toggle, add_all);
                }
            });
    }

    /// Zoom by `factor` (below 1 zooms in) around time `at`, else the cursor or the centre.
    fn zoom_by(&mut self, factor: f64, at: Option<(f64, f64)>) {
        let (t, frac) = at.unwrap_or_else(|| match self.cursor {
            Some(c) if (c as f64) >= self.t0 && (c as f64) <= self.t0 + self.span => {
                (c as f64, (c as f64 - self.t0) / self.span)
            }
            _ => (self.t0 + self.span / 2.0, 0.5),
        });
        self.span *= factor;
        self.t0 = t - frac * self.span;
    }

    fn show_time(&mut self, t: u64) {
        let t = t as f64;
        if t < self.t0 || t > self.t0 + self.span {
            self.t0 = t - self.span / 2.0;
        }
    }

    fn step_change(&mut self, forward: bool) {
        let Some(sig) = self.selected.and_then(|i| self.rows.get(i)).map(|r| r.sig) else { return };
        let from = self.cursor.unwrap_or(self.t0.max(0.0) as u64);
        let to = if forward { self.wave.next_change(sig, from) } else { self.wave.prev_change(sig, from) };
        if let Some(t) = to {
            self.cursor = Some(t);
            self.show_time(t);
        }
    }

    fn step_report(&mut self, forward: bool) {
        let from = self.cursor;
        let t = if forward {
            self.reports.iter().map(|r| r.time).find(|&t| from.is_none_or(|c| t > c))
        } else {
            self.reports.iter().rev().map(|r| r.time).find(|&t| from.is_none_or(|c| t < c))
        };
        if let Some(t) = t {
            self.cursor = Some(t);
            self.show_time(t);
        }
    }

    fn keys(&mut self, ui: &egui::Ui) {
        if !self.focused || ui.ctx().wants_keyboard_input() {
            return;
        }
        let pressed = |k| ui.input(|i| i.key_pressed(k) && !i.modifiers.ctrl && !i.modifiers.command);
        if pressed(Key::ArrowRight) {
            self.step_change(true);
        }
        if pressed(Key::ArrowLeft) {
            self.step_change(false);
        }
        if !self.rows.is_empty() {
            if pressed(Key::ArrowDown) {
                self.selected = Some(self.selected.map_or(0, |s| (s + 1).min(self.rows.len() - 1)));
            }
            if pressed(Key::ArrowUp) {
                self.selected = Some(self.selected.map_or(0, |s| s.saturating_sub(1)));
            }
        }
        if pressed(Key::Delete) {
            if let Some(i) = self.selected {
                self.remove_row(i);
            }
        }
        if pressed(Key::Plus) || pressed(Key::Equals) {
            self.zoom_by(0.5, None);
        }
        if pressed(Key::Minus) {
            self.zoom_by(2.0, None);
        }
        if pressed(Key::F) || pressed(Key::Home) {
            self.fit = true;
        }
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        self.keys(ui);
        let pal = Palette::new(ui.visuals().dark_mode);
        let font = FontId::monospace(12.0);
        let cw = ui.fonts(|f| f.glyph_width(&font, '0'));
        let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let full = resp.rect;
        painter.rect_filled(full, 0.0, pal.bg);

        // The name column fits the longest name plus a value read at the cursor.
        let name_chars =
            self.rows.iter().map(|r| row_label(&self.wave, r.sig).chars().count()).max().unwrap_or(8);
        let value_chars = match self.cursor {
            Some(c) => self
                .rows
                .iter()
                .filter_map(|r| self.wave.value_at(r.sig, c, r.radix))
                .map(|v| v.text.chars().count().min(18))
                .max()
                .unwrap_or(0),
            None => 0,
        };
        let name_w =
            ((name_chars + value_chars) as f32 * cw + 28.0).clamp(140.0, (full.width() * 0.45).max(140.0));
        let names = Rect::from_min_max(
            Pos2::new(full.left(), full.top() + RULER_H),
            Pos2::new(full.left() + name_w, full.bottom()),
        );
        let plot = Rect::from_min_max(Pos2::new(names.right(), names.top()), full.max);
        let ruler =
            Rect::from_min_max(Pos2::new(plot.left(), full.top()), Pos2::new(full.right(), plot.top()));
        let w = plot.width().max(1.0) as f64;

        let end = self.wave.end.max(1) as f64;
        if self.fit {
            self.span = end * 1.02;
            self.t0 = 0.0;
            self.fit = false;
        }
        // Down to a femtosecond per pixel; out to a bit past the whole run.
        self.span = self.span.clamp(w, (end * 1.5).max(w));
        self.t0 = self.t0.clamp(-self.span * 0.05, end - self.span * 0.05);

        let content_h = self.rows.len() as f32 * ROW_H;
        let max_scroll = (content_h - names.height() + 8.0).max(0.0);

        // --- input ---------------------------------------------------------------------
        let pointer = resp.hover_pos();
        let t_at = |x: f32, t0: f64, span: f64| t0 + (x - plot.left()) as f64 / w * span;
        if let Some(p) = pointer {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
            if plot.contains(p) || ruler.contains(p) {
                // Scroll (or pinch, or Ctrl+scroll) zooms around the pointer; sideways pans.
                let amount = scroll.y as f64 + (zoom as f64).ln() * 200.0;
                if amount != 0.0 {
                    let t = t_at(p.x, self.t0, self.span);
                    let frac = (p.x - plot.left()) as f64 / w;
                    self.zoom_by((-amount / 400.0).exp(), Some((t, frac)));
                }
                if scroll.x != 0.0 {
                    self.t0 -= scroll.x as f64 / w * self.span;
                }
            } else if names.contains(p) && scroll.y != 0.0 {
                self.scroll -= scroll.y;
            }
        }
        let row_at = |y: f32, scroll: f32| -> Option<usize> {
            let r = ((y - names.top() + scroll) / ROW_H).floor();
            (r >= 0.0).then_some(r as usize)
        };
        if resp.drag_started() {
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or_default();
            self.drag = if names.contains(origin) {
                row_at(origin.y, self.scroll).filter(|&r| r < self.rows.len()).map(Drag::Row)
            } else {
                Some(Drag::Pan)
            };
        }
        let mut drop_at = None;
        match self.drag {
            Some(Drag::Pan) if resp.dragged() => {
                let d = resp.drag_delta();
                self.t0 -= d.x as f64 / w * self.span;
                self.scroll -= d.y;
            }
            Some(Drag::Row(from)) => {
                let y = pointer.or(ui.input(|i| i.pointer.latest_pos())).map_or(names.top(), |p| p.y);
                let to = (((y - names.top() + self.scroll) / ROW_H).round().max(0.0) as usize)
                    .min(self.rows.len());
                if resp.drag_stopped() {
                    let row = self.rows.remove(from);
                    let to = if to > from { to - 1 } else { to };
                    self.rows.insert(to, row);
                    self.selected = Some(to);
                    self.drag = None;
                } else {
                    drop_at = Some(to);
                }
            }
            _ => {}
        }
        if resp.drag_stopped() {
            self.drag = None;
        }
        self.scroll = self.scroll.clamp(0.0, max_scroll);
        self.span = self.span.clamp(w, (end * 1.5).max(w));
        self.t0 = self.t0.clamp(-self.span * 0.05, end - self.span * 0.05);
        let (t0, span) = (self.t0, self.span);
        let x_of = |t: f64| plot.left() + ((t - t0) / span * w) as f32;

        if resp.clicked() || resp.secondary_clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let row = row_at(p.y, self.scroll).filter(|&r| r < self.rows.len() && p.y >= names.top());
                if plot.contains(p) || ruler.contains(p) {
                    let mut t = t_at(p.x, t0, span).max(0.0) as u64;
                    // Snap to a change of the row under the pointer when one is near.
                    if let Some(r) = row {
                        let sig = self.rows[r].sig;
                        let near = [self.wave.prev_change(sig, t + 1), self.wave.next_change(sig, t)]
                            .into_iter()
                            .flatten()
                            .min_by(|a, b| {
                                (x_of(*a as f64) - p.x).abs().total_cmp(&(x_of(*b as f64) - p.x).abs())
                            });
                        if let Some(n) = near.filter(|n| (x_of(*n as f64) - p.x).abs() < 6.0) {
                            t = n;
                        }
                        self.selected = Some(r);
                    }
                    if resp.clicked() {
                        self.cursor = Some(t.min(self.wave.end));
                    }
                } else {
                    self.selected = row;
                }
                self.menu_row = row;
            }
        }
        resp.context_menu(|ui| self.row_menu(ui));

        // --- ruler and grid ------------------------------------------------------------
        painter.rect_filled(
            Rect::from_min_max(full.min, Pos2::new(full.right(), plot.top())),
            0.0,
            pal.ruler,
        );
        let step = tick_step(span / w * 90.0);
        let first = (t0.max(0.0) / step as f64).ceil() as u64 * step;
        let mut t = first;
        while (t as f64) <= t0 + span {
            let x = x_of(t as f64);
            painter.line_segment(
                [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
                Stroke::new(1.0_f32, pal.grid),
            );
            painter.line_segment(
                [Pos2::new(x, ruler.bottom() - 5.0), Pos2::new(x, ruler.bottom())],
                Stroke::new(1.0_f32, pal.weak),
            );
            painter.text(
                Pos2::new(x + 3.0, ruler.center().y - 2.0),
                Align2::LEFT_CENTER,
                format_tick(t, step),
                FontId::proportional(11.0),
                pal.weak,
            );
            t = match t.checked_add(step) {
                Some(n) => n,
                None => break,
            };
        }
        // The end of the run.
        let xe = x_of(end);
        if xe < plot.right() {
            painter.rect_filled(
                Rect::from_min_max(Pos2::new(xe, plot.top()), plot.max),
                0.0,
                pal.ruler.gamma_multiply(0.6),
            );
        }

        // --- rows ----------------------------------------------------------------------
        let tl = t0.max(0.0) as u64;
        let tr = (t0 + span).max(0.0) as u64 + 1;
        let min_dt = (span / w * 1.5) as u64;
        let name_painter = painter.with_clip_rect(names);
        let plot_painter = painter.with_clip_rect(plot);
        for (i, row) in self.rows.iter().enumerate() {
            let top = names.top() + i as f32 * ROW_H - self.scroll;
            if top > full.bottom() || top + ROW_H < names.top() {
                continue;
            }
            let band = Rect::from_min_max(Pos2::new(full.left(), top), Pos2::new(full.right(), top + ROW_H));
            if self.selected == Some(i) {
                name_painter.rect_filled(band, 0.0, pal.selected);
                plot_painter.rect_filled(band, 0.0, pal.selected.gamma_multiply(0.5));
            } else if i % 2 == 1 {
                name_painter.rect_filled(band, 0.0, pal.row_alt);
            }
            let sig = &self.wave.signals[row.sig];
            name_painter.text(
                Pos2::new(names.left() + 8.0, band.center().y),
                Align2::LEFT_CENTER,
                row_label(&self.wave, row.sig),
                font.clone(),
                pal.text,
            );
            if let Some(v) = self.cursor.and_then(|c| self.wave.value_at(row.sig, c, row.radix)) {
                let color = match v.level {
                    Level::Unknown => pal.unknown,
                    Level::HighZ => pal.z,
                    _ => pal.cursor,
                };
                name_painter.text(
                    Pos2::new(names.right() - 8.0, band.center().y),
                    Align2::RIGHT_CENTER,
                    clip_text(&v.text, 18),
                    font.clone(),
                    color,
                );
            }

            let hi = top + 5.0;
            let lo = top + ROW_H - 5.0;
            let mid = (hi + lo) / 2.0;
            let segs = self.wave.segments(row.sig, tl, tr, min_dt, row.radix);
            let line = Stroke::new(1.5_f32, pal.wave);
            if !is_bus(sig.kind) {
                let mut prev_y: Option<(f32, f32)> = None;
                for s in &segs {
                    let (x0, x1) = (x_of(s.start as f64), x_of(s.end as f64));
                    let y = match &s.value {
                        None => {
                            plot_painter.rect_filled(
                                Rect::from_min_max(Pos2::new(x0, hi), Pos2::new(x1.max(x0 + 1.0), lo)),
                                0.0,
                                pal.dense,
                            );
                            prev_y = None;
                            continue;
                        }
                        Some(v) => v.level,
                    };
                    let (y, stroke) = match y {
                        Level::High => {
                            plot_painter.rect_filled(
                                Rect::from_min_max(Pos2::new(x0, hi), Pos2::new(x1, lo)),
                                0.0,
                                pal.high_fill,
                            );
                            (hi, line)
                        }
                        Level::Low => (lo, line),
                        Level::HighZ => (mid, Stroke::new(1.5_f32, pal.z)),
                        Level::Unknown | Level::Data => {
                            plot_painter.rect_filled(
                                Rect::from_min_max(Pos2::new(x0, hi), Pos2::new(x1, lo)),
                                0.0,
                                pal.unknown_fill,
                            );
                            (mid, Stroke::new(1.5_f32, pal.unknown))
                        }
                    };
                    if let Some((py, px1)) = prev_y {
                        if (px1 - x0).abs() < 0.5 && py != y {
                            plot_painter.line_segment([Pos2::new(x0, py), Pos2::new(x0, y)], line);
                        }
                    }
                    plot_painter.line_segment([Pos2::new(x0, y), Pos2::new(x1, y)], stroke);
                    prev_y = Some((y, x1));
                }
            } else {
                for s in &segs {
                    let (x0, x1) = (x_of(s.start as f64), x_of(s.end as f64));
                    let Some(v) = &s.value else {
                        plot_painter.rect_filled(
                            Rect::from_min_max(Pos2::new(x0, hi), Pos2::new(x1.max(x0 + 1.0), lo)),
                            0.0,
                            pal.dense,
                        );
                        continue;
                    };
                    let (fill, edge) = match v.level {
                        Level::Unknown => (pal.unknown_fill, pal.unknown),
                        Level::HighZ => (Color32::TRANSPARENT, pal.z),
                        _ => (pal.bus_fill, pal.wave),
                    };
                    let k = ((x1 - x0) / 2.0).min(4.0);
                    if v.level == Level::HighZ {
                        plot_painter.line_segment(
                            [Pos2::new(x0, mid), Pos2::new(x1, mid)],
                            Stroke::new(1.5_f32, edge),
                        );
                    } else {
                        let pts = vec![
                            Pos2::new(x0, mid),
                            Pos2::new(x0 + k, hi),
                            Pos2::new(x1 - k, hi),
                            Pos2::new(x1, mid),
                            Pos2::new(x1 - k, lo),
                            Pos2::new(x0 + k, lo),
                        ];
                        plot_painter.add(Shape::convex_polygon(pts, fill, Stroke::new(1.2_f32, edge)));
                    }
                    // The label sits in the visible part of the segment.
                    let (vx0, vx1) = (x0.max(plot.left()) + k + 3.0, x1.min(plot.right()) - k - 3.0);
                    let fit = ((vx1 - vx0) / cw).floor() as usize;
                    if fit >= 1 {
                        let color = if v.level == Level::Unknown { pal.unknown } else { pal.text };
                        plot_painter.text(
                            Pos2::new((vx0 + vx1) / 2.0, mid),
                            Align2::CENTER_CENTER,
                            clip_text(&v.text, fit),
                            font.clone(),
                            color,
                        );
                    }
                }
            }
        }
        if let Some(to) = drop_at {
            let y = names.top() + to as f32 * ROW_H - self.scroll;
            painter.line_segment(
                [Pos2::new(full.left(), y), Pos2::new(full.right(), y)],
                Stroke::new(2.0_f32, pal.cursor),
            );
        }
        painter.line_segment(
            [Pos2::new(names.right(), full.top()), Pos2::new(names.right(), full.bottom())],
            Stroke::new(1.0_f32, pal.grid),
        );
        if self.rows.is_empty() {
            painter.text(
                plot.center(),
                Align2::CENTER_CENTER,
                "Pick signals on the left to show them here",
                FontId::proportional(14.0),
                pal.weak,
            );
        }
        // A scroll indicator when the rows do not fit.
        if max_scroll > 0.0 {
            let h = names.height();
            let bar_h = (h * h / content_h).max(20.0);
            let y = names.top() + (h - bar_h) * self.scroll / max_scroll;
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(full.right() - 5.0, y), Vec2::new(4.0, bar_h)),
                2.0,
                pal.weak.gamma_multiply(0.6),
            );
        }

        // --- reports, hover line and cursor -------------------------------------------------
        let mut hover_report = None;
        for r in &self.reports {
            let x = x_of(r.time as f64);
            if x < plot.left() - 6.0 || x > plot.right() + 6.0 {
                continue;
            }
            let c = pal.report(r.severity);
            plot_painter.line_segment(
                [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
                Stroke::new(1.0_f32, c.gamma_multiply(0.5)),
            );
            let b = ruler.bottom();
            painter.add(Shape::convex_polygon(
                vec![Pos2::new(x - 5.0, b - 9.0), Pos2::new(x + 5.0, b - 9.0), Pos2::new(x, b)],
                c,
                Stroke::NONE,
            ));
            if pointer.is_some_and(|p| ruler.contains(p) && (p.x - x).abs() < 6.0) {
                hover_report = Some(r);
            }
        }
        if let Some(p) = pointer.filter(|p| plot.contains(*p) && self.drag.is_none()) {
            plot_painter.line_segment(
                [Pos2::new(p.x, plot.top()), Pos2::new(p.x, plot.bottom())],
                Stroke::new(1.0_f32, pal.weak.gamma_multiply(0.5)),
            );
        }
        if let Some(c) = self.cursor {
            let x = x_of(c as f64);
            if x >= plot.left() && x <= plot.right() {
                painter.line_segment(
                    [Pos2::new(x, ruler.top()), Pos2::new(x, plot.bottom())],
                    Stroke::new(1.5_f32, pal.cursor),
                );
                let label = format_time(c);
                let galley = painter.layout_no_wrap(label, FontId::proportional(11.0), pal.bg);
                let mut box_rect = Rect::from_min_size(
                    Pos2::new(x + 2.0, ruler.top() + 2.0),
                    galley.size() + Vec2::new(8.0, 2.0),
                );
                if box_rect.right() > ruler.right() {
                    box_rect = box_rect.translate(Vec2::new(-box_rect.width() - 4.0, 0.0));
                }
                painter.rect_filled(box_rect, 3.0, pal.cursor);
                painter.galley(box_rect.min + Vec2::new(4.0, 1.0), galley, pal.bg);
            }
        }
        if let Some(r) = hover_report {
            let text = format!(
                "{} at {}: {}\n{}",
                severity_name(r.severity),
                format_time(r.time),
                r.message,
                r.location
            );
            resp.on_hover_text_at_pointer(text);
        } else if let Some(p) = pointer.filter(|p| names.contains(*p)) {
            if let Some(r) = row_at(p.y, self.scroll).and_then(|r| self.rows.get(r)) {
                resp.on_hover_text_at_pointer(describe(&self.wave.signals[r.sig]));
            }
        }
    }

    fn row_menu(&mut self, ui: &mut egui::Ui) {
        let Some(i) = self.menu_row.filter(|&i| i < self.rows.len()) else {
            if ui.button("Show the whole run").clicked() {
                self.fit = true;
                ui.close_menu();
            }
            return;
        };
        let sig = self.rows[i].sig;
        ui.label(RichText::new(&self.wave.signals[sig].path).strong());
        if is_bus(self.wave.signals[sig].kind) {
            ui.separator();
            for r in Radix::ALL {
                if ui.radio(self.rows[i].radix == r, r.label()).clicked() {
                    self.rows[i].radix = r;
                    ui.close_menu();
                }
            }
        }
        ui.separator();
        if i > 0 && ui.button("Move up").clicked() {
            self.rows.swap(i, i - 1);
            self.selected = Some(i - 1);
            ui.close_menu();
        }
        if i + 1 < self.rows.len() && ui.button("Move down").clicked() {
            self.rows.swap(i, i + 1);
            self.selected = Some(i + 1);
            ui.close_menu();
        }
        if ui.button("Remove").clicked() {
            self.remove_row(i);
            ui.close_menu();
        }
        if ui.button("Remove all").clicked() {
            self.rows.clear();
            self.selected = None;
            ui.close_menu();
        }
    }
}

/// Let the view run to the stop time, or past the last report, when nothing changes there.
fn extend_end(wave: &mut Wave, reports: &[Report], stop: Option<u64>) {
    let last_report = reports.iter().map(|r| r.time).max().unwrap_or(0);
    // A testbench that stops early (std.env.stop, or no more events) ends before the stop time.
    let stop = stop.filter(|&s| s <= wave.end.saturating_mul(4).max(last_report)).unwrap_or(0);
    wave.end = wave.end.max(stop).max(last_report);
}

fn title_of(wave: &Wave, path: &Path) -> String {
    let top = wave.roots.iter().map(|&r| &wave.scopes[r]).find(|s| s.kind != ScopeKind::Package);
    top.map(|s| s.name.clone())
        .unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
}

fn is_bus(kind: SignalKind) -> bool {
    kind != SignalKind::Bit
}

fn row_label(wave: &Wave, sig: usize) -> String {
    let s = &wave.signals[sig];
    match s.range {
        Some((m, l)) => format!("{}[{m}:{l}]", s.name),
        None => s.name.clone(),
    }
}

fn describe(s: &open_nexys_core::wave::Signal) -> String {
    let ty = s.type_name.clone().unwrap_or_else(|| format!("{:?}", s.kind).to_lowercase());
    let bits = if s.width > 1 { format!(", {} bits", s.width) } else { String::new() };
    format!("{}\n{ty}{bits}", s.path)
}

fn severity_name(s: ReportSeverity) -> &'static str {
    match s {
        ReportSeverity::Note => "Note",
        ReportSeverity::Warning => "Warning",
        ReportSeverity::Error => "Error",
        ReportSeverity::Failure => "Failure",
    }
}

/// At most `n` characters, ending in `…` when cut.
fn clip_text(text: &str, n: usize) -> String {
    if text.chars().count() <= n {
        text.to_string()
    } else if n <= 1 {
        String::new()
    } else {
        let mut s: String = text.chars().take(n - 1).collect();
        s.push('…');
        s
    }
}
