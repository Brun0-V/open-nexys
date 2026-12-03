//! The RTL schematic window: the design's adders, comparators, muxes, registers and
//! submodules wired together as written. Double-click a submodule to open it.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use eframe::egui::{
    self, epaint::CubicBezierShape, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use open_nexys_core::rtl::{Netlist, NodeKind, Schematic, Wire};

const MAX_MATCHES: usize = 200;
/// Zoom a module opens at when fitting it whole would be smaller.
const START_SCALE: f32 = 0.9;

pub struct RtlView {
    netlist: Netlist,
    /// Modules opened, top first: (module, how it was reached, e.g. `u0`).
    path: Vec<(String, String)>,
    cache: HashMap<String, Rc<Schematic>>,
    pub open: bool,
    zoom: f32,
    pan: Vec2,
    search: String,
    selected: Option<usize>,
    hovered_node: Option<usize>,
    hovered_wire: Option<usize>,
    /// Centre the view on this node next frame.
    focus: Option<usize>,
    /// The module was just opened: choose a readable starting view.
    fresh: bool,
    /// A net clicked on (its source pin): stays highlighted.
    selected_net: Option<(usize, usize)>,
    /// Clicks on a source's stub so far, per net: each click goes to the next place it arrives.
    stub_hops: HashMap<(usize, usize), usize>,
    /// The canvas last frame (its rect and scale), for the minimap in the side panel.
    last_view: Option<(Rect, f32)>,
    /// Search results this frame.
    matches: Vec<usize>,
    /// Yosys warnings from reading the design (undriven signals and the like).
    yosys_warnings: Vec<String>,
    error: Option<String>,
}

struct Palette {
    bg: Color32,
    cell: Color32,
    cell_edge: Color32,
    instance: Color32,
    instance_edge: Color32,
    port: Color32,
    port_edge: Color32,
    text: Color32,
    weak: Color32,
    wire: Color32,
    hot: Color32,
    constant: Color32,
}

impl Palette {
    fn new(dark: bool) -> Self {
        if dark {
            Palette {
                bg: Color32::from_rgb(24, 26, 30),
                cell: Color32::from_rgb(44, 48, 56),
                cell_edge: Color32::from_rgb(120, 128, 140),
                instance: Color32::from_rgb(52, 42, 66),
                instance_edge: Color32::from_rgb(170, 130, 220),
                port: Color32::from_rgb(30, 56, 40),
                port_edge: Color32::from_rgb(90, 200, 120),
                text: Color32::from_gray(225),
                weak: Color32::from_gray(150),
                wire: Color32::from_rgb(110, 150, 210),
                hot: Color32::from_rgb(255, 210, 60),
                constant: Color32::from_rgb(240, 150, 80),
            }
        } else {
            Palette {
                bg: Color32::from_rgb(250, 250, 252),
                cell: Color32::WHITE,
                cell_edge: Color32::from_rgb(90, 90, 90),
                instance: Color32::from_rgb(242, 234, 250),
                instance_edge: Color32::from_rgb(123, 79, 168),
                port: Color32::from_rgb(227, 243, 230),
                port_edge: Color32::from_rgb(46, 139, 87),
                text: Color32::from_gray(25),
                weak: Color32::from_gray(100),
                wire: Color32::from_rgb(60, 100, 165),
                hot: Color32::from_rgb(220, 110, 0),
                constant: Color32::from_rgb(176, 80, 0),
            }
        }
    }
}

/// Distance from `p` to the segment `a`–`b`.
fn seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
    (a + ab * t).distance(p)
}

fn bezier_points(a: Pos2, b: Pos2) -> [Pos2; 4] {
    let mx = (a.x + b.x) / 2.0;
    [a, Pos2::new(mx, a.y), Pos2::new(mx, b.y), b]
}

