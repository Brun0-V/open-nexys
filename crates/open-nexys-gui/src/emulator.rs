//! The board emulator window: the design running on a drawing of the Nexys 2, its switches
//! and buttons clickable, its LEDs and display lit as the design drives them; Pmod modules
//! on its connectors ([`pmods`]), a VGA monitor, a PS/2 keyboard (the computer's, captured,
//! or text typed), and an oscilloscope on any of its pins ([`scope`]). It runs the
//! project's sources compiled (Yosys's netlist, as Silinx does) when it can, else the
//! built bitstream gate by gate.
//! The drawing is Silinx's (https://github.com/pmnmalo/Silinx, AGPL-3.0), ported to egui.
//!
//! A worker thread owns the [`Emulator`] and runs it in chunks of about 1/30 s of wall
//! time; each chunk's [`Frame`] (brightness over the chunk) is what the window draws. In
//! real time, the chunk is the cycles the board's clock owes since the last one, as
//! Silinx paces its emulator; a computer too slow for that drops the backlog instead of
//! falling further behind.

mod pmods;
mod scope;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use open_nexys_core::backend::ToolPaths;
use open_nexys_core::emulate::{
    ps2, vga, Board, Capture, Digit, Emulator, Frame, Inputs, Module, Modules, Probe, ScopeRequest, CHANNELS,
    CLOCK_HZ,
};
use open_nexys_core::project::Project;
use open_nexys_core::runner::CancelToken;

/// What to run: the project's sources when they compile, else the bitstream.
pub struct Source {
    /// The built bitstream (`None`: not built yet).
    pub bit: Option<PathBuf>,
    /// The project, its top and the tools (`None`: the bitstream only).
    pub sources: Option<(Project, String, ToolPaths)>,
}

/// What the window and the worker share.
#[derive(Default)]
struct Shared {
    /// The controls as the user holds them.
    inputs: Inputs,
    /// Buttons pressed since the worker last read the controls: a click shorter than a
    /// chunk still reaches the design (the board's, the Pmods' controls).
    pressed: u8,
    pmod_pressed: [u16; 4],
    paused: bool,
    /// The board's power switch: off stops it, on starts it again from power-up.
    power: bool,
    real_time: bool,
    reset: bool,
    stop: bool,
    status: Status,
    frame: Frame,
    /// The modules on the Pmod connectors (`Some`: changed, for the worker to plug in).
    modules: Option<Modules>,
    /// Keyboard bytes and knob turns for the worker to send.
    ps2: Vec<u8>,
    turns: Vec<(usize, usize, i64)>,
    /// The scope: its probes, the screen it wants (`None`: closed), the last one taken.
    probes: [Probe; CHANNELS],
    scope: Option<ScopeRequest>,
    capture: Option<Capture>,
    /// Open the scope's window (a module's 📈).
    show_scope: bool,
}

/// What does not change while it runs.
struct Info {
    board: Board,
    /// What runs, and why not the sources when it is the bitstream.
    engine: String,
    unmodeled: Vec<String>,
    drives: u64,
    reads: u64,
    /// The design's port on each board output and input (netlist).
    out_ports: Vec<Option<String>>,
    in_ports: Vec<Option<String>>,
    suggested: Modules,
}

#[derive(Default)]
enum Status {
    #[default]
    Loading,
    Running {
        info: Arc<Info>,
        seconds: f64,
        /// Simulated seconds per wall-clock second.
        rate: f64,
    },
    Failed(String),
}

pub struct EmulatorView {
    /// The design's name, for the window's title.
    name: String,
    shared: Arc<Mutex<Shared>>,
    pub open: bool,
    /// Buttons latched on by a right click.
    latched: u8,
    pmods: pmods::Panel,
    monitor: Monitor,
    scope: scope::ScopeView,
    keyboard: Keyboard,
}

/// The monitor's window.
#[derive(Default)]
struct Monitor {
    open: bool,
    /// Opened once by itself when the design drives the VGA connector.
    shown_once: bool,
    texture: Option<egui::TextureHandle>,
    /// The frame in the texture.
    frame: Option<Arc<vga::Screen>>,
}

/// The PS/2 keyboard: the computer's keys captured, or text typed.
#[derive(Default)]
struct Keyboard {
    capture: bool,
    text: String,
    /// The modifiers held as last sent (Shift, Ctrl, Alt).
    mods: [bool; 3],
    /// The last bytes sent, for the window.
    last: Vec<u8>,
}

impl Drop for EmulatorView {
    fn drop(&mut self) {
        if let Ok(mut s) = self.shared.lock() {
            s.stop = true;
        }
    }
}

