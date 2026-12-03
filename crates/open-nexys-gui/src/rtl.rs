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

impl RtlView {
    /// `entities`: the design's entity names, to give GHDL's module names back their names.
    pub fn load(path: &Path, entities: &[String]) -> Result<Self, String> {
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
                    || n.detail.iter().any(|d| hit(d))
                    || s.wires.iter().any(|w| (w.from.0 == *i) && hit(&w.label))
            })
            .map(|(i, _)| i)
            .take(MAX_MATCHES)
            .collect()
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        let title = format!("RTL schematic: {}", self.netlist.name_of(&self.netlist.top));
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
        ui.separator();
        if ui.button("Fit to window").clicked() {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
        }
        ui.weak("Scroll to zoom, drag to move. Click a box to follow its wires; double-click a submodule to open it.");
        ui.separator();
        ui.label("Find a cell, port or signal");
        ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("e.g. count"));
        let matches = self.matches(&s);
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
                self.zoom = (self.zoom * (scroll / 600.0).exp()).clamp(0.3, 60.0);
                let c = area.center() + self.pan;
                self.pan += (p - c) * (1.0 - self.zoom / old);
            }
        }
        if std::mem::take(&mut self.fresh) && fit < 0.5 {
            // Fitting the whole module would make its text unreadable: start at a readable
            // size on its inputs' side instead ("Fit to window" shows all of it).
            self.zoom = 0.6 / fit;
            let k = fit * self.zoom;
            self.pan = Vec2::new(area.left() + 10.0 - area.center().x + s.width * k / 2.0, 0.0);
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

        let matches = self.matches(&s);
        let focus_node = self.selected.or(self.hovered_node);
        // A hovered stub lights up the whole net (every wire from the same pin).
        let hovered_net = self.hovered_wire.filter(|&wi| wi < s.wires.len()).map(|wi| s.wires[wi].from);
        let wire_hot = |w: &Wire, wi: usize| {
            Some(wi) == self.hovered_wire
                || (w.stub && hovered_net == Some(w.from))
                || focus_node.is_some_and(|n| w.from.0 == n || w.to.0 == n)
        };
        let mut stub_sources = std::collections::HashSet::new();

        // Wires under the boxes; the highlighted ones last.
        let mut nearest: Option<(usize, f32)> = None;
        let mut order: Vec<usize> = (0..s.wires.len()).collect();
        order.sort_by_key(|&wi| wire_hot(&s.wires[wi], wi));
        for wi in order {
            let w = &s.wires[wi];
            let hot = wire_hot(w, wi);
            let width = if w.width > 1 { 2.4 } else { 1.2 } * k.clamp(0.4, 2.0);
            let stroke =
                Stroke::new(if hot { width + 1.0 } else { width }, if hot { pal.hot } else { pal.wire });
            let ((x0, y0), (x1, y1)) = s.wire_ends(w);
            let a = at(x0, y0);
            if w.stub {
                // A short named stub at the input, and one at the source (once per net).
                let color = if hot { pal.hot } else { pal.wire };
                let b = at(x1, y1);
                let mut ends = vec![[b - Vec2::new(14.0 * k, 0.0), b]];
                if show_text {
                    painter.text(
                        ends[0][0] - Vec2::new(3.0, 0.0),
                        egui::Align2::RIGHT_CENTER,
                        format!("{} ⏵", w.label),
                        font(9.0),
                        color,
                    );
                }
                if stub_sources.insert(w.from) {
                    ends.push([a, a + Vec2::new(14.0 * k, 0.0)]);
                    // A pin that also has drawn wires already shows the name there.
                    let drawn = s.wires.iter().any(|o| o.from == w.from && !o.stub && !o.label.is_empty());
                    if show_text && !drawn {
                        painter.text(
                            ends[1][1] + Vec2::new(3.0, 0.0),
                            egui::Align2::LEFT_CENTER,
                            format!("⏵ {}", w.label),
                            font(9.0),
                            color,
                        );
                    }
                }
                for seg in &ends {
                    painter.line_segment(*seg, stroke);
                    if let Some(p) = pointer {
                        let d = seg_dist(p, seg[0], seg[1]);
                        if d < 6.0 && nearest.is_none_or(|(_, best)| d < best) {
                            nearest = Some((wi, d));
                        }
                    }
                }
                continue;
            }
            let pts: Vec<Pos2> = if w.feedback || x1 <= x0 {
                s.feedback_path(w, wi).into_iter().map(|(x, y)| at(x, y)).collect()
            } else {
                // A curve per hop between waypoints (one hop when it crosses no column).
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
            if w.feedback || x1 <= x0 {
                painter.add(egui::Shape::line(pts.clone(), stroke));
            }
            if let Some(p) = pointer {
                for seg in pts.windows(2) {
                    let d = seg_dist(p, seg[0], seg[1]);
                    if d < 5.0 && nearest.is_none_or(|(_, best)| d < best) {
                        nearest = Some((wi, d));
                    }
                }
            }
            if show_text && !w.label.is_empty() && !w.feedback {
                let label = if w.width > 1 { format!("{} /{}", w.label, w.width) } else { w.label.clone() };
                painter.text(
                    a + Vec2::new(4.0, -2.0),
                    egui::Align2::LEFT_BOTTOM,
                    label,
                    font(9.0),
                    if hot { pal.hot } else { pal.wire },
                );
            } else if show_text && w.width > 1 && !w.feedback {
                painter.text(
                    a + Vec2::new(4.0, -2.0),
                    egui::Align2::LEFT_BOTTOM,
                    format!("/{}", w.width),
                    font(9.0),
                    pal.wire,
                );
            }
        }

        // Boxes.
        let mut hovered_node = None;
        for (i, n) in s.nodes.iter().enumerate() {
            let r = Rect::from_min_size(at(n.x, n.y), Vec2::new(n.w, n.h) * k);
            if !area.intersects(r.expand(20.0)) {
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
            let title_y = match n.kind {
                NodeKind::Input | NodeKind::Output | NodeKind::Inout if n.subtitle.is_empty() => n.h / 2.0,
                NodeKind::Input | NodeKind::Output | NodeKind::Inout => 12.0,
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
            let is_box = matches!(n.kind, NodeKind::Cell | NodeKind::Instance);
            for p in &n.inputs {
                let pos = at(n.x, n.y + p.dy);
                painter.circle_filled(pos, (2.5 * k).clamp(1.0, 4.0), edge);
                if is_box {
                    painter.text(
                        pos + Vec2::new(5.0 * k, 0.0),
                        egui::Align2::LEFT_CENTER,
                        &p.name,
                        font(9.0),
                        pal.weak,
                    );
                }
                if let Some(c) = &p.constant {
                    painter.text(
                        pos - Vec2::new(5.0 * k, 0.0),
                        egui::Align2::RIGHT_CENTER,
                        c,
                        font(9.0),
                        pal.constant,
                    );
                }
            }
            for p in &n.outputs {
                let pos = at(n.x + n.w, n.y + p.dy);
                painter.circle_filled(pos, (2.5 * k).clamp(1.0, 4.0), edge);
                if is_box {
                    painter.text(
                        pos - Vec2::new(5.0 * k, 0.0),
                        egui::Align2::RIGHT_CENTER,
                        &p.name,
                        font(9.0),
                        pal.weak,
                    );
                }
            }
        }

        self.hovered_node = hovered_node;
        self.hovered_wire = if hovered_node.is_some() { None } else { nearest.map(|(w, _)| w) };
        if resp.clicked() {
            self.selected = hovered_node;
        }
        if resp.double_clicked() {
            if let Some(i) = hovered_node {
                if let Some(m) = s.nodes[i].module.clone() {
                    self.enter(m, s.nodes[i].title.clone());
                    return;
                }
            }
        }
        let tip = if let Some(i) = hovered_node {
            let n = &s.nodes[i];
            let mut t = n.detail.join("\n");
            if n.module.is_some() {
                t.push_str("\nDouble-click to open");
            }
            Some(t)
        } else {
            self.hovered_wire.map(|wi| {
                let w = &s.wires[wi];
                let (a, b) = (&s.nodes[w.from.0], &s.nodes[w.to.0]);
                format!(
                    "{}{} bit{}\nfrom {}.{} to {}.{}",
                    if w.label.is_empty() { String::new() } else { format!("{}: ", w.label) },
                    w.width,
                    if w.width == 1 { "" } else { "s" },
                    a.title,
                    a.outputs[w.from.1].name,
                    b.title,
                    b.inputs[w.to.1].name
                )
            })
        };
        if let Some(t) = tip {
            resp.on_hover_text_at_pointer(t);
        }
    }
}
