//! The layout window: where the open flow placed every slice, block RAM and pin, and
//! how the nets are routed between them. Reads `<top>.layout.json` from the build folder.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use open_nexys_core::layout::{self, Layout, SiteKind};

/// Search results shown at most (a search for "a" should not light up everything).
const MAX_MATCHES: usize = 200;

/// Something picked on the chip or in the search results.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sel {
    Net(usize),
    Cell(usize),
}

pub struct LayoutView {
    layout: Layout,
    path: PathBuf,
    pub open: bool,
    zoom: f32,
    pan: Vec2,
    show_routing: bool,
    search: String,
    selected: Option<Sel>,
    /// Net under the pointer last frame.
    hovered: Option<usize>,
}

struct Palette {
    bg: Color32,
    tile: Color32,
    clb: Color32,
    bram: Color32,
    mult: Color32,
    dcm: Color32,
    io: Color32,
    bufg: Color32,
    net: Color32,
    hot: Color32,
    text: Color32,
}

impl Palette {
    fn new(dark: bool) -> Self {
        if dark {
            Palette {
                bg: Color32::from_rgb(24, 26, 30),
                tile: Color32::from_rgb(44, 47, 54),
                clb: Color32::from_rgb(90, 160, 240),
                bram: Color32::from_rgb(200, 120, 230),
                mult: Color32::from_rgb(240, 150, 80),
                dcm: Color32::from_rgb(230, 210, 80),
                io: Color32::from_rgb(90, 200, 120),
                bufg: Color32::from_rgb(240, 90, 90),
                net: Color32::from_rgba_unmultiplied(150, 170, 200, 70),
                hot: Color32::from_rgb(255, 210, 60),
                text: Color32::from_gray(220),
            }
        } else {
            Palette {
                bg: Color32::from_rgb(248, 248, 250),
                tile: Color32::from_rgb(222, 225, 232),
                clb: Color32::from_rgb(40, 110, 210),
                bram: Color32::from_rgb(150, 60, 190),
                mult: Color32::from_rgb(210, 110, 30),
                dcm: Color32::from_rgb(170, 140, 0),
                io: Color32::from_rgb(30, 150, 70),
                bufg: Color32::from_rgb(210, 50, 50),
                net: Color32::from_rgba_unmultiplied(60, 70, 90, 60),
                hot: Color32::from_rgb(230, 120, 0),
                text: Color32::from_gray(30),
            }
        }
    }

    fn of(&self, k: SiteKind) -> Color32 {
        match k {
            SiteKind::Clb => self.clb,
            SiteKind::Bram => self.bram,
            SiteKind::Mult => self.mult,
            SiteKind::Dcm => self.dcm,
            SiteKind::Io => self.io,
            SiteKind::Bufg => self.bufg,
        }
    }
}

fn kind_name(k: SiteKind) -> &'static str {
    match k {
        SiteKind::Clb => "slice",
        SiteKind::Bram => "block RAM",
        SiteKind::Mult => "multiplier",
        SiteKind::Dcm => "DCM",
        SiteKind::Io => "pin",
        SiteKind::Bufg => "clock buffer",
    }
}

/// A hop between two switches, drawn the way the wires run: across, then up or down.
fn hop(a: Pos2, b: Pos2) -> [[Pos2; 2]; 2] {
    let corner = Pos2::new(b.x, a.y);
    [[a, corner], [corner, b]]
}

/// Distance from `p` to the segment `a`–`b`.
fn seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
    (a + ab * t).distance(p)
}

impl LayoutView {
    pub fn load(path: &Path) -> Result<Self, String> {
        Ok(LayoutView {
            layout: layout::load(path)?,
            path: path.to_path_buf(),
            open: true,
            zoom: 1.0,
            pan: Vec2::ZERO,
            show_routing: true,
            search: String::new(),
            selected: None,
            hovered: None,
        })
    }

    /// Pins, cells and nets whose name (or package pin) contains the search text.
    fn matches(&self) -> Vec<Sel> {
        let q = self.search.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let hit = |s: &str| s.to_ascii_lowercase().contains(&q);
        let l = &self.layout;
        // Pins first: they are what people know by name (`led`, `clk`).
        let pins = l.cells.iter().enumerate().filter(|(_, c)| c.kind == SiteKind::Io);
        let others = l.cells.iter().enumerate().filter(|(_, c)| c.kind != SiteKind::Io);
        pins.chain(others)
            .filter(|(_, c)| hit(&c.name) || c.pin.as_deref().is_some_and(hit))
            .map(|(i, _)| Sel::Cell(i))
            .chain(l.nets.iter().enumerate().filter(|(_, n)| hit(&n.name)).map(|(i, _)| Sel::Net(i)))
            .take(MAX_MATCHES)
            .collect()
    }