impl EmulatorView {
    pub fn start(src: Source, ctx: &egui::Context) -> Self {
        let shared = Arc::new(Mutex::new(Shared { real_time: true, power: true, ..Default::default() }));
        let file = src.bit.as_ref().and_then(|b| b.file_name()).map(|n| n.to_string_lossy().into_owned());
        let name = file.or_else(|| src.sources.as_ref().map(|s| s.1.clone())).unwrap_or_default();
        let (s, ctx) = (shared.clone(), ctx.clone());
        std::thread::spawn(move || worker(src, &s, &ctx));
        EmulatorView {
            name,
            shared,
            open: true,
            latched: 0,
            pmods: pmods::Panel::default(),
            monitor: Monitor::default(),
            scope: scope::ScopeView::default(),
            keyboard: Keyboard::default(),
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        egui::Window::new(format!("Board emulator: {}", self.name))
            .id(egui::Id::new("emulator-window"))
            .open(&mut open)
            .default_size([780.0, 900.0])
            .resizable(true)
            .collapsible(true)
            .vscroll(true)
            .show(ctx, |ui| self.contents(ui));
        self.open = open;
        if !self.open {
            return;
        }
        self.keyboard_capture(ctx);
        self.monitor_window(ctx);
        let info = match &self.shared.lock().unwrap_or_else(|e| e.into_inner()).status {
            Status::Running { info, .. } => Some(info.clone()),
            _ => None,
        };
        if let Some(info) = info {
            self.scope.show(ctx, &self.shared, &info, &self.pmods.modules);
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        let shared = self.shared.clone();
        let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
        let info = match &sh.status {
            Status::Loading => {
                ui.horizontal(|ui| {
                    crate::busy_dots(ui);
                    ui.label("Compiling the design…");
                });
                return;
            }
            Status::Failed(e) => {
                ui.colored_label(
                    Color32::from_rgb(230, 80, 80),
                    format!("✖ Cannot emulate this design: {e}"),
                );
                return;
            }
            Status::Running { info, .. } => info.clone(),
        };
        if !self.pmods.ready {
            self.pmods.modules = info.suggested;
            self.pmods.ready = true;
        }
        if info.drives >> open_nexys_core::emulate::HSYNC & 1 == 1 && !self.monitor.shown_once {
            self.monitor.open = true;
            self.monitor.shown_once = true;
        }
        ui.horizontal_wrapped(|ui| {
            let label = if sh.paused { "⏵ Run" } else { "⏸ Pause" };
            if ui.button(label).clicked() {
                sh.paused = !sh.paused;
            }
            if ui
                .button("⟲ Reset")
                .on_hover_text("Like pressing PROG: every register back to its initial value")
                .clicked()
            {
                sh.reset = true;
            }
            ui.checkbox(&mut sh.real_time, "Real time").on_hover_text(
                "Run at the board's 50 MHz (off: as fast as this computer can). A computer too slow \
                 for real time drops what it cannot keep up with rather than falling further behind.",
            );
            ui.separator();
            ui.toggle_value(&mut self.monitor.open, "🖥 Monitor").on_hover_text("The VGA connector's monitor");
            ui.toggle_value(&mut self.scope.open, "📈 Scope")
                .on_hover_text("An oscilloscope on the board's pins");
            let kb = ui.toggle_value(&mut self.keyboard.capture, "⌨ Keyboard").on_hover_text(
                "Send this computer's keys to the PS/2 port (while no text field has the focus)",
            );
            if kb.changed() && !self.keyboard.capture {
                self.release_modifiers(&mut sh);
            }
        });
        ui.add_space(4.0);
        let frame = sh.frame.clone();
        let mut inputs = sh.inputs;
        let mut power = sh.power;
        let held = self.board(ui, &info.board, &frame, &mut inputs, &mut power);
        sh.power = power;
        // A button counts as pressed while held with the mouse or latched by a right click.
        inputs.buttons = held | self.latched;
        sh.pressed |= inputs.buttons & !sh.inputs.buttons;
        // The Pmods' modules and controls.
        let before = self.pmods.modules;
        let pm = self.pmods.ui(ui, &info, &frame, &mut sh);
        for c in 0..4 {
            sh.pmod_pressed[c] |= pm[c] & !sh.inputs.pmod[c];
        }
        inputs.pmod = pm;
        if self.pmods.modules != before {
            sh.modules = Some(self.pmods.modules);
        }
        sh.inputs = inputs;
        self.keyboard_ui(ui, &mut sh, &frame);
        ui.add_space(4.0);
        if let Status::Running { seconds, rate, .. } = &sh.status {
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!(
                    "{} · {:.3} s simulated · {} · {:.2} M cycles/s",
                    info.board.name,
                    seconds,
                    if !sh.power {
                        "powered off".to_string()
                    } else if sh.paused {
                        "paused".to_string()
                    } else if *rate >= 0.995 {
                        "real time".to_string()
                    } else {
                        format!("{:.3}× real time", rate)
                    },
                    rate * CLOCK_HZ as f64 / 1e6,
                ));
            });
            ui.weak(info.engine.as_str());
            if !info.unmodeled.is_empty() {
                ui.weak(format!(
                    "The design also reads {} (not on the board model: held at 0).",
                    info.unmodeled.join(", ")
                ));
            }
            ui.weak(
                "Click a switch to flip it; hold a button with the mouse, or right-click it to latch it.",
            );
        }
    }

    /// The keyboard's row: what it sent, text to type.
    fn keyboard_ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared, f: &Frame) {
        ui.horizontal_wrapped(|ui| {
            ui.label("⌨ PS/2:");
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.keyboard.text)
                    .hint_text("text to type")
                    .desired_width(180.0),
            );
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui
                .button("Type")
                .on_hover_text("Each character's key pressed and released, scan code set 2")
                .clicked()
                || enter
            {
                let b = ps2::type_text(&self.keyboard.text);
                self.send(sh, &b);
                self.keyboard.text.clear();
            }
            if self.keyboard.capture {
                ui.colored_label(Color32::from_rgb(0xff, 0xc8, 0x3c), "capturing keys");
            }
            if !self.keyboard.last.is_empty() {
                let hex: Vec<String> = self.keyboard.last.iter().map(|b| format!("{b:02X}")).collect();
                ui.weak(format!("sent {}", hex.join(" ")));
            }
            if f.ps2_pending > 0 {
                ui.weak(format!("({} bytes to go)", f.ps2_pending));
            }
        });
    }

    fn send(&mut self, sh: &mut Shared, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        sh.ps2.extend_from_slice(bytes);
        self.keyboard.last = bytes.iter().rev().take(12).rev().copied().collect();
    }

    fn release_modifiers(&mut self, sh: &mut Shared) {
        let names = ["Shift", "Ctrl", "Alt"];
        let mut out = vec![];
        for (k, held) in self.keyboard.mods.iter_mut().enumerate() {
            if std::mem::take(held) {
                out.extend(ps2::bytes(ps2::scancode(names[k]).unwrap(), true));
            }
        }
        self.send(sh, &out);
    }

    /// The computer's keys to the PS/2 port, while capturing and no text field is focused.
    fn keyboard_capture(&mut self, ctx: &egui::Context) {
        if !self.keyboard.capture || ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let mut out = vec![];
        let mut mods = self.keyboard.mods;
        ctx.input_mut(|i| {
            let m = i.modifiers;
            let now = [m.shift, m.ctrl, m.alt];
            for k in 0..3 {
                if now[k] != mods[k] {
                    out.extend(ps2::bytes(ps2::scancode(["Shift", "Ctrl", "Alt"][k]).unwrap(), !now[k]));
                }
            }
            mods = now;
            i.events.retain(|e| {
                let egui::Event::Key { key, pressed, .. } = e else { return true };
                let Some(code) = key_name(*key).and_then(ps2::scancode) else { return true };
                // (A repeat is the make code again, as the keyboard's typematic repeat.)
                out.extend(ps2::bytes(code, !pressed));
                false
            });
        });
        self.keyboard.mods = mods;
        if !out.is_empty() {
            let shared = self.shared.clone();
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            self.send(&mut sh, &out);
        }
    }

    fn monitor_window(&mut self, ctx: &egui::Context) {
        if !self.monitor.open {
            return;
        }
        let (screen, status) = {
            let sh = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (sh.frame.vga.clone(), sh.frame.vga_status.clone())
        };
        let changed = match (&screen, &self.monitor.frame) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (a, b) => a.is_some() != b.is_some(),
        };
        if changed || self.monitor.texture.is_none() {
            let rgb: Vec<u8> = match &screen {
                Some(s) => s.rgb.iter().flatten().copied().collect(),
                None => vec![0; vga::W * vga::H * 3],
            };
            let img = egui::ColorImage::from_rgb([vga::W, vga::H], &rgb);
            match &mut self.monitor.texture {
                Some(t) => t.set(img, egui::TextureOptions::NEAREST),
                None => {
                    self.monitor.texture =
                        Some(ctx.load_texture("emulator-vga", img, egui::TextureOptions::NEAREST))
                }
            }
            self.monitor.frame = screen.clone();
        }
        let mut open = self.monitor.open;
        egui::Window::new("VGA monitor")
            .id(egui::Id::new("emulator-vga-window"))
            .open(&mut open)
            .default_size([660.0, 540.0])
            .resizable(true)
            .show(ctx, |ui| {
                let avail = ui.available_size() - Vec2::new(0.0, 24.0);
                let k = (avail.x / vga::W as f32).min(avail.y / vga::H as f32).max(0.5);
                let size = Vec2::new(vga::W as f32, vga::H as f32) * k;
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let p = ui.painter_at(rect);
                p.rect_filled(rect.expand(6.0), 6.0, rgb(0x1c1c1c));
                if let Some(t) = &self.monitor.texture {
                    p.image(
                        t.id(),
                        rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                if screen.is_none() {
                    // The monitor's own message, as a real one shows it.
                    p.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        status.text(),
                        FontId::proportional(14.0 * k.min(2.0)),
                        Color32::from_rgb(0xdd, 0xdd, 0xdd),
                    );
                }
                ui.horizontal(|ui| {
                    ui.weak(status.text());
                    ui.weak(format!("· shown at {}×{}", vga::W, vga::H));
                });
            });
        self.monitor.open = open;
    }
    /// Draw the board and handle clicks. Returns the buttons held with the mouse.
    fn board(
        &mut self,
        ui: &mut egui::Ui,
        b: &Board,
        f: &Frame,
        inputs: &mut Inputs,
        power: &mut bool,
    ) -> u8 {
        let w = ui.available_width().clamp(520.0, 1100.0);
        let s = w / W;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(W, H) * s, Sense::hover());
        let d = Draw { p: ui.painter_at(rect), o: rect.min, s };
        art(&d, b);
        // The modules on the Pmod connectors, under their names.
        for (k, m) in self.pmods.modules.iter().enumerate() {
            let names: Vec<&str> =
                m.iter().filter(|m| **m != Module::None).map(|m| pmods::short(*m)).collect();
            if !names.is_empty() {
                d.text(pmod_x(k) + 52.0, 100.0, &names.join(" · "), 8.0, Anchor::Middle, rgb(0xffc83c));
            }
        }

        // The power switch, upright beside the 5 V jack (on up), its LED beside it.
        let r = d.rect(POWER.0 - 8.0, POWER.1 - 18.0, 16.0, 36.0);
        let resp = ui.interact(r, ui.id().with("power"), Sense::click());
        if resp.clicked() {
            *power = !*power;
        }
        resp.on_hover_text("Power switch: off stops the board; on starts the design again from power-up");
        d.p.rect(r, 2.0 * s, rgb(0x111111), Stroke::new(s, Color32::BLACK));
        let ky = if *power { POWER.1 - 17.0 } else { POWER.1 + 1.0 };
        d.fill(POWER.0 - 7.0, ky, 14.0, 15.0, 1.0, if *power { Color32::WHITE } else { rgb(0xdddddd) });
        let led = d.rect(POWER.0 + 16.0, POWER.1 - 4.0, 7.0, 7.0);
        if *power {
            d.p.circle_filled(led.center(), 6.0 * s, rgb(0xff3b30).gamma_multiply(0.35));
        }
        d.p.circle(
            led.center(),
            3.5 * s,
            if *power { rgb(0xff3b30) } else { rgb(0x4a1414) },
            Stroke::new(s, rgb(0x220000)),
        );

        // LD7..LD0 over SW7..SW0, their FPGA pins in brackets.
        for i in 0..8 {
            let (k, x) = (7 - i, sw_x(i));
            d.silk(x, LED_Y - 22.0, &format!("LD{k}"));
            let v = if *power { f.leds[k].clamp(0.0, 1.0) } else { 0.0 };
            let r = d.rect(x - 8.0, LED_Y - 8.0, 16.0, 10.0);
            if v > 0.05 {
                d.p.rect_filled(r.expand(8.0 * v * s), 6.0 * s, led_rgb(1.0).gamma_multiply(0.3 * v));
            }
            d.p.rect(r, 2.0 * s, led_rgb(v), Stroke::new(s, rgb(0x0a0a0a)));
            d.silk(x, LED_Y + 3.0, &format!("({})", b.leds[k]));

            let r = d.rect(x - 15.0, SW_Y - 28.0, 30.0, 54.0);
            let resp = ui.interact(r, ui.id().with(("sw", k)), Sense::click());
            if resp.clicked() {
                inputs.switches ^= 1 << k;
            }
            let on = inputs.switches >> k & 1 == 1;
            d.p.rect(r, 2.0 * s, rgb(0x111111), Stroke::new(s, Color32::BLACK));
            let ky = if on { SW_Y - 28.0 + 54.0 - 27.0 - 21.0 } else { SW_Y - 28.0 + 54.0 - 4.0 - 21.0 };
            let knob = d.rect(x - 10.0, ky, 20.0, 21.0);
            let c = if on { rgb(0x6a6a6a) } else { rgb(0x4a4a4a) };
            d.p.rect(
                knob,
                s,
                if resp.hovered() { lerp(c, Color32::WHITE, 0.15) } else { c },
                Stroke::new(s, Color32::BLACK),
            );
            d.silk(x, SW_Y + 30.0, &format!("SW{k} ({})", b.switches[k]));
            resp.on_hover_text(format!(
                "SW{k} ({}): {} — click to flip",
                b.switches[k],
                if on { "HIGH" } else { "LOW" }
            ));
        }

        // The four digits, AN3 on the left.
        for i in 0..4 {
            let k = 3 - i;
            let shown = if *power { f.digits[k].as_ref() } else { None };
            digit(&d.p, d.at(dig_x(i) - 18.0, DIG_Y - 27.0), s * 36.0 / 44.0, shown);
        }

        // BTN3..BTN0 under the display.
        let mut held = 0u8;
        for i in 0..4 {
            let (k, x) = (3 - i, btn_x(i));
            d.silk(x, BTN_Y - 34.0, &format!("BTN{k}"));
            let r = d.rect(x - 17.0, BTN_Y - 18.0, 34.0, 34.0);
            let resp = ui.interact(r, ui.id().with(("btn", k)), Sense::click_and_drag());
            if resp.secondary_clicked() {
                self.latched ^= 1 << k;
            }
            if resp.is_pointer_button_down_on() && !ui.input(|x| x.pointer.secondary_down()) {
                held |= 1 << k;
            }
            let down = (held | self.latched) >> k & 1 == 1;
            d.p.rect(r, 3.0 * s, rgb(0xc9ccd1), Stroke::new(s, rgb(0x7b8088)));
            let (rim, core) = if down {
                (rgb(0x770000), rgb(0xdd3333))
            } else if resp.hovered() {
                (rgb(0x202020), rgb(0x5a5a5a))
            } else {
                (rgb(0x151515), rgb(0x4a4a4a))
            };
            d.p.circle_filled(r.center(), 9.0 * s, rim);
            d.p.circle_filled(r.center() - Vec2::splat(1.0 * s), 5.5 * s, lerp(rim, core, 0.7));
            d.p.circle_filled(r.center() - Vec2::splat(1.5 * s), 2.5 * s, core);
            if self.latched >> k & 1 == 1 {
                d.p.rect_stroke(r.expand(3.0 * s), 4.0 * s, Stroke::new(2.0 * s, rgb(0xffc83c)));
            }
            d.silk(x, BTN_Y + 20.0, &format!("({})", b.buttons[k]));
            resp.on_hover_text(format!("BTN{k} ({}): hold to press, right-click to latch", b.buttons[k]));
        }
        held
    }
}