fn bezier_at(p: &[Pos2; 4], t: f32) -> Pos2 {
    let u = 1.0 - t;
    let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
    Pos2::new(
        w[0] * p[0].x + w[1] * p[1].x + w[2] * p[2].x + w[3] * p[3].x,
        w[0] * p[0].y + w[1] * p[1].y + w[2] * p[2].y + w[3] * p[3].y,
    )
}

/// The warnings in Yosys' log of reading the design, without repeats.
fn yosys_warnings(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for l in text.lines() {
        if let Some(w) = l.split_once("Warning:").map(|(_, w)| w.trim()) {
            if !w.is_empty() && !out.iter().any(|o| o == w) && out.len() < 50 {
                out.push(w.to_string());
            }
        }
    }
    out
}

impl RtlView {
    /// `entities`: the design's entity names, to give GHDL's module names back their names.
    pub fn load(path: &Path, entities: &[open_nexys_core::rtl::EntityNames]) -> Result<Self, String> {
        let mut netlist = Netlist::load(path)?;
        netlist.name_modules(entities);
        let top = netlist.top.clone();
        let mut v = RtlView {
            netlist,
            path: vec![(top.clone(), top)],
            cache: HashMap::new(),
            open: true,
            zoom: 1.0,
            pan: Vec2::ZERO,
            search: String::new(),
            selected: None,
            hovered_node: None,
            hovered_wire: None,
            focus: None,
            fresh: true,
            selected_net: None,
            stub_hops: HashMap::new(),
            last_view: None,
            matches: Vec::new(),
            yosys_warnings: yosys_warnings(&path.with_file_name("yosys.log")),
            error: None,
        };
        v.schematic();
        Ok(v)
    }

    fn module(&self) -> &str {
        &self.path.last().expect("path is never empty").0
    }

    /// The current module's schematic (laid out once, then cached).
    fn schematic(&mut self) -> Option<Rc<Schematic>> {
        let m = self.module().to_string();
        if !self.cache.contains_key(&m) {
            match Schematic::layout(&self.netlist, &m) {
                Ok(s) => {
                    self.cache.insert(m.clone(), Rc::new(s));
                }
                Err(e) => {
                    self.error = Some(e);
                    return None;
                }
            }
        }
        self.cache.get(&m).cloned()
    }

    fn go_to(&mut self, depth: usize) {
        self.path.truncate(depth + 1);
        self.reset_view();
    }

    fn enter(&mut self, module: String, via: String) {
        self.path.push((module, via));
        self.reset_view();
    }

    fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
        self.fresh = true;
        self.selected = None;
        self.selected_net = None;
        self.stub_hops.clear();
        self.hovered_node = None;
        self.hovered_wire = None;
        self.search.clear();
    }

    /// Nodes whose title, details or wires match the search text.
    fn matches(&self, s: &Schematic) -> Vec<usize> {
        let q = self.search.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let hit = |t: &str| t.to_ascii_lowercase().contains(&q);
        s.nodes
            .iter()
            .enumerate()
            .filter(|(i, n)| {
                hit(&n.title)
                    || hit(&n.subtitle)
                    || n.detail.iter().any(|d| hit(d))
                    || n.outputs.iter().any(|p| hit(&p.net))
                    // Signals arriving at it too (`sw[0]` at a mux's select).
                    || s.wires.iter().any(|w| (w.from.0 == *i || w.to.0 == *i) && hit(&w.label))
            })
            .map(|(i, _)| i)
            .take(MAX_MATCHES)
            .collect()
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        let current = self.module().to_string();
        let title = format!("RTL schematic: {}", self.netlist.name_of(&current));
        if let Some(s) = self.schematic() {
            self.matches = self.matches(&s);
        }
        // Backspace / Alt+Left: up one level (unless typing in the search box).
        let back = ctx.input(|i| {
            i.key_pressed(egui::Key::Backspace) || (i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft))
        });
        if back && !ctx.wants_keyboard_input() && self.path.len() > 1 {
            self.go_to(self.path.len() - 2);
        }
        egui::Window::new(title)
            .id(egui::Id::new("rtl-window"))
            .open(&mut open)
            .default_size((ctx.screen_rect().size() * 0.9).min(egui::vec2(1600.0, 1000.0)))
            .resizable(true)
            .collapsible(true)
            .show(ctx, |ui| {
                self.toolbar(ui);
                ui.separator();
                egui::SidePanel::right("rtl-side")
                    .resizable(true)
                    .default_width(220.0)
                    .show_inside(ui, |ui| self.side(ui));
                egui::CentralPanel::default().show_inside(ui, |ui| self.canvas(ui));
            });
        self.open = open;
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let mut go = None;
            if self.path.len() > 1 && ui.button("⬅ Back").clicked() {
                go = Some(self.path.len() - 2);
            }
            for (i, (m, via)) in self.path.iter().enumerate() {
                if i > 0 {
                    ui.weak("›");
                }
                let m = self.netlist.name_of(m);
                let label = if i == 0 || via == m { m.to_string() } else { format!("{via}: {m}") };
                if ui.selectable_label(i + 1 == self.path.len(), label).clicked() && i + 1 < self.path.len() {
                    go = Some(i);
                }
            }
            if let Some(d) = go {
                self.go_to(d);
            }
        });
    }

    fn side(&mut self, ui: &mut egui::Ui) {
        let pal = Palette::new(ui.visuals().dark_mode);
        let Some(s) = self.schematic() else {
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            return;
        };
        let cells = s.nodes.iter().filter(|n| n.kind == NodeKind::Cell).count();
        let inst = s.nodes.iter().filter(|n| n.kind == NodeKind::Instance).count();
        let ports = s.nodes.len() - cells - inst;
        ui.strong(self.netlist.name_of(&s.module));
        ui.label(format!(
            "{cells} cell{}, {inst} submodule{}, {ports} port{}",
            if cells == 1 { "" } else { "s" },
            if inst == 1 { "" } else { "s" },
            if ports == 1 { "" } else { "s" }
        ));
        let warnings: Vec<&String> = s.warnings.iter().chain(&self.yosys_warnings).collect();
        if !warnings.is_empty() {
            egui::CollapsingHeader::new(
                RichText::new(format!(
                    "⚠ {} warning{}",
                    warnings.len(),
                    if warnings.len() == 1 { "" } else { "s" }
                ))
                .color(pal.constant),
            )
            .default_open(!s.warnings.is_empty())
            .show(ui, |ui| {
                for w in warnings {
                    ui.small(w);
                }
            });
        }
        ui.separator();
        if ui.button("Fit to window").clicked() {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
        }
        self.minimap(ui, &s, &pal);
        ui.weak("Scroll to zoom, drag to move. Click a box or a wire to follow it; double-click a submodule to open it, Backspace to go back.");
        egui::CollapsingHeader::new("How to read it").default_open(false).show(ui, |ui| {
            for line in [
                "Left to right: inputs, the logic in the order signals flow, outputs. Wires going back left run under the boxes: they are loops through registers.",
                "A short wire with a name (clk ⏵) is cut to keep the drawing clear: it continues wherever the same name appears. Hover it to light the whole signal, click it to jump to the other end.",
                "Thick wires are buses; /8 is the width. A name like [15:1]: lfsr[14:0] at an input says which bits go where.",
                "Orange at an input is a constant: 1, 4'b0011, or a pattern where _ is a bit from a wire and ? one driven by nothing.",
                "MUX: input 1 when S is 1. MUX (parallel), from case / select: the case whose when is 1, else the last input.",
                "Purple boxes are submodules (double-click to open), green ones the module's ports.",
            ] {
                ui.small(line);
            }
        });
        ui.separator();
        ui.label("Find a cell, port or signal");
        ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("e.g. count"));
        let matches = self.matches.clone();
        if !self.search.trim().is_empty() {
            ui.weak(match matches.len() {
                0 => "nothing matches".to_string(),
                MAX_MATCHES => format!("first {MAX_MATCHES} matches"),
                n => format!("{n} match{}", if n == 1 { "" } else { "es" }),
            });
        }
        if let Some(i) = self.selected.filter(|&i| i < s.nodes.len()) {
            let n = &s.nodes[i];
            ui.separator();
            ui.label(RichText::new(&n.title).strong().color(pal.hot));
            for d in &n.detail {
                ui.small(d);
            }
            if let Some(m) = &n.module {
                if ui.button(format!("Open {m}")).clicked() {
                    let (m, via) = (m.clone(), n.title.clone());
                    self.enter(m, via);
                    return;
                }
            }
            if ui.small_button("Clear selection").clicked() {
                self.selected = None;
            }
        }
        ui.separator();
        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
            for i in matches {
                let n = &s.nodes[i];
                let label = if n.subtitle.is_empty() {
                    n.title.clone()
                } else {
                    format!("{} ({})", n.title, n.subtitle)
                };
                if ui.selectable_label(self.selected == Some(i), label).clicked() {
                    self.selected = Some(i);
                    self.focus = Some(i);
                }
            }
        });
    }

    /// The whole module small, with the part in view framed; click or drag to move there.
    /// Shown only when the module does not all fit.
    fn minimap(&mut self, ui: &mut egui::Ui, s: &Schematic, pal: &Palette) {
        let Some((area, zoom)) = self.last_view else { return };
        if zoom <= 1.05 {
            return;
        }
        let mw = ui.available_width().max(60.0);
        let mh = (mw * s.height / s.width).clamp(30.0, 200.0);
        let (resp, painter) = ui.allocate_painter(egui::vec2(mw, mh), Sense::click_and_drag());
        let mini = resp.rect;
        painter.rect_filled(mini, 3.0, pal.bg);
        let inner = mini.shrink(4.0);
        let ms = (inner.width() / s.width).min(inner.height() / s.height);
        let mo = inner.center() - egui::vec2(s.width, s.height) * ms / 2.0;
        // The canvas: scale k, origin as in `canvas`.
        let fit = ((area.width() - 20.0) / s.width).min((area.height() - 20.0) / s.height).clamp(0.02, 1.5);
        let k = fit * self.zoom;
        let origin = area.center() + self.pan - egui::vec2(s.width, s.height) * k / 2.0;
        // The part in view, shaded, under the boxes.
        let view = Rect::from_min_max(mo + (area.min - origin) / k * ms, mo + (area.max - origin) / k * ms)
            .intersect(mini.shrink(1.0));
        painter.rect_filled(view, 0.0, pal.hot.gamma_multiply(0.18));
        for n in &s.nodes {
            let r = Rect::from_min_size(mo + egui::vec2(n.x, n.y) * ms, egui::vec2(n.w, n.h) * ms);
            painter.rect_filled(r, 0.0, pal.cell_edge);
        }
        painter.rect_stroke(view, 0.0, Stroke::new(1.5_f32, pal.hot));
        if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.clicked() || resp.dragged()) {
            // Centre the view on the point.
            let target = (p - mo) / ms;
            self.pan = -(target - egui::vec2(s.width, s.height) / 2.0) * k;
        }
        resp.on_hover_text("Click or drag to move the view");
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let pal = Palette::new(ui.visuals().dark_mode);
        let Some(s) = self.schematic() else { return };
        let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let area = resp.rect;
        painter.rect_filled(area, 0.0, pal.bg);
        let painter = painter.with_clip_rect(area);
        let fit = ((area.width() - 20.0) / s.width).min((area.height() - 20.0) / s.height).clamp(0.02, 1.5);

        if resp.dragged() {
            self.pan += resp.drag_delta();
        }
        if let Some(p) = resp.hover_pos() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y + i.zoom_delta().ln() * 200.0);
            if scroll != 0.0 {
                let old = self.zoom;
                self.zoom = (self.zoom * (scroll / 600.0).exp()).clamp(0.3, 80.0);
                let c = area.center() + self.pan;
                self.pan += (p - c) * (1.0 - self.zoom / old);
            }
        }
        if std::mem::take(&mut self.fresh) && fit < START_SCALE {
            // Fitting the whole module would make its text too small: start at a readable
            // size at its inputs instead (the minimap beside it and "Fit to window" show all of it).
            self.zoom = START_SCALE / fit;
            let k = fit * self.zoom;
            // Top left: the inputs, and the first band of a wrapped design.
            let x = area.left() + 10.0 - area.center().x + s.width * k / 2.0;
            let y = (area.top() + 10.0 - area.center().y + s.height * k / 2.0).max(0.0);
            self.pan = Vec2::new(x, y);
        }
        if let Some(i) = self.focus.take() {
            // Centre on the node, at a readable size.
            self.zoom = self.zoom.max(1.0 / fit);
            let k = fit * self.zoom;
            let n = &s.nodes[i];
            let c = Vec2::new(n.x + n.w / 2.0 - s.width / 2.0, n.y + n.h / 2.0 - s.height / 2.0) * k;
            self.pan = -c;
        }
        let k = fit * self.zoom;
        let origin = area.center() + self.pan - Vec2::new(s.width, s.height) * k / 2.0;
        let at = |x: f32, y: f32| origin + Vec2::new(x, y) * k;
        let pointer = resp.hover_pos();
        let show_text = k > 0.3;
        let font = |px: f32| FontId::proportional((px * k).clamp(6.0, 40.0));

        let matches = self.matches.clone();
        let focus_node = self.selected.or(self.hovered_node);
        // The net under the pointer (or clicked) lights up everywhere it goes.
        let hot_net = self
            .hovered_wire
            .filter(|&wi| wi < s.wires.len())
            .map(|wi| s.wires[wi].from)
            .or(self.selected_net);
        let wire_hot =
            |w: &Wire| hot_net == Some(w.from) || focus_node.is_some_and(|n| w.from.0 == n || w.to.0 == n);
        let pin_hot_out = |n: usize, p: usize| s.wires.iter().any(|w| w.from == (n, p) && wire_hot(w));
        let pin_hot_in = |n: usize, p: usize| s.wires.iter().any(|w| w.to == (n, p) && wire_hot(w));

        // Wires under the boxes; the highlighted ones last. Stubs are short ticks at the pins;
        // their names are drawn with the pins below.
        let mut nearest: Option<(usize, f32, bool)> = None; // (wire, distance, at its sink end)
        let mut order: Vec<usize> = (0..s.wires.len()).collect();
        order.sort_by_key(|&wi| wire_hot(&s.wires[wi]));
        let mut ticked_out = std::collections::HashSet::new();
        for wi in order {
            let w = &s.wires[wi];
            let hot = wire_hot(w);
            let width = if w.width > 1 { 2.4 } else { 1.2 } * k.clamp(0.4, 2.0);
            let stroke =
                Stroke::new(if hot { width + 1.0 } else { width }, if hot { pal.hot } else { pal.wire });
            let ((x0, y0), (x1, y1)) = s.wire_ends(w);
            let (a, b) = (at(x0, y0), at(x1, y1));
            let mut near = |seg: [Pos2; 2], sink: bool, tol: f32| {
                if let Some(p) = pointer {
                    let d = seg_dist(p, seg[0], seg[1]);
                    if d < tol && nearest.is_none_or(|(_, best, _)| d < best) {
                        nearest = Some((wi, d, sink));
                    }
                }
            };
            if w.stub {
                let tick = [b - Vec2::new(14.0 * k, 0.0), b];
                painter.line_segment(tick, stroke);
                near(tick, true, 8.0);
                if ticked_out.insert(w.from) {
                    let t = [a, a + Vec2::new(14.0 * k, 0.0)];
                    painter.line_segment(t, stroke);
                    near(t, false, 8.0);
                }
                continue;
            }
            let pts: Vec<Pos2> = if w.feedback || x1 <= x0 {
                let pts: Vec<Pos2> = s.feedback_path(w).into_iter().map(|(x, y)| at(x, y)).collect();
                painter.add(egui::Shape::line(pts.clone(), stroke));
                pts
            } else {
                // Straight runs across columns, curves in the gaps.
                let hops: Vec<Pos2> = s.wire_points(w).into_iter().map(|(x, y)| at(x, y)).collect();
                let mut sampled = Vec::new();
                for seg in hops.windows(2) {
                    let c = bezier_points(seg[0], seg[1]);
                    if area.intersects(Rect::from_two_pos(seg[0], seg[1]).expand(4.0)) {
                        painter.add(CubicBezierShape::from_points_stroke(
                            c,
                            false,
                            Color32::TRANSPARENT,
                            stroke,
                        ));
                    }
                    sampled.extend((0..=12).map(|i| bezier_at(&c, i as f32 / 12.0)));
                }
                sampled
            };
            for seg in pts.windows(2) {
                near([seg[0], seg[1]], false, 5.0);
            }
        }

        // Boxes, pins and the names at them.
        let mut hovered_node = None;
        for (i, n) in s.nodes.iter().enumerate() {
            let r = Rect::from_min_size(at(n.x, n.y), Vec2::new(n.w, n.h) * k);
            if !area.intersects(r.expand(200.0 * k)) {
                continue;
            }
            let (fill, edge) = match n.kind {
                NodeKind::Input | NodeKind::Output | NodeKind::Inout => (pal.port, pal.port_edge),
                NodeKind::Instance => (pal.instance, pal.instance_edge),
                NodeKind::Cell => (pal.cell, pal.cell_edge),
            };
            let lit = self.selected == Some(i) || matches.contains(&i);
            let rounding = 4.0 * k.min(1.5);
            painter.rect_filled(r, rounding, fill);
            painter.rect_stroke(
                r,
                rounding,
                Stroke::new(if lit { 2.5_f32 } else { 1.0 }, if lit { pal.hot } else { edge }),
            );
            if pointer.is_some_and(|p| r.contains(p)) {
                hovered_node = Some(i);
            }
            if !show_text {
                continue;
            }
            let port = matches!(n.kind, NodeKind::Input | NodeKind::Output | NodeKind::Inout);
            let title_y = match (port, n.subtitle.is_empty()) {
                (true, true) => n.h / 2.0,
                (true, false) => 12.0,
                _ => 13.0,
            };
            painter.text(
                at(n.x + n.w / 2.0, n.y + title_y),
                egui::Align2::CENTER_CENTER,
                &n.title,
                font(11.5),
                pal.text,
            );
            if !n.subtitle.is_empty() {
                painter.text(
                    at(n.x + n.w / 2.0, n.y + title_y + 13.0),
                    egui::Align2::CENTER_CENTER,
                    &n.subtitle,
                    font(9.0),
                    pal.weak,
                );
            }
            for (pi, p) in n.inputs.iter().enumerate() {
                let pos = at(n.x, n.y + p.dy);
                painter.circle_filled(pos, (2.5 * k).clamp(1.0, 4.0), edge);
                if !port {
                    painter.text(
                        pos + Vec2::new(5.0 * k, 0.0),
                        egui::Align2::LEFT_CENTER,
                        &p.name,
                        font(9.0),
                        pal.weak,
                    );
                }
                // Right to left from the pin: the stub tick, the constant, the wire names.
                let mut right = pos.x - 4.0 * k;
                if s.wires.iter().any(|w| w.to == (i, pi) && w.stub) {
                    right -= 13.0 * k;
                }
                if let Some(c) = &p.constant {
                    let r = painter.text(
                        Pos2::new(right, pos.y),
                        egui::Align2::RIGHT_CENTER,
                        c,
                        font(9.0),
                        pal.constant,
                    );
                    right = r.left() - 6.0 * k;
                }
                let label = s.sink_label(i, pi);
                if !label.is_empty() {
                    let color = if pin_hot_in(i, pi) { pal.hot } else { pal.wire };
                    painter.text(
                        Pos2::new(right, pos.y),
                        egui::Align2::RIGHT_CENTER,
                        label,
                        font(9.0),
                        color,
                    );
                }
            }
            for (pi, p) in n.outputs.iter().enumerate() {
                let pos = at(n.x + n.w, n.y + p.dy);
                painter.circle_filled(pos, (2.5 * k).clamp(1.0, 4.0), edge);
                if !port {
                    painter.text(
                        pos - Vec2::new(5.0 * k, 0.0),
                        egui::Align2::RIGHT_CENTER,
                        &p.name,
                        font(9.0),
                        pal.weak,
                    );
                }
                let label = s.source_label(i, pi);
                if !label.is_empty() {
                    let color = if pin_hot_out(i, pi) { pal.hot } else { pal.wire };
                    painter.text(
                        pos + Vec2::new(4.0 * k, -4.0 * k),
                        egui::Align2::LEFT_BOTTOM,
                        label,
                        font(9.0),
                        color,
                    );
                }
            }
        }

        self.last_view = Some((area, k / fit));
        self.hovered_node = hovered_node;
        self.hovered_wire = if hovered_node.is_some() { None } else { nearest.map(|(w, _, _)| w) };
        if resp.clicked() {
            self.selected = hovered_node;
            self.selected_net = None;
            if let Some((wi, _, sink)) = nearest.filter(|_| hovered_node.is_none()) {
                let w = &s.wires[wi];
                self.selected_net = Some(w.from);
                // A stub's name is far from the other end: jump there.
                if w.stub {
                    let target = if sink {
                        w.from.0
                    } else {
                        // A net that arrives in several places: each click the next one.
                        let ends: Vec<usize> =
                            s.wires.iter().filter(|o| o.from == w.from && o.stub).map(|o| o.to.0).collect();
                        let hop = self.stub_hops.entry(w.from).or_insert(0);
                        let t = ends.get(*hop % ends.len().max(1)).copied().unwrap_or(w.to.0);
                        *hop += 1;
                        t
                    };
                    self.selected = Some(target);
                    self.focus = Some(target);
                }
            }
        }
        if resp.double_clicked() {
            if let Some(i) = hovered_node {
                if let Some(m) = s.nodes[i].module.clone() {
                    self.enter(m, s.nodes[i].title.clone());
                    return;
                }
            }
        }
        let tip = if let Some(i) = self.hovered_node {
            let n = &s.nodes[i];
            let mut t = n.detail.join("\n");
            if n.module.is_some() {
                t.push_str("\nDouble-click to open");
            }
            Some(t)
        } else {
            nearest.map(|(wi, _, sink)| {
                let w = &s.wires[wi];
                let (a, b) = (&s.nodes[w.from.0], &s.nodes[w.to.0]);
                let fanout = s.wires.iter().filter(|o| o.from == w.from).count();
                let mut t = format!(
                    "{}{} bit{}\nfrom {}.{} to {}.{}{}",
                    if w.label.is_empty() { String::new() } else { format!("{}: ", w.label) },
                    w.width,
                    if w.width == 1 { "" } else { "s" },
                    a.title,
                    a.outputs[w.from.1].name,
                    b.title,
                    b.inputs[w.to.1].name,
                    w.sink_bits
                );
                if fanout > 1 {
                    t.push_str(&format!("\n(the signal goes to {fanout} places)"));
                }
                if w.stub {
                    let ends = s.wires.iter().filter(|o| o.from == w.from && o.stub).count();
                    t.push_str(&if sink {
                        "\nClick to go to where it comes from".to_string()
                    } else if ends > 1 {
                        format!("\nClick to go to where it arrives (each click the next of {ends})")
                    } else {
                        "\nClick to go to where it arrives".to_string()
                    });
                }
                t
            })
        };
        if let Some(t) = tip {
            resp.on_hover_text_at_pointer(t);
        }
    }
}
