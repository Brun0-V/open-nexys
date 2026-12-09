//! The Pmod connectors' panel: a module per row of each of JA..JD (a 12-pin one takes
//! both rows), and each module's face: its LEDs lit as the design drives them, its
//! switches and buttons clickable, the encoder's knob turned by clicks or the mouse wheel,
//! the keypad's keys held, the seven-segment display, the DAC's outputs.

use eframe::egui::{self, Color32, Pos2, Sense, Stroke, Vec2};
use open_nexys_core::emulate::{
    pmod::KEYS, pmod_pin_number, Frame, Module, Modules, Probe, INPUTS, OUTPUTS, PMODS, PMOD_IN, PMOD_OUT,
};

use super::{lerp, rgb, Info, Shared};

/// A module's short name, for the board's drawing.
pub fn short(m: Module) -> &'static str {
    match m {
        Module::None => "",
        Module::Led => "LED",
        Module::Swt => "SWT",
        Module::Btn => "BTN",
        Module::Enc => "ENC",
        Module::Da2 => "DA2",
        Module::Ssd => "SSD",
        Module::Kypd => "KYPD",
    }
}

#[derive(Default)]
pub struct Panel {
    pub modules: Modules,
    /// The modules were set from the design's suggestion.
    pub ready: bool,
    /// Per connector: switches up, buttons latched by a right click (bits as
    /// [`open_nexys_core::emulate::Inputs::pmod`]).
    toggled: [u16; 4],
    latched: [u16; 4],
}

impl Panel {
    /// The panel; the controls held, per connector.
    pub fn ui(&mut self, ui: &mut egui::Ui, info: &Info, f: &Frame, sh: &mut Shared) -> [u16; 4] {
        let mut held = [0u16; 4];
        egui::CollapsingHeader::new("Pmod modules (JA–JD)")
            .id_salt("emulator-pmods")
            .default_open(self.modules.iter().flatten().any(|m| *m != Module::None))
            .show(ui, |ui| {
                ui.columns(4, |cols| {
                    for (c, ui) in cols.iter_mut().enumerate() {
                        held[c] = self.connector(ui, c, info, f, sh);
                    }
                });
                ui.weak(
                    "JD7..JD10 share their pins with LD3..LD0. Pins without a module read 0. Hover a module \
                     for the design's ports on its pins.",
                );
            });
        for c in 0..4 {
            held[c] |= self.toggled[c] | self.latched[c];
        }
        held
    }

    fn connector(&mut self, ui: &mut egui::Ui, c: usize, info: &Info, f: &Frame, sh: &mut Shared) -> u16 {
        ui.strong(PMODS[c]);
        let mut held = 0u16;
        let before = self.modules[c];
        for row in 0..2 {
            let wide = self.modules[c][0].wide();
            if row == 1 && wide {
                break;
            }
            let pins = if row == 0 { "1–4" } else { "7–10" };
            let mut m = self.modules[c][row];
            let label = if m.wide() { "1–10".to_string() } else { pins.to_string() };
            egui::ComboBox::from_id_salt(("pmod", c, row))
                .width(ui.available_width() - 4.0)
                .selected_text(format!("{label}: {}", short_or_none(m)))
                .show_ui(ui, |ui| {
                    for &o in Module::SIX.iter().chain(if row == 0 { &Module::TWELVE[..] } else { &[] }) {
                        ui.selectable_value(&mut m, o, o.name());
                    }
                });
            self.modules[c][row] = m;
            if m.wide() {
                self.modules[c][1] = Module::None;
            }
            held |= self.face(ui, c, row, m, info, f, sh);
        }
        if self.modules[c] != before {
            self.toggled[c] = 0;
            self.latched[c] = 0;
        }
        held
    }