// The Nexys 2 as drawn by Silinx (web/js/emulator-nexys2.js, Copyright 2026 Pedro Maló,
// AGPL-3.0): the board 860 x 720, each part where it is on the real board.
const W: f32 = 860.0;
const H: f32 = 720.0;
const PITCH: f32 = 15.5;
const PIN_Y: f32 = 49.5;
const POWER: (f32, f32) = (198.0, 36.0);
const LED_Y: f32 = 584.0;
const SW_Y: f32 = 650.0;
const BTN_Y: f32 = 660.0;
const DIG_Y: f32 = 580.0;
const SILK: Color32 = Color32::from_rgb(0xe8, 0xed, 0xf7);
const ART_TEXT: Color32 = Color32::from_rgb(0xee, 0xf3, 0xec);
const GOLD: Color32 = Color32::from_rgb(0xc9, 0xa9, 0x4a);
const JUMPER: Color32 = Color32::from_rgb(0x2a, 0x6f, 0xd1);

/// SW7 (i = 0, left) .. SW0, and the LEDs over them.
fn sw_x(i: usize) -> f32 {
    74.0 + i as f32 * 45.0
}
/// BTN3 (i = 0, left) .. BTN0.
fn btn_x(i: usize) -> f32 {
    486.0 + i as f32 * 64.0
}
/// AN3 (i = 0, left) .. AN0, over the buttons.
fn dig_x(i: usize) -> f32 {
    486.0 + i as f32 * 64.0
}
/// Pmod JA (k = 0) .. JD.
fn pmod_x(k: usize) -> f32 {
    299.5 - 13.5 + k as f32 * 9.0 * PITCH
}

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn led_rgb(v: f32) -> Color32 {
    Color32::from_rgb((27.0 + 20.0 * v) as u8, (58.0 + 197.0 * v) as u8, (35.0 + 40.0 * v) as u8)
}