    fn label(&self, sel: Sel) -> String {
        match sel {
            Sel::Net(i) => {
                let n = &self.layout.nets[i];
                format!("net {} ({} switches)", n.name, n.switches)
            }
            Sel::Cell(i) => {
                let c = &self.layout.cells[i];
                match &c.pin {
                    Some(pin) => format!("pin {} ({pin})", c.name),
                    None => format!("{} {} (X{}Y{})", kind_name(c.kind), c.name, c.x, c.y),
                }
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let title = format!("Chip layout: {}", name.trim_end_matches(".layout.json"));
        egui::Window::new(title)
            .id(egui::Id::new("layout-window"))
            .open(&mut open)
            .default_size([960.0, 680.0])
            .resizable(true)
            .collapsible(true)
            .show(ctx, |ui| {
                egui::SidePanel::right("layout-side")
                    .resizable(true)
                    .default_width(230.0)
                    .show_inside(ui, |ui| self.side(ui));
                egui::CentralPanel::default().show_inside(ui, |ui| self.canvas(ui));
            });
        self.open = open;
    }

    fn side(&mut self, ui: &mut egui::Ui) {
        let l = &self.layout;
        let pal = Palette::new(ui.visuals().dark_mode);
        ui.strong(l.device.to_ascii_uppercase());
        let count = |k: SiteKind| l.cells.iter().filter(|c| c.kind == k).count();
        let used_clbs: std::collections::HashSet<(i32, i32)> =
            l.cells.iter().filter(|c| c.kind == SiteKind::Clb).map(|c| (c.x, c.y)).collect();
        let total_clbs = l.tiles.iter().filter(|t| t.kind == SiteKind::Clb).count();
        egui::Grid::new("layout-legend").num_columns(2).spacing([8.0, 3.0]).show(ui, |ui| {
            let row = |ui: &mut egui::Ui, k: SiteKind, label: &str, n: String| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                ui.painter().rect_filled(r, 2.0, pal.of(k));
                ui.label(format!("{label}: {n}"));
                ui.end_row();
            };
            row(
                ui,
                SiteKind::Clb,
                "Slices",
                format!("{} in {}/{total_clbs} CLBs", count(SiteKind::Clb), used_clbs.len()),
            );
            for (k, label) in [
                (SiteKind::Bram, "Block RAMs"),
                (SiteKind::Mult, "Multipliers"),
                (SiteKind::Dcm, "DCMs"),
                (SiteKind::Bufg, "Clock buffers"),
                (SiteKind::Io, "IO pins"),
            ] {
                let n = count(k);
                if n > 0 {
                    row(ui, k, label, n.to_string());
                }
            }
        });
        ui.label(format!(
            "{} nets, {} switches",
            l.nets.len(),
            l.nets.iter().map(|n| n.switches).sum::<usize>()
        ));
        if let Some(p) = &l.critical_path {
            ui.label(RichText::new(format!("Slowest path: {p}")).small());
        }
        ui.separator();
        ui.checkbox(&mut self.show_routing, "Show routing");
        if ui.button("Fit to window").clicked() {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
        }
        ui.weak("Scroll to zoom, drag to move, click a wire or a cell to select it.");
        ui.separator();
        ui.label("Find a pin, cell or net");
        ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("e.g. led"));
        let matches = self.matches();
        if !self.search.trim().is_empty() {
            ui.weak(match matches.len() {
                0 => "nothing matches".to_string(),
                MAX_MATCHES => format!("first {MAX_MATCHES} matches"),
                n => format!("{n} match{}", if n == 1 { "" } else { "es" }),
            });
        }
        if let Some(sel) = self.selected {
            ui.label(RichText::new(self.label(sel)).strong().color(pal.hot));
            if ui.small_button("Clear selection").clicked() {
                self.selected = None;
            }
        }
        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
            for m in matches {
                if ui.selectable_label(self.selected == Some(m), self.label(m)).clicked() {
                    self.selected = if self.selected == Some(m) { None } else { Some(m) };
                }
            }
        });
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let pal = Palette::new(ui.visuals().dark_mode);
        let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let area = resp.rect;
        painter.rect_filled(area, 0.0, pal.bg);
        let (cols, rows) = (self.layout.cols.max(1) as f32, self.layout.rows.max(1) as f32);
        let fit = ((area.width() - 16.0) / cols).min((area.height() - 16.0) / rows).max(1.0);

        // Zoom around the pointer, pan by dragging.
        if resp.dragged() {
            self.pan += resp.drag_delta();
        }
        if let Some(p) = resp.hover_pos() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y + i.zoom_delta().ln() * 200.0);
            if scroll != 0.0 {
                let old = self.zoom;
                self.zoom = (self.zoom * (scroll / 600.0).exp()).clamp(0.5, 40.0);
                // Keep the point under the pointer where it is.
                let center = area.center() + self.pan;
                self.pan += (p - center) * (1.0 - self.zoom / old);
            }
        }

        let s = fit * self.zoom;
        let origin = area.center() + self.pan - Vec2::new(cols * s, rows * s) / 2.0;
        // Cell (x, y) → its top-left corner on screen (row 0 at the bottom).
        let at = |x: f32, y: f32| Pos2::new(origin.x + x * s, origin.y + (rows - 1.0 - y) * s);
        let center = |x: i32, y: i32| at(x as f32 + 0.5, y as f32 - 0.5);
        let painter = painter.with_clip_rect(area);
        let gap = (s * 0.08).max(0.5);

        for t in &self.layout.tiles {
            let top = at(t.x as f32, (t.y + t.h - 1) as f32);
            let r = Rect::from_min_size(top, Vec2::new(s, s * t.h as f32)).shrink(gap);
            if area.intersects(r) {
                painter.rect_filled(r, s * 0.05, pal.tile);
            }
        }
        let matches = self.matches();
        let lit = |sel: Sel| self.selected == Some(sel) || matches.contains(&sel);
        let mut hover_cells: Vec<String> = Vec::new();
        let mut hover_cell: Option<usize> = None;
        let pointer = resp.hover_pos();
        for (ci, c) in self.layout.cells.iter().enumerate() {
            let tl = at(c.x as f32, c.y as f32);
            let full = Rect::from_min_size(tl, Vec2::splat(s)).shrink(gap);
            let r = match c.kind {
                // The four slices of a CLB as quadrants: 0 and 1 at the bottom, like the die.
                SiteKind::Clb => {
                    let half = full.size() / 2.0;
                    let dx = (c.slot % 2) as f32 * half.x;
                    let dy = if c.slot < 2 { half.y } else { 0.0 };
                    Rect::from_min_size(full.min + Vec2::new(dx, dy), half).shrink(gap * 0.5)
                }
                // Block RAM and multiplier share a 4-row tile: left and right halves.
                SiteKind::Bram | SiteKind::Mult => {
                    let top = at(c.x as f32, (c.y + 3) as f32);
                    let r = Rect::from_min_size(top, Vec2::new(s, s * 4.0)).shrink(gap);
                    let w = r.width() / 2.0;
                    let x0 = if c.kind == SiteKind::Bram { r.min.x } else { r.min.x + w };
                    Rect::from_min_size(Pos2::new(x0, r.min.y), Vec2::new(w, r.height())).shrink(gap * 0.5)
                }
                SiteKind::Io | SiteKind::Dcm | SiteKind::Bufg => full.shrink(s * 0.15),
            };
            if !area.intersects(r) {
                continue;
            }
            painter.rect_filled(r, s * 0.04, pal.of(c.kind));
            if lit(Sel::Cell(ci)) {
                // A ring a little outside the cell, so small cells are easy to spot.
                painter.rect_stroke(r.expand(s * 0.25 + 2.0), s * 0.1, Stroke::new(2.0_f32, pal.hot));
            }
            if pointer.is_some_and(|p| r.contains(p)) {
                painter.rect_stroke(r, s * 0.04, Stroke::new(1.5_f32, pal.text));
                hover_cells.push(self.label(Sel::Cell(ci)));
                hover_cell = Some(ci);
            }
        }

        // Routing: all nets faint, the hovered / selected / searched ones on top.
        let highlighted: Vec<usize> = matches
            .iter()
            .chain(&self.selected)
            .filter_map(|s| match s {
                Sel::Net(i) => Some(*i),
                Sel::Cell(_) => None,
            })
            .chain(self.hovered)
            .collect();
        let mut nearest: Option<(usize, f32)> = None;
        if self.show_routing {
            let thin = Stroke::new((s * 0.06).clamp(0.5, 1.5), pal.net);
            for (i, n) in self.layout.nets.iter().enumerate() {
                for seg in &n.segments {
                    let (a, b) = (center(seg[0], seg[1]), center(seg[2], seg[3]));
                    if !area.intersects(Rect::from_two_pos(a, b).expand(2.0)) {
                        continue;
                    }
                    for line in hop(a, b) {
                        if !highlighted.contains(&i) {
                            painter.line_segment(line, thin);
                        }
                        if let Some(p) = pointer {
                            let d = seg_dist(p, line[0], line[1]);
                            if d < 4.0 && nearest.is_none_or(|(_, best)| d < best) {
                                nearest = Some((i, d));
                            }
                        }
                    }
                }
            }
            let hot = Stroke::new((s * 0.12).clamp(1.5, 3.0), pal.hot);
            for &i in &highlighted {
                for seg in &self.layout.nets[i].segments {
                    for line in hop(center(seg[0], seg[1]), center(seg[2], seg[3])) {
                        painter.line_segment(line, hot);
                    }
                }
            }
        }
        self.hovered = if hover_cells.is_empty() { nearest.map(|(i, _)| i) } else { None };
        if resp.clicked() {
            self.selected = hover_cell.map(Sel::Cell).or(self.hovered.map(Sel::Net));
        }

        let tip: Vec<String> = if !hover_cells.is_empty() {
            hover_cells
        } else if let Some(i) = self.hovered {
            vec![self.label(Sel::Net(i))]
        } else {
            Vec::new()
        };
        if !tip.is_empty() {
            resp.on_hover_text_at_pointer(tip.join("\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_distance() {
        let (a, b) = (Pos2::new(0.0, 0.0), Pos2::new(10.0, 0.0));
        assert_eq!(seg_dist(Pos2::new(5.0, 3.0), a, b), 3.0);
        assert_eq!(seg_dist(Pos2::new(-4.0, 3.0), a, b), 5.0);
        assert_eq!(seg_dist(Pos2::new(1.0, 1.0), a, a), 2f32.sqrt());
    }
}