    /// A module's face; the controls held (bits of its connector).
    #[allow(clippy::too_many_arguments)]
    fn face(
        &mut self,
        ui: &mut egui::Ui,
        c: usize,
        row: usize,
        m: Module,
        info: &Info,
        f: &Frame,
        sh: &mut Shared,
    ) -> u16 {
        let ports = pin_ports(info, c, m, row);
        let mut held = 0u16;
        let base = row * 4;
        let r = ui.vertical(|ui| match m {
            Module::None => {
                ui.weak("(empty)");
            }
            Module::Led => {
                ui.horizontal(|ui| {
                    for i in 0..4 {
                        let v = f.pmod[c * 8 + base + i].clamp(0.0, 1.0);
                        let (r, _) = ui.allocate_exact_size(Vec2::new(18.0, 22.0), Sense::hover());
                        let center = r.center_top() + Vec2::new(0.0, 7.0);
                        if v > 0.05 {
                            ui.painter().circle_filled(
                                center,
                                9.0,
                                Color32::from_rgb(255, 40, 30).gamma_multiply(0.3 * v),
                            );
                        }
                        let col = lerp(rgb(0x3a1010), rgb(0xff3020), v);
                        ui.painter().circle(center, 5.0, col, Stroke::new(1.0_f32, rgb(0x111111)));
                        ui.painter().text(
                            r.center_bottom(),
                            egui::Align2::CENTER_BOTTOM,
                            pmod_pin_number(base + i).to_string(),
                            egui::FontId::proportional(8.0),
                            ui.visuals().weak_text_color(),
                        );
                    }
                });
            }
            Module::Swt => {
                ui.horizontal(|ui| {
                    for i in 0..4 {
                        let bit = 1u16 << (base + i);
                        let on = self.toggled[c] & bit != 0;
                        let (r, resp) = ui.allocate_exact_size(Vec2::new(16.0, 30.0), Sense::click());
                        if resp.clicked() {
                            self.toggled[c] ^= bit;
                        }
                        let p = ui.painter();
                        p.rect(r, 2.0, rgb(0x111111), Stroke::new(1.0_f32, Color32::BLACK));
                        let knob = if on {
                            egui::Rect::from_min_size(r.min + Vec2::new(2.0, 2.0), Vec2::new(12.0, 12.0))
                        } else {
                            egui::Rect::from_min_size(r.min + Vec2::new(2.0, 16.0), Vec2::new(12.0, 12.0))
                        };
                        p.rect_filled(knob, 1.0, if resp.hovered() { rgb(0x8a8a8a) } else { rgb(0x6a6a6a) });
                        resp.on_hover_text(format!(
                            "{}{}: {}",
                            PMODS[c],
                            pmod_pin_number(base + i),
                            if on { "up (1)" } else { "down (0)" }
                        ));
                    }
                });
            }
            Module::Btn => {
                ui.horizontal(|ui| {
                    for i in 0..4 {
                        let bit = 1u16 << (base + i);
                        held |= self.button(ui, c, bit, &format!("{}", i), 20.0);
                    }
                });
            }
            Module::Enc => {
                ui.horizontal(|ui| {
                    if ui.small_button("↺").on_hover_text("Turn one detent counter-clockwise").clicked() {
                        sh.turns.push((c, row, -1));
                    }
                    let (r, resp) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                    let pos = f.encoders[c][row];
                    let p = ui.painter();
                    p.circle(r.center(), 15.0, rgb(0x2a2a2a), Stroke::new(1.0_f32, rgb(0x0a0a0a)));
                    // 24 detents a turn.
                    let a = pos as f32 * std::f32::consts::TAU / 24.0 - std::f32::consts::FRAC_PI_2;
                    p.line_segment(
                        [r.center(), r.center() + Vec2::new(a.cos(), a.sin()) * 12.0],
                        Stroke::new(2.5_f32, rgb(0xdddddd)),
                    );
                    if resp.hovered() {
                        let scroll = ui.input(|i| i.raw_scroll_delta.y);
                        if scroll != 0.0 {
                            sh.turns.push((c, row, if scroll > 0.0 { 1 } else { -1 }));
                        }
                    }
                    resp.on_hover_text(format!("Position {pos} — scroll to turn"));
                    if ui.small_button("↻").on_hover_text("Turn one detent clockwise").clicked() {
                        sh.turns.push((c, row, 1));
                    }
                });
                ui.horizontal(|ui| {
                    held |= self.button(ui, c, 1 << (base + 2), "BTN", 18.0);
                    let bit = 1u16 << (base + 3);
                    let mut on = self.toggled[c] & bit != 0;
                    if ui.checkbox(&mut on, "SWT").changed() {
                        self.toggled[c] ^= bit;
                    }
                    ui.weak(format!("{}", f.encoders[c][row]));
                });
            }
            Module::Da2 => {
                for (k, v) in f.da2[c][row].iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(if k == 0 { "A" } else { "B" });
                        ui.add(egui::ProgressBar::new(v / 3.3).desired_width(60.0).text(format!("{v:.3} V")));
                        let probe = Probe::Da2(c as u8, row as u8, k as u8);
                        if ui.small_button("📈").on_hover_text("Show on the scope").clicked() {
                            if let Some(slot) = sh.probes.iter().position(|p| *p == Probe::Off || *p == probe)
                            {
                                sh.probes[slot] = probe;
                                sh.show_scope = true;
                            }
                        }
                    });
                }
            }
            Module::Ssd => {
                let (r, _) = ui.allocate_exact_size(Vec2::new(78.0, 52.0), Sense::hover());
                ui.painter().rect_filled(r, 3.0, rgb(0x0b0b0b));
                for (k, d) in [1usize, 0].iter().enumerate() {
                    let o = r.min + Vec2::new(4.0 + k as f32 * 36.0, 1.0);
                    super::digit(ui.painter(), o, 0.78, f.ssd[c][*d].as_ref());
                }
            }
            Module::Kypd => {
                egui::Grid::new(("kypd", c)).spacing([2.0, 2.0]).show(ui, |ui| {
                    for (r, keys) in KEYS.iter().enumerate() {
                        for (k, ch) in keys.iter().enumerate() {
                            held |= self.button(ui, c, 1 << (r * 4 + k), &ch.to_string(), 20.0);
                        }
                        ui.end_row();
                    }
                });
            }
        });
        if !ports.is_empty() {
            r.response.on_hover_text(ports);
        }
        held
    }

    /// A push button: held with the mouse, latched by a right click. The bit if held.
    fn button(&mut self, ui: &mut egui::Ui, c: usize, bit: u16, label: &str, size: f32) -> u16 {
        let (r, resp) = ui.allocate_exact_size(
            Vec2::new(size.max(label.len() as f32 * 7.0 + 6.0), size),
            Sense::click_and_drag(),
        );
        if resp.secondary_clicked() {
            self.latched[c] ^= bit;
        }
        let down = resp.is_pointer_button_down_on() && !ui.input(|x| x.pointer.secondary_down());
        let on = down || self.latched[c] & bit != 0;
        let p = ui.painter();
        p.rect(
            r,
            3.0,
            if on {
                rgb(0xdd3333)
            } else if resp.hovered() {
                rgb(0x5a5a5a)
            } else {
                rgb(0x3a3a3a)
            },
            Stroke::new(1.0_f32, rgb(0x111111)),
        );
        if self.latched[c] & bit != 0 {
            p.rect_stroke(r.expand(1.5), 3.0, Stroke::new(1.5_f32, rgb(0xffc83c)));
        }
        p.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(10.0),
            Color32::WHITE,
        );
        resp.on_hover_text("Hold to press, right-click to latch");
        if down {
            bit
        } else {
            0
        }
    }
}