/// A painter in board units.
struct Draw {
    p: egui::Painter,
    o: Pos2,
    s: f32,
}

#[derive(Clone, Copy)]
enum Anchor {
    Start,
    Middle,
    End,
}

impl Draw {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.o + Vec2::new(x, y) * self.s
    }
    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(self.at(x, y), Vec2::new(w, h) * self.s)
    }
    fn fill(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Color32) {
        self.p.rect_filled(self.rect(x, y, w, h), r * self.s, c);
    }
    fn boxed(&self, x: f32, y: f32, w: f32, h: f32, r: f32, (c, line): (Color32, Color32)) {
        self.p.rect(self.rect(x, y, w, h), r * self.s, c, Stroke::new(self.s, line));
    }
    fn circle(&self, x: f32, y: f32, r: f32, c: Color32) {
        self.p.circle_filled(self.at(x, y), r * self.s, c);
    }
    /// Text with its baseline at y, as SVG places it.
    fn text(&self, x: f32, y: f32, t: &str, size: f32, anchor: Anchor, c: Color32) {
        let galley = self.p.layout_no_wrap(t.to_string(), FontId::proportional(size * self.s), c);
        let w = galley.size().x;
        let dx = match anchor {
            Anchor::Start => 0.0,
            Anchor::Middle => -w / 2.0,
            Anchor::End => -w,
        };
        let pos = self.at(x, y) + Vec2::new(dx, -0.8 * size * self.s);
        self.p.galley(pos, galley, c);
    }
    fn art(&self, x: f32, y: f32, t: &str, size: f32) {
        self.text(x, y, t, size, Anchor::Middle, ART_TEXT);
    }
    /// Text turned a quarter left, centred on (x, y).
    fn text_up(&self, x: f32, y: f32, t: &str, size: f32) {
        let galley = self.p.layout_no_wrap(t.to_string(), FontId::proportional(size * self.s), ART_TEXT);
        let g = galley.size();
        let pos = self.at(x, y) + Vec2::new(-0.8 * size * self.s, g.x / 2.0);
        self.p.add(
            egui::epaint::TextShape::new(pos, galley, ART_TEXT).with_angle(-std::f32::consts::FRAC_PI_2),
        );
    }
    /// A silkscreen label centred on x, its top at y.
    fn silk(&self, x: f32, y: f32, t: &str) {
        self.p.text(self.at(x, y), egui::Align2::CENTER_TOP, t, FontId::proportional(8.5 * self.s), SILK);
    }
    /// A chip seen from above, its marking in lines.
    fn ic(&self, x: f32, y: f32, w: f32, h: f32, lines: &[&str], size: f32) {
        self.boxed(x, y, w, h, 2.0, (rgb(0x141414), rgb(0x2c2c2c)));
        let n = lines.len() as f32;
        for (i, t) in lines.iter().enumerate() {
            let ty = y + h / 2.0 + (i as f32 - (n - 1.0) / 2.0) * (size + 3.0) + 3.0;
            let c = if i > 0 { rgb(0xa9a9a9) } else { rgb(0xd6d6d6) };
            self.text(x + w / 2.0, ty, t, size, Anchor::Middle, c);
        }
    }
    /// A rounded rectangle shaded from `top` to `bottom`.
    fn gradient(&self, r: Rect, radius: f32, top: Color32, bottom: Color32) {
        let mut pts = Vec::new();
        let corners = [
            (r.right_top() + Vec2::new(-radius, radius), -90.0_f32),
            (r.right_bottom() + Vec2::new(-radius, -radius), 0.0),
            (r.left_bottom() + Vec2::new(radius, -radius), 90.0),
            (r.left_top() + Vec2::new(radius, radius), 180.0),
        ];
        for (c, a0) in corners {
            for k in 0..=6 {
                let a = (a0 + k as f32 * 15.0).to_radians();
                pts.push(c + Vec2::new(a.cos(), a.sin()) * radius);
            }
        }
        let shade = |p: Pos2| lerp(top, bottom, ((p.y - r.top()) / r.height()).clamp(0.0, 1.0));
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(r.center(), shade(r.center()));
        for &p in &pts {
            mesh.colored_vertex(p, shade(p));
        }
        let n = pts.len() as u32;
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
        }
        self.p.add(mesh);
    }
}

