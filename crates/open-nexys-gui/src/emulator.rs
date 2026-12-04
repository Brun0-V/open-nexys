//! The board emulator window: the design running on a drawing of the Nexys 2, its switches
//! and buttons clickable, its LEDs and display lit as the design drives them. It runs the
//! project's sources compiled (Yosys's netlist, as Silinx does) when it can, else the
//! built bitstream gate by gate.
//! The drawing is Silinx's (https://github.com/pmnmalo/Silinx, AGPL-3.0), ported to egui.
//!
//! A worker thread owns the [`Emulator`] and runs it in chunks of about 1/30 s of wall
//! time; each chunk's [`Frame`] (brightness over the chunk) is what the window draws.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use open_nexys_core::backend::ToolPaths;
use open_nexys_core::emulate::{Board, Digit, Emulator, Frame, Inputs, CLOCK_HZ};
use open_nexys_core::project::Project;
use open_nexys_core::runner::CancelToken;

/// What to run: the project's sources when they compile, else the bitstream.
pub struct Source {
    pub bit: PathBuf,
    /// The project, its top and the tools (`None`: the bitstream only).
    pub sources: Option<(Project, String, ToolPaths)>,
}

/// What the window and the worker share.
#[derive(Default)]
struct Shared {
    /// The controls as the user holds them.
    inputs: Inputs,
    /// Buttons pressed since the worker last read the controls: a click shorter than a
    /// chunk still reaches the design.
    pressed: u8,
    paused: bool,
    /// The board's power switch: off stops it, on starts it again from power-up.
    power: bool,
    real_time: bool,
    reset: bool,
    stop: bool,
    status: Status,
    frame: Frame,
}

#[derive(Default)]
enum Status {
    #[default]
    Loading,
    Running {
        board: Box<Board>,
        /// What runs, and why not the sources when it is the bitstream.
        engine: String,
        seconds: f64,
        /// Simulated seconds per wall-clock second.
        rate: f64,
        unmodeled: Vec<String>,
    },
    Failed(String),
}

pub struct EmulatorView {
    path: PathBuf,
    shared: Arc<Mutex<Shared>>,
    pub open: bool,
    /// Buttons latched on by a right click.
    latched: u8,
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
        let path = src.bit.clone();
        let (s, ctx) = (shared.clone(), ctx.clone());
        std::thread::spawn(move || worker(src, &s, &ctx));
        EmulatorView { path, shared, open: true, latched: 0 }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        egui::Window::new(format!("Board emulator: {name}"))
            .id(egui::Id::new("emulator-window"))
            .open(&mut open)
            .default_size([760.0, 740.0])
            .resizable(true)
            .collapsible(true)
            .show(ctx, |ui| self.contents(ui));
        self.open = open;
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        let shared = self.shared.clone();
        let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
        match &sh.status {
            Status::Loading => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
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
            Status::Running { .. } => {}
        }
        ui.horizontal(|ui| {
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
            ui.checkbox(&mut sh.real_time, "Limit to real time").on_hover_text(
                "Never run faster than the board's 50 MHz clock (off: as fast as this computer can)",
            );
        });
        ui.add_space(4.0);
        let frame = sh.frame.clone();
        let mut inputs = sh.inputs;
        let mut power = sh.power;
        let Status::Running { board, .. } = &sh.status else { return };
        let board = board.clone();
        let held = self.board(ui, &board, &frame, &mut inputs, &mut power);
        sh.power = power;
        // A button counts as pressed while held with the mouse or latched by a right click.
        inputs.buttons = held | self.latched;
        sh.pressed |= inputs.buttons & !sh.inputs.buttons;
        sh.inputs = inputs;
        ui.add_space(4.0);
        if let Status::Running { seconds, rate, unmodeled, engine, .. } = &sh.status {
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!(
                    "{} · {:.3} s simulated · {} · {:.2} M cycles/s",
                    board.name,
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
            ui.weak(engine.as_str());
            if !unmodeled.is_empty() {
                ui.weak(format!(
                    "The design also reads {} (not on the board model: held at 0).",
                    unmodeled.join(", ")
                ));
            }
            ui.weak(
                "Click a switch to flip it; hold a button with the mouse, or right-click it to latch it.",
            );
        }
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
    let emu = Emulator::load(&src.bit)?;
    Ok((
        emu,
        format!("Running the bitstream gate by gate (slower): the sources could not be compiled ({why})."),
    ))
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
    let board = emu.board.clone();
    let mut off = false;
    let unmodeled = emu.unmodeled.clone();
    let mut chunk: u64 = 20_000;
    let mut rate = 0.0;
    loop {
        let (inputs, paused, real_time) = {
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
            let mut inputs = s.inputs;
            inputs.buttons |= std::mem::take(&mut s.pressed);
            (inputs, s.paused || off, s.real_time)
        };
        if paused {
            lock().status = Status::Running {
                board: Box::new(board.clone()),
                engine: engine.clone(),
                seconds: emu.seconds(),
                rate: 0.0,
                unmodeled: unmodeled.clone(),
            };
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        let cycles = if real_time { chunk.min(CLOCK_HZ / 30) } else { chunk };
        let t = Instant::now();
        // (A skipped stretch may run a little past the chunk: pace by what ran.)
        let frame = emu.run_about(cycles, inputs);
        let cycles = frame.cycles;
        let busy = t.elapsed().as_secs_f64().max(1e-6);
        // About 1/30 s of work per frame, whatever this computer's speed.
        chunk = ((cycles as f64 / busy / 30.0) as u64).clamp(1_000, 20_000_000);
        if real_time {
            let want = cycles as f64 / CLOCK_HZ as f64;
            if want > busy {
                std::thread::sleep(Duration::from_secs_f64(want - busy));
            }
        }
        let wall = t.elapsed().as_secs_f64().max(1e-6);
        let now = cycles as f64 / CLOCK_HZ as f64 / wall;
        rate = if rate == 0.0 { now } else { rate * 0.8 + now * 0.2 };
        {
            let mut s = lock();
            s.frame = frame;
            s.status = Status::Running {
                board: Box::new(board.clone()),
                engine: engine.clone(),
                seconds: emu.seconds(),
                rate,
                unmodeled: unmodeled.clone(),
            };
        }
        ctx.request_repaint();
    }
}