fn short_or_none(m: Module) -> &'static str {
    if m == Module::None {
        "—"
    } else {
        short(m)
    }
}

/// The design's ports on a module's pins, one line each.
fn pin_ports(info: &Info, c: usize, m: Module, row: usize) -> String {
    let pins: Vec<usize> = if m.wide() { (0..8).collect() } else { (row * 4..row * 4 + 4).collect() };
    let mut lines = vec![];
    for p in pins {
        let out = info.out_ports.get(PMOD_OUT + c * 8 + p).cloned().flatten();
        let inp = info.in_ports.get(PMOD_IN + c * 8 + p).cloned().flatten();
        let pin = info.board.pmods[c][p];
        let port = match (out, inp) {
            (Some(o), _) => format!("→ {o}"),
            (None, Some(i)) => format!("← {i}"),
            (None, None) if info.drives >> (PMOD_OUT + c * 8 + p) & 1 == 1 => "driven".to_string(),
            (None, None) if info.reads >> (PMOD_IN + c * 8 + p) & 1 == 1 => "read".to_string(),
            _ => "unused".to_string(),
        };
        lines.push(format!("{}{} ({pin}): {port}", PMODS[c], pmod_pin_number(p)));
    }
    let _ = (OUTPUTS, INPUTS, Pos2::ZERO);
    lines.join("\n")
}