/// The board's drawing: the PCB, its connectors, chips and silkscreen.
fn art(d: &Draw, b: &Board) {
    let s = d.s;
    let pcb = d.rect(4.0, 4.0, W - 8.0, H - 8.0);
    d.gradient(pcb, 8.0 * s, rgb(0x26493a), rgb(0x1d3b2e));
    d.p.rect_stroke(pcb, 8.0 * s, Stroke::new(3.0 * s, rgb(0x0f2219)));
    for (x, y) in [(22.0, 22.0), (W - 22.0, 22.0), (22.0, H - 22.0), (W - 22.0, H - 22.0)] {
        d.circle(x, y, 9.0, rgb(0xd8c67e));
        d.circle(x, y, 5.0, rgb(0x1b1b1b));
    }

    // The top edge: the 5 V jack, the power switch's silkscreen, the power select jumper.
    d.boxed(112.0, 0.0, 54.0, 66.0, 3.0, (rgb(0x1a1a1a), Color32::BLACK));
    d.circle(139.0, 18.0, 10.0, rgb(0x333333));
    d.circle(139.0, 18.0, 3.0, rgb(0x888888));
    d.art(139.0, 80.0, "5V", 8.0);
    d.art(POWER.0, 82.0, "POWER", 7.0);
    d.art(POWER.0, 91.0, "SWITCH", 7.0);
    d.art(150.0, 128.0, "BAT", 7.0);
    d.fill(140.0, 104.0, 22.0, 12.0, 0.0, rgb(0x141414));
    d.fill(232.0, 100.0, 12.0, 22.0, 2.0, JUMPER);
    for (i, t) in ["WALL", "BAT", "USB"].iter().enumerate() {
        d.text(250.0, 106.0 + i as f32 * 8.0, t, 6.0, Anchor::Start, ART_TEXT);
    }
    d.art(238.0, 136.0, "POWER SELECT", 6.0);

    // Pmods JA..JD (2 x 6 right-angle headers), each with its blue power jumper.
    for (k, name) in ["JA", "JB", "JC", "JD"].iter().enumerate() {
        let x = pmod_x(k);
        d.fill(x, 0.0, 104.0, 42.0, 2.0, rgb(0x141414));
        for i in 0..12 {
            let px = x + 10.0 + (i % 6) as f32 * PITCH;
            let py = PIN_Y - 3.5 + (i / 6) as f32 * PITCH;
            d.fill(px, py, 7.0, 7.0, 0.0, GOLD);
        }
        d.fill(x + 110.0, 20.0, 12.0, 22.0, 2.0, JUMPER);
        d.art(x + 52.0, 86.0, name, 11.0);
    }

    // The RESET button in the top-right corner.
    d.boxed(818.0, POWER.1 + 52.0, 30.0, 30.0, 2.0, (rgb(0xc9ccd1), rgb(0x7b8088)));
    d.circle(833.0, POWER.1 + 67.0, 8.0, rgb(0x1a1a1a));
    d.art(833.0, POWER.1 + 96.0, "RESET", 7.0);

    // The left edge: VGA, RS-232, mini-USB, PS/2.
    let dsub = |y: f32, h: f32, name: &str, sub: &str| {
        d.boxed(0.0, y, 16.0, h, 2.0, (rgb(0xb9bec6), rgb(0x6b7079)));
        d.fill(16.0, y + 12.0, 58.0, h - 24.0, 2.0, rgb(0x151515));
        for cy in [y + 8.0, y + h - 8.0] {
            d.boxed(12.0, cy - 7.0, 40.0, 14.0, 2.0, (rgb(0xc3c7cd), rgb(0x6b7079)));
            d.circle(44.0, cy, 3.5, rgb(0x6b7079));
        }
        d.text(84.0, y + h / 2.0, name, 9.0, Anchor::Start, ART_TEXT);
        d.text(84.0, y + h / 2.0 + 11.0, sub, 7.0, Anchor::Start, ART_TEXT);
    };
    dsub(118.0, 118.0, "VGA", "");
    dsub(256.0, 100.0, "RS-232", "RX (U6) TX (P9)");
    d.boxed(0.0, 378.0, 40.0, 30.0, 3.0, (rgb(0xc3c7cd), rgb(0x6b7079)));
    d.fill(0.0, 386.0, 24.0, 14.0, 2.0, rgb(0x55595f));
    d.text(48.0, 397.0, "USB", 9.0, Anchor::Start, ART_TEXT);
    d.boxed(0.0, 420.0, 62.0, 70.0, 3.0, (rgb(0xc3c7cd), rgb(0x6b7079)));
    d.fill(0.0, 432.0, 36.0, 46.0, 0.0, rgb(0x9da2a9));
    d.fill(40.0, 426.0, 14.0, 58.0, 0.0, rgb(0xd9dce1));
    d.text(70.0, 446.0, "PS2", 9.0, Anchor::Start, ART_TEXT);
    d.text(70.0, 458.0, "PS2C (R12)", 7.0, Anchor::Start, ART_TEXT);
    d.text(70.0, 468.0, "PS2D (P11)", 7.0, Anchor::Start, ART_TEXT);
    d.fill(16.0, 508.0, 12.0, 22.0, 2.0, JUMPER);

    // The right edge: the Hirose FX2 connector (J1).
    d.fill(796.0, 172.0, 64.0, 490.0, 3.0, rgb(0x141414));
    d.fill(808.0, 180.0, 34.0, 474.0, 0.0, rgb(0x0b0b0b));
    for i in 0..68 {
        let x = if i % 2 == 1 { 827.0 } else { 811.0 };
        d.fill(x, 183.0 + i as f32 * 6.8, 12.0, 3.0, 0.0, GOLD);
    }
    d.text(786.0, 420.0, "J1", 9.0, Anchor::End, ART_TEXT);
    d.text(786.0, 432.0, "FX2", 9.0, Anchor::End, ART_TEXT);
    d.fill(752.0, 676.0, 12.0, 24.0, 2.0, JUMPER);
    d.art(758.0, 670.0, "JP8", 7.0);

    // The chips: RAM, flash, USB controller, platform flash, the FPGA.
    d.ic(470.0, 150.0, 92.0, 68.0, &["RAM", "MT45W8MW16"], 8.0);
    d.ic(560.0, 330.0, 62.0, 48.0, &["FLASH"], 8.0);
    d.ic(196.0, 360.0, 60.0, 56.0, &["USB2", "CTRL"], 7.0);
    d.ic(300.0, 168.0, 46.0, 40.0, &["XCF04S"], 7.0);
    d.boxed(384.0, 268.0, 104.0, 104.0, 3.0, (rgb(0x121212), rgb(0x333333)));
    d.text(436.0, 314.0, "SPARTAN-3E", 10.0, Anchor::Middle, rgb(0xdddddd));
    let part = if b.name.contains("1200") { "XC3S1200E" } else { "XC3S500E" };
    d.text(436.0, 330.0, part, 8.0, Anchor::Middle, rgb(0xbbbbbb));

    // The clock socket (IC7), the 50 MHz oscillator, the crystal.
    d.fill(264.0, 256.0, 48.0, 64.0, 2.0, rgb(0x1a1a1a));
    for i in 0..8 {
        d.circle(if i < 4 { 274.0 } else { 302.0 }, 266.0 + (i % 4) as f32 * 14.0, 3.0, GOLD);
    }
    d.art(288.0, 334.0, "IC7 (U9)", 7.0);
    d.boxed(640.0, 250.0, 30.0, 24.0, 2.0, (rgb(0xd8dbe0), rgb(0x7b8088)));
    d.art(655.0, 288.0, "50MHz (B8)", 7.0);
    d.boxed(320.0, 368.0, 54.0, 22.0, 3.0, (rgb(0xd8dbe0), rgb(0x7b8088)));
    d.art(347.0, 402.0, "X1", 7.0);

    // The logo.
    d.p.rect_stroke(d.rect(132.0, 444.0, 146.0, 34.0), 4.0 * s, Stroke::new(2.0 * s, Color32::WHITE));
    d.text(205.0, 471.0, "NEXYS 2", 24.0, Anchor::Middle, ART_TEXT);

    // HIGH / LOW beside the switches, and the display's window.
    d.text_up(48.0, 640.0, "HIGH", 7.0);
    d.text_up(48.0, 684.0, "LOW", 7.0);
    let x0 = dig_x(0) - 34.0;
    d.boxed(x0, DIG_Y - 36.0, dig_x(3) - dig_x(0) + 68.0, 72.0, 3.0, (rgb(0x0b0b0b), rgb(0x2a2a2a)));
    d.text(x0, DIG_Y - 42.0, "DISP1", 7.0, Anchor::Start, ART_TEXT);
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// One seven-segment digit in a 44 x 64 box with its top-left at `o`, `s` pixels per unit:
/// lit segments red, unlit ones a faint red over the display's black.
fn digit(p: &egui::Painter, o: Pos2, s: f32, d: Option<&Digit>) {
    const SEGS: [&[(f32, f32)]; 7] = [
        &[(8.0, 4.0), (32.0, 4.0), (28.0, 9.0), (12.0, 9.0)],
        &[(33.0, 6.0), (33.0, 30.0), (28.0, 26.0), (28.0, 10.0)],
        &[(33.0, 34.0), (33.0, 58.0), (28.0, 54.0), (28.0, 38.0)],
        &[(8.0, 60.0), (32.0, 60.0), (28.0, 55.0), (12.0, 55.0)],
        &[(7.0, 34.0), (7.0, 58.0), (12.0, 54.0), (12.0, 38.0)],
        &[(7.0, 6.0), (7.0, 30.0), (12.0, 26.0), (12.0, 10.0)],
        &[(9.0, 32.0), (13.0, 28.0), (27.0, 28.0), (31.0, 32.0), (27.0, 36.0), (13.0, 36.0)],
    ];
    let (bg, red) = (rgb(0x0b0b0b), rgb(0xff2a1a));
    let col = |v: f32| lerp(bg, red, 0.08 + 0.92 * v.clamp(0.0, 1.0));
    for (k, seg) in SEGS.iter().enumerate() {
        let pts = seg.iter().map(|&(x, y)| o + Vec2::new(x, y) * s).collect();
        let v = d.map(|d| d.segments[k]).unwrap_or(0.0);
        p.add(egui::Shape::convex_polygon(pts, col(v), Stroke::NONE));
    }
    p.circle_filled(o + Vec2::new(39.0, 58.0) * s, 3.2 * s, col(d.map(|d| d.dp).unwrap_or(0.0)));
}

/// A key's name as [`ps2::scancode`] knows it.
fn key_name(k: egui::Key) -> Option<&'static str> {
    use egui::Key as K;
    Some(match k {
        K::ArrowUp => "ArrowUp",
        K::ArrowDown => "ArrowDown",
        K::ArrowLeft => "ArrowLeft",
        K::ArrowRight => "ArrowRight",
        K::Plus => "Equals",
        K::Colon => "Semicolon",
        K::Pipe => "Backslash",
        K::Questionmark => "Slash",
        // (Letters, digits, F-keys and the other named keys: as egui names them.)
        k => k.name(),
    })
}

/// The emulator for a source, and a line saying what it runs.
fn load(src: Source) -> Result<(Emulator, String), String> {
    let why = match src.sources {
        Some((project, top, tools)) => {
            match open_nexys_core::emulate::from_project(
                &project,
                &tools,
                &top,
                &CancelToken::new(),
                &mut |_| {},
            ) {
                Ok(e) => return Ok((e, "Running the design's sources, compiled to machine code.".into())),
                Err(e) => e,
            }
        }
        None => "no project".into(),
    };
    let Some(bit) = src.bit else {
        return Err(format!(
            "the sources could not be compiled ({why}). Build the bitstream to run that instead."
        ));
    };
    let emu = Emulator::load(&bit)?;
    Ok((
        emu,
        format!("Running the bitstream gate by gate (slower): the sources could not be compiled ({why})."),
    ))
}

/// Real time: how long to wait before running the `owed` cycles, if it is too early: until a
/// screen frame's worth is due (or a `chunk`, on a computer that runs less than that at a
/// time). Running each few microseconds as they pass kept a core busy with overhead.
fn wait_for_clock(owed: f64, chunk: u64) -> Option<Duration> {
    let due = (CLOCK_HZ / 60).min(chunk) as f64;
    (owed < due).then(|| Duration::from_secs_f64(((due - owed) / CLOCK_HZ as f64).clamp(0.0005, 0.05)))
}

fn worker(src: Source, shared: &Mutex<Shared>, ctx: &egui::Context) {
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    let (mut emu, engine) = match load(src) {
        Ok(e) => e,
        Err(e) => {
            lock().status = Status::Failed(e);
            ctx.request_repaint();
            return;
        }
    };
    let suggested = emu.suggested_modules();
    emu.set_modules(suggested);
    let info = Arc::new(Info {
        board: emu.board.clone(),
        engine,
        unmodeled: emu.unmodeled.clone(),
        drives: emu.drives(),
        reads: emu.reads(),
        out_ports: (0..open_nexys_core::emulate::OUTPUTS)
            .map(|i| emu.output_port(i).map(String::from))
            .collect(),
        in_ports: (0..open_nexys_core::emulate::INPUTS)
            .map(|i| emu.input_port(i).map(String::from))
            .collect(),
        suggested,
    });
    let mut off = false;
    // Cycles the board's clock owes (real time), the last time they were counted.
    let mut owed = 0.0f64;
    let mut last = Instant::now();
    let mut chunk: u64 = 20_000;
    let mut rate = 0.0;
    let mut prev_end = Instant::now();
    let status =
        |emu: &Emulator, rate: f64| Status::Running { info: info.clone(), seconds: emu.seconds(), rate };
    loop {
        let (paused, real_time, scope) = {
            let mut s = lock();
            if s.stop {
                return;
            }
            if std::mem::take(&mut s.reset) {
                emu.reset();
                s.frame = Frame::default();
            }
            if !s.power {
                off = true;
                s.frame = Frame::default();
            } else if std::mem::take(&mut off) {
                emu.reset();
            }
            if let Some(m) = s.modules.take() {
                emu.set_modules(m);
            }
            if !s.ps2.is_empty() {
                emu.ps2_send(&std::mem::take(&mut s.ps2));
            }
            for (c, r, n) in std::mem::take(&mut s.turns) {
                emu.turn_encoder(c, r, n);
            }
            // (Nothing recorded while the scope is closed or stopped.)
            emu.set_probes(if s.scope.is_some() { s.probes } else { [Probe::Off; CHANNELS] });
            (s.paused || off, s.real_time, s.scope)
        };
        if paused {
            lock().status = status(&emu, 0.0);
            owed = 0.0;
            last = Instant::now();
            prev_end = last;
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        let t = Instant::now();
        let cycles = if real_time {
            // What the clock owes since the last chunk (at most a quarter of a second's).
            owed += t.duration_since(last).as_secs_f64().min(0.25) * CLOCK_HZ as f64;
            last = t;
            if let Some(wait) = wait_for_clock(owed, chunk) {
                std::thread::sleep(wait);
                continue;
            }
            (owed as u64).min(chunk)
        } else {
            chunk
        };
        // (A skipped stretch may run a little past the chunk: pace by what ran.)
        // Take the inputs only when running: a press that arrived before a pacing wait or a
        // pause must wait in `pressed` until a chunk runs, not be drained and dropped.
        let inputs = {
            let mut s = lock();
            let mut inputs = s.inputs;
            inputs.buttons |= std::mem::take(&mut s.pressed);
            for c in 0..4 {
                inputs.pmod[c] |= std::mem::take(&mut s.pmod_pressed[c]);
            }
            inputs
        };
        let frame = emu.run_about(cycles, inputs);
        let ran = frame.cycles;
        let busy = t.elapsed().as_secs_f64().max(1e-6);
        // About 1/30 s of work per chunk, whatever this computer's speed.
        chunk = ((ran as f64 / busy / 30.0) as u64).clamp(1_000, 20_000_000);
        if real_time {
            owed -= ran as f64;
            // Could not keep up: the backlog is dropped (behind real time, not further behind).
            if owed > chunk as f64 {
                owed = 0.0;
            }
            owed = owed.max(-(CLOCK_HZ as f64) / 30.0);
            // Ahead: wait for the clock.
            let ahead = -owed / CLOCK_HZ as f64;
            if ahead > 0.002 {
                std::thread::sleep(Duration::from_secs_f64(ahead.min(0.05)));
            }
        }
        // The rate: cycles run over the time since the last chunk (its waits too).
        let wall = prev_end.elapsed().as_secs_f64().max(1e-6);
        prev_end = Instant::now();
        let now = ran as f64 / CLOCK_HZ as f64 / wall;
        rate = if rate == 0.0 { now } else { rate * 0.8 + now * 0.2 };
        let capture = scope.map(|r| emu.scope_capture(&r));
        {
            let mut s = lock();
            s.frame = frame;
            s.status = status(&emu, rate);
            if capture.is_some() {
                s.capture = capture;
            }
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_a_frame_of_cycles() {
        let frame = CLOCK_HZ / 60;
        // A fast computer: nothing owed yet, wait one frame; a frame owed, run.
        let wait = wait_for_clock(0.0, 20_000_000).unwrap();
        assert!((wait.as_secs_f64() - 1.0 / 60.0).abs() < 1e-4, "{wait:?}");
        assert_eq!(wait_for_clock(frame as f64, 20_000_000), None);
        // A slow one never waits for more than it can run at a time.
        assert_eq!(wait_for_clock(5_000.0, 5_000), None);
        assert!(wait_for_clock(4_000.0, 5_000).unwrap() < Duration::from_millis(1));
        // Ahead of the clock: longer, but it still looks at the inputs 20 times a second.
        assert_eq!(wait_for_clock(-1e9, 20_000_000), Some(Duration::from_millis(50)));
    }
}
