//! Open Nexys GUI: pick VHDL + UCF files, press Build, get a .bit file.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod planner;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use eframe::egui::{self, Color32, RichText};
use open_nexys_core::backend::{
    self, BackendKind, BuildError, BuildEvent, BuildOutcome, LineKind, ToolPaths, ToolchainStatus,
};
use open_nexys_core::project::{Analysis, Project, StartupClk, PROJECT_FILE_NAME};
use open_nexys_core::sim::{self, SimOutcome};
use open_nexys_core::{flash, program, CancelToken, Device, Severity};
use serde::{Deserialize, Serialize};

mod emulator;
mod layout;
mod rtl;
mod updater;
mod wave;

const MAX_LOG_LINES: usize = 50_000;
const RED: Color32 = Color32::from_rgb(225, 80, 80);
const YELLOW: Color32 = Color32::from_rgb(215, 165, 40);
const ORANGE: Color32 = Color32::from_rgb(0xFF, 0x7B, 0x00);
/// What a log line says, for colouring it.
#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Error,
    Warning,
    Header,
    Success,
    Section,
    Progress,
    Normal,
}

fn tone(kind: LineKind, line: &str) -> Tone {
    let t = line.trim();
    let lower = t.to_ascii_lowercase();
    if kind == LineKind::Error {
        Tone::Error
    } else if kind == LineKind::Warning || lower.starts_with("warning") {
        Tone::Warning
    } else if t.starts_with("==>") || (t.starts_with('[') && t[1..].starts_with(|c: char| c.is_ascii_digit()))
    {
        Tone::Header
    } else if [
        "configured",
        "verified",
        "booted",
        "done",
        "passed",
        "succeeded",
        "finished",
        "written",
        "installed",
    ]
    .iter()
    .any(|w| lower.contains(w))
    {
        Tone::Success
    } else if t.ends_with('%') {
        Tone::Progress
    } else if t
        .split_once(". ")
        .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit() || c == '.'))
    {
        Tone::Section // Yosys pass headings such as "2.1. Executing ..."
    } else {
        Tone::Normal
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Option<Color32> {
    Some(Color32::from_rgb(r, g, b))
}

/// Colour per Tone (in enum order); None keeps the theme's text colour.
const LOG_COLORS: [Option<Color32>; 7] = [
    rgb(225, 80, 80),
    rgb(215, 165, 40),
    rgb(90, 200, 255),
    rgb(70, 180, 90),
    rgb(150, 170, 255),
    rgb(150, 150, 150),
    None,
];

const GREEN: Color32 = Color32::from_rgb(70, 180, 90);

fn main() -> eframe::Result<()> {
    // Started again with administrator rights to set up the USB driver (Windows).
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = open_nexys_core::windriver::run_elevated_child(&args) {
        std::process::exit(code);
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Open Nexys")
        .with_inner_size([960.0, 760.0])
        .with_min_inner_size([640.0, 480.0])
        .with_drag_and_drop(true);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let r = eframe::run_native("Open Nexys", options, Box::new(|cc| Ok(Box::new(App::new(cc)))));
    // Updated and asked to restart: the new version.
    updater::relaunch_if_asked();
    r
}

/// The size to shrink a window to so that it fits on its monitor with its title bar and the
/// taskbar (`None`: it fits). eframe only keeps it within the largest monitor, without them.
fn fit_to_monitor(window: egui::Vec2, monitor: egui::Vec2) -> Option<egui::Vec2> {
    let max = (monitor - egui::vec2(16.0, 88.0)).max(egui::vec2(640.0, 480.0));
    let fitted = window.min(max);
    (fitted != window).then_some(fitted)
}

/// Remembered between sessions.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    ise_path: String,
    last_project: Option<PathBuf>,
    /// Do not look for updates at startup.
    no_update_check: bool,
    /// The release the user chose to skip.
    skip_version: Option<String>,
}

enum Msg {
    Event(BuildEvent),
    Done(Result<BuildOutcome, BuildError>),
    /// The simulation ended; its waveform, read for the viewer, when it wrote one.
    SimDone(Result<SimOutcome, BuildError>, Option<Result<Box<open_nexys_core::wave::Wave>, String>>),
    /// The RTL netlist for the schematic was written (or not).
    RtlDone(Result<PathBuf, BuildError>),
}

struct Running {
    rx: Receiver<Msg>,
    cancel: CancelToken,
    stage: Option<(&'static str, usize, usize)>,
    started: std::time::Instant,
    /// The latest notice (e.g. a hung ISE tool being restarted), shown next to the progress.
    notice: Option<String>,
}

/// The two pages of the window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Project,
    Planner,
}

/// Something that would throw away unsaved changes, waiting for the user's answer.
#[derive(Clone)]
enum PendingAction {
    New,
    Open(Option<PathBuf>),
    Quit,
}

enum Outcome {
    Success(BuildOutcome, f64),
    Simulated(SimOutcome, f64),
    Failed(String, Option<String>),
}

enum ProgMsg {
    Line(String),
    Done(Result<String, String>),
    /// Linux: the board needs a USB permission rule and no system password prompt was available.
    NeedsPassword(program::Target, String),
    /// Windows: the board has no USB driver the built-in programmer can use.
    NeedsDriver(program::Target, String),
    /// The driver setup finished; on success, program again.
    DriverDone(program::Target, Result<(), String>),
}

/// The password dialog for installing the USB permission rule, then programming again.
struct PasswordPrompt {
    target: program::Target,
    password: String,
    error: Option<String>,
}

/// A programming run (board over USB) in progress.
struct Programming {
    rx: Receiver<ProgMsg>,
    cancel: CancelToken,
}

struct App {
    settings: Settings,
    project: Project,
    project_path: Option<PathBuf>,
    analysis: Analysis,
    needs_analysis: bool,
    toolchain: Option<(BackendKind, ToolchainStatus)>,
    /// First start of an executable with embedded tools: unpacking them in the background.
    unpacking: Option<Receiver<()>>,
    log: Vec<(LineKind, String)>,
    running: Option<Running>,
    programming: Option<Programming>,
    password_prompt: Option<PasswordPrompt>,
    /// Windows: offering to install the USB driver, then program `target`.
    driver_prompt: Option<program::Target>,
    outcome: Option<Outcome>,
    notice: Option<String>,
    /// The project as last loaded or saved; any difference means unsaved changes.
    saved: Project,
    /// An action waiting for the "Save changes?" answer.
    pending: Option<PendingAction>,
    /// The user agreed to quit without saving; let the window close.
    allow_close: bool,
    window_title: String,
    /// The layout window of the last open-flow build.
    layout_view: Option<layout::LayoutView>,
    /// The RTL schematic window.
    rtl_view: Option<rtl::RtlView>,
    /// The waveform window (kept when closed, so reopening shows the same signals).
    wave_view: Option<wave::WaveView>,
    /// The board emulator window.
    emulator_view: Option<emulator::EmulatorView>,
    /// The window was checked against its monitor's size.
    fitted: bool,
    updater: updater::Updater,
    tab: Tab,
    /// The I/O planner's table, made when the tab is first opened.
    planner: Option<planner::Planner>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings: Settings =
            cc.storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)).unwrap_or_default();
        let cwd = std::env::current_dir().unwrap_or_default();
        let mut app = Self {
            settings,
            saved: Project::new(&cwd),
            pending: None,
            allow_close: false,
            window_title: String::new(),
            layout_view: None,
            rtl_view: None,
            wave_view: None,
            emulator_view: None,
            fitted: false,
            updater: updater::Updater::new(),
            tab: Tab::Project,
            planner: None,
            project: Project::new(cwd),
            project_path: None,
            analysis: Analysis::default(),
            needs_analysis: true,
            toolchain: None,
            unpacking: None,
            log: Vec::new(),
            running: None,
            programming: None,
            password_prompt: None,
            driver_prompt: None,
            outcome: None,
            notice: None,
        };
        // A project path on the command line wins over the last session.
        let arg = std::env::args_os().nth(1).map(PathBuf::from);
        if let Some(path) = arg.or_else(|| app.settings.last_project.clone()).filter(|p| p.exists()) {
            app.open_project(&path);
        }
        if !app.settings.no_update_check && !open_nexys_core::update::disabled() {
            app.updater.check(&cc.egui_ctx, false);
        }
        if open_nexys_core::util::embedded_tools_pending() {
            let (tx, rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                open_nexys_core::util::bundled_tools_dir();
                let _ = tx.send(());
                ctx.request_repaint();
            });
            app.unpacking = Some(rx);
        } else {
            app.probe();
        }
        app
    }

    fn tools(&self) -> ToolPaths {
        let ise = self.settings.ise_path.trim();
        ToolPaths { ise: (!ise.is_empty()).then(|| PathBuf::from(ise)), ..Default::default() }
    }

    fn probe(&mut self) {
        // Probing now would wait for the unpacking; it probes when that is done.
        if self.unpacking.is_some() {
            return;
        }
        let kind = self.project.build.backend;
        self.toolchain = Some((kind, backend::make_backend(kind, &self.tools()).probe()));
    }

    fn changed(&mut self) {
        self.needs_analysis = true;
        self.outcome = None;
    }

    fn is_dirty(&self) -> bool {
        self.project != self.saved || self.planner_dirty()
    }

    fn planner_dirty(&self) -> bool {
        self.planner.as_ref().is_some_and(|p| p.dirty)
    }

    /// Forget everything shown about the previous project: log, result and status line.
    fn reset_view(&mut self) {
        self.planner = None;
        self.log.clear();
        self.notice = None;
        self.outcome = None;
        self.layout_view = None;
        self.rtl_view = None;
        self.wave_view = None;
        self.emulator_view = None;
        self.changed();
        self.probe();
    }

    fn new_project(&mut self) {
        self.project = Project::new(std::env::current_dir().unwrap_or_default());
        self.saved = self.project.clone();
        self.project_path = None;
        self.reset_view();
    }

    fn open_project(&mut self, path: &Path) {
        let path = if path.is_dir() { path.join(PROJECT_FILE_NAME) } else { path.to_path_buf() };
        match Project::load(&path) {
            Ok(p) => {
                self.saved = p.clone();
                self.project = p;
                self.project_path = Some(path.clone());
                self.settings.last_project = Some(path);
                self.reset_view();
            }
            Err(e) => self.notice = Some(format!("✖ {e}")),
        }
    }

    /// Copy a bundled example to the examples folder (keeping the user's changes to an
    /// earlier copy) and open it.
    fn open_example(&mut self, ctx: &egui::Context, e: &open_nexys_core::examples::Example) {
        let Some(dir) = open_nexys_core::examples::default_dir() else {
            self.notice = Some("✖ No home folder to copy the example to".into());
            return;
        };
        match e.install(&dir) {
            Ok(path) => self.request(ctx, PendingAction::Open(Some(path))),
            Err(err) => {
                self.notice = Some(format!("✖ Could not copy the example to {}: {err}", dir.display()))
            }
        }
    }

    /// Run `action` now, or first ask whether to save unsaved changes.
    fn request(&mut self, ctx: &egui::Context, action: PendingAction) {
        if self.is_dirty() {
            self.pending = Some(action);
        } else {
            self.perform(ctx, action);
        }
    }

    fn perform(&mut self, ctx: &egui::Context, action: PendingAction) {
        match action {
            PendingAction::New => self.new_project(),
            PendingAction::Open(Some(path)) => self.open_project(&path),
            PendingAction::Open(None) => {
                if let Some(p) =
                    rfd::FileDialog::new().add_filter("Open Nexys project", &["toml"]).pick_file()
                {
                    self.open_project(&p);
                }
            }
            PendingAction::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Offers to bind WinUSB to the board (Windows, one UAC prompt), then programs again.
    fn driver_dialog(&mut self, ctx: &egui::Context) {
        let Some(target) = self.driver_prompt else { return };
        let mut answer = None;
        egui::Window::new("Install the board's USB driver")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    "The board has no USB driver yet. Open Nexys can give it Windows' own WinUSB driver,\n\
                     so it can be programmed without Digilent's Adept. Windows asks for administrator\n\
                     permission once. Plugging the board into another USB port may need this again.",
                );
                ui.add_space(4.0);
                ui.weak("To undo it later: open-nexys driver remove");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Install driver").clicked() {
                        answer = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(false);
                    }
                });
            });
        match answer {
            Some(true) => {
                self.driver_prompt = None;
                self.start_driver_install(ctx, target);
            }
            Some(false) => self.driver_prompt = None,
            None => {}
        }
    }

    fn start_driver_install(&mut self, ctx: &egui::Context, target: program::Target) {
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let r = open_nexys_core::windriver::install_elevated(&mut |l| {
                let _ = tx.send(ProgMsg::Line(l));
                ctx2.request_repaint();
            });
            let _ = tx.send(ProgMsg::DriverDone(target, r));
            ctx2.request_repaint();
        });
        self.log
            .push((LineKind::Normal, "==> Installing the USB driver (Windows asks for permission)".into()));
        self.programming = Some(Programming { rx, cancel: CancelToken::new() });
    }

    /// Asks for the password to install the USB permission rule (Linux), then programs again.
    fn password_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.password_prompt else { return };
        let mut answer = None;
        egui::Window::new("Allow USB access to the board")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "Your user may not use the board over USB yet. Open Nexys can install a rule\nin {} so it can (needed once). Enter your password:",
                    open_nexys_core::usbjtag::UDEV_PATH
                ));
                ui.add_space(6.0);
                let edit = ui.add(egui::TextEdit::singleline(&mut p.password).password(true).desired_width(240.0));
                if !edit.has_focus() && p.error.is_none() && p.password.is_empty() {
                    edit.request_focus();
                }
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if let Some(e) = &p.error {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Allow").clicked() || enter {
                        answer = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(false);
                    }
                });
            });
        match answer {
            Some(true) => match open_nexys_core::usbjtag::install_udev_rule_with_password(&p.password) {
                Ok(()) => {
                    let target = p.target;
                    self.password_prompt = None;
                    self.log.push((LineKind::Normal, "USB permission rule installed".into()));
                    self.start_program(ctx, target);
                }
                Err(e) => {
                    p.password.clear();
                    p.error = Some(e);
                }
            },
            Some(false) => self.password_prompt = None,
            None => {}
        }
    }

    /// The "Save changes?" dialog for [`Self::pending`].
    fn unsaved_dialog(&mut self, ctx: &egui::Context) {
        let Some(action) = self.pending.clone() else { return };
        let mut answer = None;
        egui::Window::new("Unsaved changes")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(if self.planner_dirty() {
                    "The I/O plan or the project has changes that are not saved. Save them first?"
                } else {
                    "The project has changes that are not saved. Save them first?"
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        answer = Some(1);
                    }
                    if ui.button("Don't save").clicked() {
                        answer = Some(2);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(0);
                    }
                });
            });
        match answer {
            Some(1) => {
                self.pending = None;
                // Only go on when everything really was saved (not cancelled or failed).
                let ucf_saved = !self.planner_dirty() || self.save_ucf(false);
                if ucf_saved && (self.project == self.saved || self.save_project(false)) {
                    self.perform(ctx, action);
                }
            }
            Some(2) => {
                self.pending = None;
                self.perform(ctx, action);
            }
            Some(_) => self.pending = None,
            None => {}
        }
    }

    /// Save the project (asking where when `ask` or when it has no file yet). Returns whether
    /// it was saved.
    fn save_project(&mut self, ask: bool) -> bool {
        let path = match (&self.project_path, ask) {
            (Some(p), false) => Some(p.clone()),
            _ => rfd::FileDialog::new()
                .set_directory(&self.project.root)
                .set_file_name(PROJECT_FILE_NAME)
                .add_filter("Open Nexys project", &["toml"])
                .save_file(),
        };
        let Some(path) = path else { return false };
        match self.project.save(&path) {
            Ok(()) => {
                self.notice = Some(format!("Saved {}", path.display()));
                self.settings.last_project = Some(path.clone());
                self.project_path = Some(path);
                self.saved = self.project.clone();
                true
            }
            Err(e) => {
                self.notice = Some(format!("✖ Could not save: {e}"));
                false
            }
        }
    }

    fn add_files(&mut self, ctx: &egui::Context, files: Vec<PathBuf>) {
        for f in files {
            let ext = f.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
            match ext.as_deref() {
                Some("toml") => {
                    self.request(ctx, PendingAction::Open(Some(f)));
                    return;
                }
                Some("ucf") => self.project.constraints = Some(f),
                Some("vhd" | "vhdl" | "v") => {
                    // An unsaved project lives next to its first source file.
                    if self.project_path.is_none() && self.project.sources.is_empty() {
                        if let Some(dir) = f.parent() {
                            self.project.root = dir.to_path_buf();
                        }
                    }
                    if !self.project.sources.contains(&f) {
                        self.project.sources.push(f);
                    }
                }
                _ => {
                    self.notice =
                        Some(format!("Ignored {} (expected .vhd, .v, .ucf or nexys.toml)", f.display()))
                }
            }
        }
        self.changed();
    }

    fn start_build(&mut self, ctx: &egui::Context) {
        let project = self.project.clone();
        let tools = self.tools();
        let cancel = CancelToken::new();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let thread_cancel = cancel.clone();
        std::thread::spawn(move || {
            let result = backend::check_and_build(&project, &tools, thread_cancel, &mut |e| {
                let _ = tx.send(Msg::Event(e));
                ctx.request_repaint();
            });
            let _ = tx.send(Msg::Done(result));
            ctx.request_repaint();
        });
        self.log.clear();
        self.outcome = None;
        self.running =
            Some(Running { rx, cancel, stage: None, started: std::time::Instant::now(), notice: None });
    }

    fn start_sim(&mut self, ctx: &egui::Context) {
        let project = self.project.clone();
        let tools = self.tools();
        let cancel = CancelToken::new();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let thread_cancel = cancel.clone();
        std::thread::spawn(move || {
            let opts = sim::SimOptions::default();
            let result = sim::simulate(&project, &tools, &opts, &thread_cancel, &mut |e| {
                let _ = tx.send(Msg::Event(e));
                ctx.request_repaint();
            });
            // Reading the waveform can take a moment for a long run; do it here, not in the UI.
            // Not one that would fill the memory: "Show waveform" still opens it.
            let wave = match &result {
                Ok(o) if o.wave.is_file() => Some(match open_nexys_core::wave::too_big(&o.wave) {
                    Some(why) => Err(format!(
                        "{why}. Simulate a shorter time (next to Simulate), or press Show waveform to open it anyway"
                    )),
                    None => open_nexys_core::wave::Wave::open(&o.wave).map(Box::new),
                }),
                _ => None,
            };
            let _ = tx.send(Msg::SimDone(result, wave));
            ctx.request_repaint();
        });
        self.log.clear();
        self.outcome = None;
        self.running =
            Some(Running { rx, cancel, stage: None, started: std::time::Instant::now(), notice: None });
    }

    /// How long to simulate: `[sim] stop_time` in the project, 1 ms when unset.
    fn stop_time_field(&mut self, ui: &mut egui::Ui, enabled: bool) {
        let mut text = self.project.sim.stop_time.clone().unwrap_or_default();
        let valid = text.trim().is_empty() || open_nexys_core::wave::parse_time(&text).is_some_and(|t| t > 0);
        ui.label("for");
        let edit = egui::TextEdit::singleline(&mut text)
            .hint_text(sim::DEFAULT_STOP_TIME)
            .desired_width(64.0)
            .text_color_opt((!valid).then_some(RED));
        let response = ui.add_enabled(enabled, edit).on_hover_text(
            "Simulated time, e.g. 500us, 20ms or 1.5s (default 1ms). A testbench clock runs \
             forever, so the run stops here. Long runs take a while: 1 s of a 50 MHz clock is \
             50 million cycles. Saved in the project.",
        );
        if response.changed() {
            let t = text.trim();
            self.project.sim.stop_time = (!t.is_empty()).then(|| t.to_string());
        }
    }

    /// Write the RTL netlist with Yosys in the background, then open the schematic.
    fn start_rtl(&mut self, ctx: &egui::Context) {
        let Some(top) = self.analysis.top.clone() else { return };
        let project = self.project.clone();
        let tools = self.tools();
        let cancel = CancelToken::new();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let thread_cancel = cancel.clone();
        std::thread::spawn(move || {
            let result = open_nexys_core::rtl::export(&project, &tools, &top, &thread_cancel, &mut |e| {
                let _ = tx.send(Msg::Event(e));
                ctx.request_repaint();
            });
            let _ = tx.send(Msg::RtlDone(result));
            ctx.request_repaint();
        });
        self.log.push((LineKind::Normal, "==> RTL schematic".into()));
        self.running =
            Some(Running { rx, cancel, stage: None, started: std::time::Instant::now(), notice: None });
    }

    /// The emulator runs the sources when it can (see [`emulator::Source`]).
    fn emulator_source(&self, bit: Option<PathBuf>) -> emulator::Source {
        let sources = self.analysis.top.clone().map(|top| (self.project.clone(), top, self.tools()));
        emulator::Source { bit, sources }
    }

    /// The bitstream the current project builds to, if it exists.
    fn current_bitstream(&self) -> Option<PathBuf> {
        let top = self.analysis.top.as_deref()?;
        Some(self.project.output_bit(top)).filter(|p| p.is_file())
    }

    fn start_program(&mut self, ctx: &egui::Context, target: program::Target) {
        let Some(bit) = self.current_bitstream() else { return };
        let (tx, rx) = mpsc::channel();
        let cancel = CancelToken::new();
        let thread_cancel = cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let opts = program::ProgramOptions::default();
            let result = program::program(&bit, target, &opts, &thread_cancel, &mut |l| {
                let _ = tx.send(ProgMsg::Line(l));
                ctx.request_repaint();
            });
            let summary = result
                .map(|r| match target {
                    program::Target::Fpga => format!("✔ FPGA configured via {} ({})", r.tool, r.device.name),
                    program::Target::Flash => match r.booted {
                        Some(true) => format!(
                            "✔ Platform Flash written via {}; the FPGA booted from it and the design now loads at every power-up.",
                            r.tool
                        ),
                        Some(false) => format!(
                            "⚠ Platform Flash written and verified via {}, but the FPGA did not boot from it: set the MODE jumper to ROM and press PROG.",
                            r.tool
                        ),
                        None => format!(
                            "✔ Platform Flash written via {}. With the MODE jumper on ROM, the design loads at power-up.",
                            r.tool
                        ),
                    },
                });
            let _ = tx.send(match summary {
                Err(program::ProgramError::UsbPermission(m)) => ProgMsg::NeedsPassword(target, m),
                Err(program::ProgramError::NeedsDriver(m)) => ProgMsg::NeedsDriver(target, m),
                other => ProgMsg::Done(other.map_err(|e| e.to_string())),
            });
            ctx.request_repaint();
        });
        self.log.push((LineKind::Normal, "==> Programming the board".into()));
        self.programming = Some(Programming { rx, cancel });
    }

    fn poll_program(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.programming else { return };
        let mut done = None;
        let mut program_again = None;
        while let Ok(m) = p.rx.try_recv() {
            match m {
                ProgMsg::Line(l) => {
                    let kind = LineKind::classify(&l);
                    self.log.push((kind, l));
                }
                ProgMsg::Done(r) => done = Some(r),
                ProgMsg::NeedsDriver(target, m) => {
                    self.log.push((LineKind::Normal, m));
                    self.driver_prompt = Some(target);
                    done = Some(Err("the board needs a USB driver".into()));
                }
                ProgMsg::DriverDone(target, r) => match r {
                    Ok(()) => program_again = Some(target),
                    Err(e) => done = Some(Err(format!("installing the USB driver: {e}"))),
                },
                ProgMsg::NeedsPassword(target, m) => {
                    self.log.push((LineKind::Normal, m));
                    self.password_prompt =
                        Some(PasswordPrompt { target, password: String::new(), error: None });
                    done = Some(Err("the board needs permission to be used over USB".into()));
                }
            }
        }
        if let Some(r) = done {
            self.notice = Some(match r {
                Ok(s) => s,
                Err(e) => format!("✖ Programming failed: {e}"),
            });
            self.programming = None;
        }
        if let Some(target) = program_again {
            self.programming = None;
            self.log.push((LineKind::Normal, "USB driver installed".into()));
            self.start_program(ctx, target);
        }
    }

    /// The layout file of the current top entity's bitstream, if the open flow wrote one.
    fn current_layout(&self) -> Option<PathBuf> {
        let bit = self.current_bitstream()?;
        Some(open_nexys_core::layout::path_for(&bit)).filter(|p| p.is_file())
    }

    fn open_layout(&mut self, path: &Path) {
        match layout::LayoutView::load(path) {
            Ok(v) => self.layout_view = Some(v),
            Err(e) => self.notice = Some(format!("✖ Could not open the layout: {e}")),
        }
    }

    /// Where file pickers start: the folder of the last HDL or UCF file picked, else the project root.
    fn pick_dir(&self) -> PathBuf {
        let last = self.project.sources.last().or(self.project.constraints.as_ref());
        last.and_then(|f| f.parent())
            .map(|d| self.project.root.join(d))
            .unwrap_or_else(|| self.project.root.clone())
    }

    fn save_mcs(&mut self) {
        let Some(bit) = self.current_bitstream() else { return };
        let Some(out) = rfd::FileDialog::new()
            .set_directory(bit.parent().unwrap_or(&self.project.root))
            .set_file_name(format!(
                "{}.mcs",
                bit.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
            ))
            .add_filter("Platform Flash image", &["mcs"])
            .save_file()
        else {
            return;
        };
        let result = (|| -> Result<(), String> {
            let mut data = std::fs::read(&bit).map_err(|e| e.to_string())?;
            if flash::startup_clock(&data).map_err(|e| e.to_string())? != flash::StartupClock::Cclk {
                data =
                    flash::with_startup_clock(&data, flash::StartupClock::Cclk).map_err(|e| e.to_string())?;
            }
            let mcs = flash::bit_to_mcs(&data, flash::XCF04S_BYTES).map_err(|e| e.to_string())?;
            std::fs::write(&out, mcs).map_err(|e| e.to_string())
        })();
        self.notice = Some(match result {
            Ok(()) => format!("Saved {}", out.display()),
            Err(e) => format!("✖ Could not write the .mcs: {e}"),
        });
    }

    fn poll_build(&mut self, ctx: &egui::Context) {
        let Some(run) = &mut self.running else { return };
        let mut done = None;
        let mut rtl_done = None;
        let mut sim_wave = None;
        while let Ok(msg) = run.rx.try_recv() {
            match msg {
                Msg::Event(BuildEvent::StageStarted { name, index, total }) => {
                    run.stage = Some((name, index, total));
                    self.log.push((LineKind::Normal, format!("==> [{}/{}] {name}", index + 1, total)));
                }
                Msg::Event(BuildEvent::Output { line, kind }) => self.log.push((kind, line)),
                Msg::Event(BuildEvent::Info(line)) => self.log.push((LineKind::Normal, line)),
                Msg::Event(BuildEvent::Notice(line)) => {
                    run.notice = Some(line.clone());
                    self.log.push((LineKind::Warning, line));
                }
                Msg::Event(BuildEvent::StageFinished { .. }) => {}
                Msg::Done(r) => done = Some(r.map(Ok)),
                Msg::SimDone(r, w) => {
                    done = Some(r.map(Err));
                    sim_wave = w;
                }
                Msg::RtlDone(r) => rtl_done = Some(r),
            }
        }
        if self.log.len() > MAX_LOG_LINES {
            let excess = self.log.len() - MAX_LOG_LINES;
            self.log.drain(..excess);
        }
        if let Some(r) = rtl_done {
            self.running = None;
            match r.map_err(|e| match e {
                BuildError::StageFailed { errors, .. } => errors
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Yosys could not read the design; see the log".into()),
                e => e.to_string(),
            }) {
                Ok(path) => match rtl::RtlView::load(
                    &path,
                    &self
                        .analysis
                        .scan
                        .entities
                        .iter()
                        .map(|e| (e.name.clone(), e.generics.clone()))
                        .collect::<Vec<_>>(),
                ) {
                    Ok(v) => self.rtl_view = Some(v),
                    Err(e) => self.notice = Some(format!("✖ RTL schematic: {e}")),
                },
                Err(e) => self.notice = Some(format!("✖ RTL schematic: {e}")),
            }
            return;
        }
        if let Some(result) = done {
            let secs = run.started.elapsed().as_secs_f64();
            self.outcome = Some(match result {
                Ok(Ok(o)) => {
                    // An open layout window follows the new build (or closes if there is none).
                    if self.layout_view.is_some() {
                        self.layout_view = o.layout.as_deref().and_then(|p| layout::LayoutView::load(p).ok());
                    }
                    // So does an open emulator: it runs the new bitstream from the start.
                    if self.emulator_view.is_some() {
                        let src = self.emulator_source(Some(o.bitstream.clone()));
                        self.emulator_view = Some(emulator::EmulatorView::start(src, ctx));
                    }
                    Outcome::Success(o, secs)
                }
                Ok(Err(o)) => {
                    match sim_wave {
                        Some(Ok(w)) => match &mut self.wave_view {
                            Some(v) => v.replace(*w, &o.wave, o.reports.clone(), o.stop_time),
                            None => {
                                self.wave_view =
                                    Some(wave::WaveView::new(*w, &o.wave, o.reports.clone(), o.stop_time))
                            }
                        },
                        Some(Err(e)) => {
                            self.notice = Some(format!("✖ Waveform not opened: {e}"));
                            // A view of this path from an earlier run is not the new waveform:
                            // "Show waveform" must read the file again, not reopen the old one.
                            if self.wave_view.as_ref().is_some_and(|v| v.path() == o.wave.as_path()) {
                                self.wave_view = None;
                            }
                        }
                        None => {}
                    }
                    Outcome::Simulated(o, secs)
                }
                Err(BuildError::StageFailed { stage, code, errors, hint }) => {
                    let mut msg = format!(
                        "{stage} failed{}",
                        code.map(|c| format!(" (exit code {c})")).unwrap_or_default()
                    );
                    if let Some(first) = errors.first() {
                        msg.push_str(&format!("\n{first}"));
                    }
                    Outcome::Failed(msg, hint)
                }
                Err(BuildError::Precheck(d)) if d.len() == 1 => Outcome::Failed(d[0].message.clone(), None),
                Err(BuildError::Precheck(_)) => {
                    Outcome::Failed("The design has errors; see the checks above.".into(), None)
                }
                Err(e) => Outcome::Failed(e.to_string(), None),
            });
            self.running = None;
        }
    }

    // --- UI sections -------------------------------------------------------------------

    fn menu(&mut self, ui: &mut egui::Ui) {
        egui::menu::bar(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("New project").clicked() {
                    ui.close_menu();
                    self.request(ui.ctx(), PendingAction::New);
                }
                if ui.button("Open project…").clicked() {
                    ui.close_menu();
                    self.request(ui.ctx(), PendingAction::Open(None));
                }
                ui.menu_button("Open example projects", |ui| {
                    for e in open_nexys_core::examples::EXAMPLES {
                        if ui.button(e.title).on_hover_text(e.about).clicked() {
                            ui.close_menu();
                            self.open_example(ui.ctx(), e);
                        }
                    }
                    if let Some(dir) = open_nexys_core::examples::default_dir() {
                        ui.separator();
                        let hint = format!(
                            "{}\nAn example is copied here when first opened; your changes to it are kept.",
                            dir.display()
                        );
                        if ui.button("Show the examples folder").on_hover_text(hint).clicked() {
                            ui.close_menu();
                            let _ = std::fs::create_dir_all(&dir);
                            open_folder(&dir);
                        }
                    }
                });
                if ui.button("Save project").clicked() {
                    ui.close_menu();
                    self.save_project(false);
                }
                if ui.button("Save project as…").clicked() {
                    ui.close_menu();
                    self.save_project(true);
                }
                ui.separator();
                if ui
                    .button("Open waveform file…")
                    .on_hover_text("A .ghw, .vcd or .fst from any simulator")
                    .clicked()
                {
                    ui.close_menu();
                    let dir = self.pick_dir();
                    if let Some(p) = rfd::FileDialog::new()
                        .add_filter("Waveforms", &["ghw", "vcd", "fst"])
                        .set_directory(dir)
                        .pick_file()
                    {
                        match wave::WaveView::open_file(&p, Vec::new(), None) {
                            Ok(v) => self.wave_view = Some(v),
                            Err(e) => self.notice = Some(format!("✖ Could not read the waveform: {e}")),
                        }
                    }
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.close_menu();
                    self.request(ui.ctx(), PendingAction::Quit);
                }
            });
            ui.menu_button("View", |ui| {
                let can = self.running.is_none() && self.analysis.top.is_some();
                if ui
                    .add_enabled(can, egui::Button::new("RTL schematic"))
                    .on_hover_text("The design's adders, muxes, registers and submodules wired together")
                    .clicked()
                {
                    ui.close_menu();
                    self.start_rtl(ui.ctx());
                }
                if ui
                    .add_enabled(self.wave_view.is_some(), egui::Button::new("Waveform"))
                    .on_hover_text("The signals of the last simulation over time")
                    .on_disabled_hover_text("Simulate a testbench first")
                    .clicked()
                {
                    ui.close_menu();
                    if let Some(v) = &mut self.wave_view {
                        v.open = true;
                    }
                }
                let layout = self.current_layout();
                if ui
                    .add_enabled(layout.is_some(), egui::Button::new("Chip layout"))
                    .on_hover_text("Where the design was placed on the chip and how it is routed")
                    .on_disabled_hover_text("Build with the open toolchain first")
                    .clicked()
                {
                    ui.close_menu();
                    if let Some(p) = layout {
                        self.open_layout(&p);
                    }
                }
            });
            ui.menu_button("Help", |ui| {
                ui.label(format!("Open Nexys {}", env!("CARGO_PKG_VERSION")));
                ui.label("Bitstreams for the Digilent Nexys 2 (Spartan-3E).");
                ui.hyperlink_to("Project page", env!("CARGO_PKG_REPOSITORY"));
                ui.separator();
                if ui.add_enabled(!self.updater.busy(), egui::Button::new("Check for updates")).clicked() {
                    ui.close_menu();
                    self.updater.check(ui.ctx(), true);
                }
                let mut auto = !self.settings.no_update_check;
                if ui
                    .checkbox(&mut auto, "Check for updates at startup")
                    .on_hover_text("Ask GitHub for the latest release each time Open Nexys opens")
                    .changed()
                {
                    self.settings.no_update_check = !auto;
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let name = self
                    .project_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "unsaved project".into());
                if self.is_dirty() {
                    ui.label(RichText::new("*").strong()).on_hover_text("Unsaved changes");
                }
                ui.weak(name);
            });
        });
    }

    fn design_section(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        ui.heading("Design");
        egui::Grid::new("design").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Sources");
            ui.vertical(|ui| {
                let mut remove = None;
                for (i, src) in self.project.sources.iter().enumerate() {
                    ui.horizontal(|ui| {
                        // "🗙" is in egui's built-in icon font; "✕" is not and shows as a box.
                        if ui.small_button("🗙").on_hover_text("Remove from project").clicked() {
                            remove = Some(i);
                        }
                        let color = if src.is_file() { None } else { Some(RED) };
                        let mut text = RichText::new(display_rel(&self.project.root, src)).monospace();
                        if let Some(c) = color {
                            text = text.color(c);
                        }
                        ui.label(text).on_hover_text(src.display().to_string());
                    });
                }
                if let Some(i) = remove {
                    self.project.sources.remove(i);
                    changed = true;
                }
                if ui.button("Add HDL files…").clicked() {
                    if let Some(files) = rfd::FileDialog::new()
                        .set_directory(self.pick_dir())
                        .add_filter("HDL sources", &["vhd", "vhdl", "v"])
                        .pick_files()
                    {
                        self.add_files(ui.ctx(), files);
                    }
                }
            });
            ui.end_row();

            ui.label("Constraints");
            ui.horizontal(|ui| {
                let text = self
                    .project
                    .constraints
                    .as_ref()
                    .map(|p| display_rel(&self.project.root, p))
                    .unwrap_or_else(|| "(none)".into());
                ui.label(RichText::new(text).monospace());
                if ui.button("Choose .ucf…").clicked() {
                    if let Some(f) = rfd::FileDialog::new()
                        .set_directory(self.pick_dir())
                        .add_filter("UCF constraints", &["ucf"])
                        .pick_file()
                    {
                        self.project.constraints = Some(f);
                        changed = true;
                    }
                }
                let (label, tip) = if self.project.constraints.is_some() {
                    ("Edit in I/O Planner…", "Edit the pins in a table, next to the board's resources")
                } else {
                    ("Generate with I/O Planner…", "Make a .ucf by picking a board resource for each port")
                };
                if ui.button(label).on_hover_text(tip).clicked() {
                    self.open_planner();
                }
            });
            ui.end_row();

            ui.label("Top entity");
            let detected = self.analysis.scan.guess_top().map(|e| e.name.clone());
            let current = match (&self.project.top, &detected) {
                (Some(t), _) => t.clone(),
                (None, Some(d)) => format!("auto ({d})"),
                (None, None) => "auto".into(),
            };
            egui::ComboBox::from_id_salt("top").selected_text(current).show_ui(ui, |ui| {
                if ui.selectable_label(self.project.top.is_none(), "auto").clicked() {
                    self.project.top = None;
                    changed = true;
                }
                let names: Vec<String> = self.analysis.scan.entities.iter().map(|e| e.name.clone()).collect();
                for name in names {
                    let sel = self.project.top.as_deref() == Some(name.as_str());
                    if ui.selectable_label(sel, &name).clicked() {
                        self.project.top = Some(name);
                        changed = true;
                    }
                }
            });
            ui.end_row();

            let benches: Vec<String> =
                self.analysis.scan.testbenches().iter().map(|e| e.name.clone()).collect();
            if !benches.is_empty() || self.project.sim.top.is_some() {
                ui.label("Testbench");
                let current = match (&self.project.sim.top, benches.as_slice()) {
                    (Some(t), _) => t.clone(),
                    (None, [only]) => format!("auto ({only})"),
                    (None, _) => "auto".into(),
                };
                egui::ComboBox::from_id_salt("testbench").selected_text(current).show_ui(ui, |ui| {
                    if ui.selectable_label(self.project.sim.top.is_none(), "auto").clicked() {
                        self.project.sim.top = None;
                        changed = true;
                    }
                    for name in benches {
                        let sel = self.project.sim.top.as_deref() == Some(name.as_str());
                        if ui.selectable_label(sel, &name).clicked() {
                            self.project.sim.top = Some(name);
                            changed = true;
                        }
                    }
                });
                ui.end_row();
            }
        });
        if changed {
            self.changed();
        }
    }

    fn options_section(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut reprobe = false;
        ui.heading("Options");
        egui::Grid::new("options").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Board");
            let is_1200 = self.project.device.part.eq_ignore_ascii_case("xc3s1200e");
            egui::ComboBox::from_id_salt("board")
                .selected_text(if is_1200 { "Nexys 2 1200K (XC3S1200E)" } else { "Nexys 2 500K (XC3S500E)" })
                .show_ui(ui, |ui| {
                    if ui.selectable_label(!is_1200, "Nexys 2 500K (XC3S500E)").clicked() {
                        self.project.device = Device::nexys2_500k();
                        changed = true;
                    }
                    if ui.selectable_label(is_1200, "Nexys 2 1200K (XC3S1200E)").clicked() {
                        self.project.device = Device::nexys2_1200k();
                        changed = true;
                    }
                });
            ui.end_row();

            ui.label("Programming via");
            ui.horizontal(|ui| {
                let clk = &mut self.project.build.startup_clk;
                changed |= ui
                    .radio_value(clk, StartupClk::Jtag, "JTAG (Adept / USB)")
                    .on_hover_text("Bitstream loaded over USB/JTAG")
                    .changed();
                changed |= ui
                    .radio_value(clk, StartupClk::Cclk, "Platform Flash")
                    .on_hover_text("Bitstream stored in the on-board flash and loaded at power-up")
                    .changed();
            });
            ui.end_row();

            ui.label("Toolchain");
            ui.vertical(|ui| {
                egui::ComboBox::from_id_salt("backend")
                    .selected_text(self.project.build.backend.label())
                    .show_ui(ui, |ui| {
                        for kind in BackendKind::ALL {
                            if ui
                                .selectable_value(&mut self.project.build.backend, kind, kind.label())
                                .changed()
                            {
                                changed = true;
                                reprobe = true;
                            }
                        }
                    });
                if self.project.build.backend == BackendKind::Ise {
                    ui.horizontal(|ui| {
                        ui.label("ISE folder:");
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut self.settings.ise_path)
                                .hint_text("auto-detect (e.g. C:\\Xilinx\\14.7)")
                                .desired_width(280.0),
                        );
                        reprobe |= r.lost_focus();
                        if ui.button("Browse…").clicked() {
                            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                                self.settings.ise_path = d.display().to_string();
                                reprobe = true;
                            }
                        }
                        if ui.button("Detect").clicked() {
                            reprobe = true;
                        }
                    });
                }
                if self.unpacking.is_some() {
                    ui.horizontal(|ui| {
                        busy_dots(ui);
                        ui.label("Unpacking the bundled tools (first start only)…");
                    });
                } else if let Some((_, status)) = &self.toolchain {
                    let (mark, color) = if status.ok { ("✔", GREEN) } else { ("✖", RED) };
                    ui.label(RichText::new(format!("{mark} {}", status.summary)).color(color));
                    for d in &status.details {
                        ui.weak(d);
                    }
                }
            });
            ui.end_row();

            ui.label("Constraints");
            changed |= ui
                .checkbox(
                    &mut self.project.build.allow_unmatched_constraints,
                    "Allow UCF nets that are not in the design",
                )
                .on_hover_text("Lets you keep a full board UCF and only use some of its pins")
                .changed();
            ui.end_row();

            ui.label("Output");
            ui.horizontal(|ui| {
                let top = self.analysis.top.clone().unwrap_or_else(|| "top".into());
                let out = self.project.output_bit(&top);
                ui.label(RichText::new(display_rel(&self.project.root, &out)).monospace());
                if ui.button("Change…").clicked() {
                    if let Some(f) = rfd::FileDialog::new()
                        .set_directory(out.parent().unwrap_or(&self.project.root))
                        .set_file_name(format!("{top}.bit"))
                        .add_filter("Bitstream", &["bit"])
                        .save_file()
                    {
                        self.project.build.output = Some(f);
                        changed = true;
                    }
                }
                if self.project.build.output.is_some() && ui.small_button("Default").clicked() {
                    self.project.build.output = None;
                    changed = true;
                }
            });
            ui.end_row();
        });
        if changed {
            self.changed();
        }
        if reprobe {
            self.probe();
        }
    }

    fn checks_section(&mut self, ui: &mut egui::Ui) {
        let diags = &self.analysis.diagnostics;
        if diags.is_empty() {
            if let Some(top) = &self.analysis.top {
                ui.label(RichText::new(format!("✔ Checks passed. Top entity: {top}")).color(GREEN));
            }
            return;
        }
        let errors = diags.iter().filter(|d| d.severity == Severity::Error).count();
        let warnings = diags.iter().filter(|d| d.severity == Severity::Warning).count();
        ui.strong(format!(
            "Checks: {errors} error{}, {warnings} warning{}",
            if errors == 1 { "" } else { "s" },
            if warnings == 1 { "" } else { "s" }
        ));
        // A long list scrolls on its own instead of pushing everything else away.
        egui::ScrollArea::vertical().id_salt("checks").max_height(160.0).auto_shrink([false, true]).show(
            ui,
            |ui| {
                for d in diags {
                    let color = match d.severity {
                        Severity::Error => RED,
                        Severity::Warning => YELLOW,
                        Severity::Info => ui.visuals().text_color(),
                    };
                    let location = match (&d.file, d.line) {
                        (Some(f), Some(l)) => format!("{}:{l}: ", display_rel(&self.project.root, f)),
                        (Some(f), None) => format!("{}: ", display_rel(&self.project.root, f)),
                        _ => String::new(),
                    };
                    ui.label(RichText::new(format!("{}: {location}{}", d.severity, d.message)).color(color));
                }
            },
        );
    }

    fn actions_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut open_layout: Option<PathBuf> = None;
        ui.horizontal(|ui| {
            let busy = self.running.is_some();
            let can_build =
                !busy && !self.analysis.has_errors() && self.toolchain.as_ref().is_some_and(|(_, s)| s.ok);
            let build = ui.add_enabled(
                can_build,
                egui::Button::new(RichText::new("▶  Build bitstream").strong())
                    .min_size([170.0, 30.0].into()),
            );
            if build.clicked() {
                self.start_build(ctx);
            }
            let has_bench = self.project.sim.top.is_some() || !self.analysis.scan.testbenches().is_empty();
            if ui
                .add_enabled(
                    !busy && has_bench,
                    egui::Button::new("⏵ Simulate").min_size([110.0, 30.0].into()),
                )
                .on_hover_text("Run the testbench with GHDL and write a waveform")
                .on_disabled_hover_text(if has_bench {
                    "Wait for the running task to end"
                } else {
                    "Add a testbench (an entity without ports) to simulate"
                })
                .clicked()
            {
                self.start_sim(ctx);
            }
            if has_bench {
                self.stop_time_field(ui, !busy);
            }
            // Needs only the sources and a top entity (no pins), like a simulation.
            if ui
                .add_enabled(!busy && self.analysis.top.is_some(), egui::Button::new("RTL schematic").min_size([110.0, 30.0].into()))
                .on_hover_text("Show the design's adders, muxes, registers and submodules wired together (no build needed)")
                .clicked()
            {
                self.start_rtl(ctx);
            }
            if let Some(run) = &self.running {
                if ui.button("Cancel").clicked() {
                    run.cancel.cancel();
                }
                if let Some((name, i, n)) = run.stage {
                    ui.label(format!("{}/{} {name}", i + 1, n));
                }
                busy_dots(ui);
                ui.weak(format!("{:.0}s", run.started.elapsed().as_secs_f64()));
            }
        });
        if let Some(n) = self.running.as_ref().and_then(|r| r.notice.as_ref()) {
            ui.label(RichText::new(n).color(YELLOW).small());
        }

        ui.horizontal(|ui| {
            let has_top = self.analysis.top.is_some();
            let have_bit = self.current_bitstream().is_some();
            let idle = self.running.is_none() && self.programming.is_none();
            let why_not = if have_bit { "Wait for the running task to end" } else { "Build the bitstream first" };
            if ui
                .add_enabled(have_bit && idle, egui::Button::new("⚡ Program FPGA"))
                .on_hover_text("Load the design over USB (lost at power-off)")
                .on_disabled_hover_text(why_not)
                .clicked()
            {
                self.start_program(ctx, program::Target::Fpga);
            }
            if ui
                .add_enabled(have_bit && idle, egui::Button::new("Write to flash"))
                .on_hover_text("Store the design in the Platform Flash (kept at power-off)")
                .on_disabled_hover_text(why_not)
                .clicked()
            {
                self.start_program(ctx, program::Target::Flash);
            }
            if ui
                .add_enabled(have_bit && idle, egui::Button::new("Save .mcs…"))
                .on_disabled_hover_text(why_not)
                .clicked()
            {
                self.save_mcs();
            }
            // Runs the sources, which needs the UCF to know their pins; else the bitstream.
            let can_emulate = have_bit || (has_top && self.project.constraints.is_some());
            if ui
                .add_enabled(can_emulate, egui::Button::new("Emulate board"))
                .on_hover_text(
                    "Run the design on a simulated Nexys 2 (no build needed): flip its switches, press its buttons, watch its LEDs and display",
                )
                .on_disabled_hover_text(if has_top {
                    "Add a UCF first: it says which pins the design uses"
                } else {
                    "Add the design's VHDL sources first"
                })
                .clicked()
            {
                let src = self.emulator_source(self.current_bitstream());
                self.emulator_view = Some(emulator::EmulatorView::start(src, ctx));
            }
            if let Some(p) = &self.programming {
                if ui.button("Cancel").clicked() {
                    p.cancel.cancel();
                }
                busy_dots(ui);
            }
        });

        match &self.outcome {
            Some(Outcome::Success(o, secs)) => {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("✔ Bitstream ready in {secs:.0}s: {}", o.bitstream.display()))
                        .color(GREEN)
                        .strong(),
                );
                ui.horizontal(|ui| {
                    if ui.button("Open folder").clicked() {
                        if let Some(dir) = o.bitstream.parent() {
                            open_folder(dir);
                        }
                    }
                    if ui.button("Copy path").clicked() {
                        ui.ctx().copy_text(o.bitstream.display().to_string());
                    }
                    match &o.layout {
                        Some(p) => {
                            if ui
                                .button("View layout")
                                .on_hover_text("Where the design was placed on the chip and how it is routed")
                                .clicked()
                            {
                                open_layout = Some(p.clone());
                            }
                        }
                        None => {
                            ui.add_enabled(false, egui::Button::new("View layout"))
                                .on_disabled_hover_text("The layout view needs the open toolchain");
                        }
                    }
                });
                let s = &o.summary;
                // Wrapped side by side: a few lines instead of one per resource.
                ui.horizontal_wrapped(|ui| {
                    for (i, (label, value)) in s.utilization.iter().enumerate() {
                        if i > 0 {
                            ui.weak("·");
                        }
                        ui.label(format!("{}: {value}", label.trim_start_matches("Number of ")));
                    }
                });
                match s.timing_met {
                    Some(true) => {
                        ui.label(
                            RichText::new(format!(
                                "Timing met{}",
                                s.max_frequency.as_ref().map(|f| format!(" (max {f})")).unwrap_or_default()
                            ))
                            .color(GREEN),
                        );
                    }
                    Some(false) => {
                        let msg = match &s.max_frequency {
                            Some(f) if f.contains("estimated") => format!("Timing NOT met (max {f})"),
                            _ => "Timing NOT met; see the .twr report".to_string(),
                        };
                        ui.label(RichText::new(msg).color(RED));
                    }
                    None => {}
                }
            }
            Some(Outcome::Simulated(o, secs)) => {
                ui.add_space(4.0);
                let (text, color) = if o.passed {
                    (format!("✔ Simulation of {} passed in {secs:.0}s", o.testbench), GREEN)
                } else {
                    (
                        format!(
                            "✖ Simulation of {} failed: {} error{}",
                            o.testbench,
                            o.errors,
                            if o.errors == 1 { "" } else { "s" }
                        ),
                        RED,
                    )
                };
                ui.label(RichText::new(text).color(color).strong());
                if o.hit_stop_time {
                    let at = o.stop_time.map(open_nexys_core::wave::format_time).unwrap_or_default();
                    ui.label(
                        RichText::new(format!(
                            "Ran for {at}, the stop time; checks after that never ran. \
                             Need longer? Change the time next to Simulate."
                        ))
                        .weak(),
                    );
                }
                ui.horizontal(|ui| {
                    if o.wave.is_file() {
                        if ui.button("Show waveform").clicked() {
                            match &mut self.wave_view {
                                Some(v) if v.path() == o.wave => v.open = true,
                                _ => match wave::WaveView::open_file(&o.wave, o.reports.clone(), o.stop_time)
                                {
                                    Ok(v) => self.wave_view = Some(v),
                                    Err(e) => {
                                        self.notice = Some(format!("✖ Could not read the waveform: {e}"))
                                    }
                                },
                            }
                        }
                        if let Some(v) = sim::find_viewer() {
                            let name =
                                v.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                            if ui.button(format!("Open in {name}")).clicked() {
                                if let Err(e) = sim::open_viewer(&v, &o.wave) {
                                    self.notice = Some(format!("✖ Could not start {}: {e}", v.display()));
                                }
                            }
                        }
                        if ui.button("Open folder").clicked() {
                            if let Some(dir) = o.wave.parent() {
                                open_folder(dir);
                            }
                        }
                    }
                });
            }
            Some(Outcome::Failed(msg, hint)) => {
                ui.add_space(4.0);
                ui.label(RichText::new(format!("✖ {msg}")).color(RED));
                if let Some(h) = hint {
                    ui.label(RichText::new(format!("Hint: {h}")).italics());
                }
            }
            None => {}
        }
        if let Some(n) = &self.notice {
            if n.starts_with('⚠') {
                ui.label(RichText::new(n).color(ORANGE));
            } else if n.starts_with('✖') {
                ui.label(RichText::new(n).color(RED));
            } else {
                ui.label(n);
            }
        }
        if let Some(p) = open_layout {
            self.open_layout(&p);
        }
    }

    fn log_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Build log");
            if ui.small_button("Clear").clicked() {
                self.log.clear();
            }
            if ui.small_button("Copy").clicked() {
                let text: Vec<&str> = self.log.iter().map(|(_, l)| l.as_str()).collect();
                ui.ctx().copy_text(text.join("\n"));
            }
        });
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
        egui::ScrollArea::both().auto_shrink([false, false]).stick_to_bottom(true).show_rows(
            ui,
            row_height,
            self.log.len(),
            |ui, range| {
                for (kind, line) in &self.log[range] {
                    let tone = tone(*kind, line);
                    let mut text = RichText::new(line).monospace();
                    if let Some(c) = LOG_COLORS[tone as usize] {
                        text = text.color(c);
                    }
                    if tone == Tone::Header {
                        text = text.strong();
                    }
                    ui.label(text);
                }
            },
        );
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Once, when the window opens (the monitor is not always known on the first frame).
        if !self.fitted {
            let v = ctx.input(|i| i.viewport().clone());
            if let (Some(window), Some(monitor)) = (v.inner_rect, v.monitor_size) {
                self.fitted = true;
                let free = v.maximized != Some(true) && v.fullscreen != Some(true);
                if let Some(size) = fit_to_monitor(window.size(), monitor).filter(|_| free) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                    // Centred too, or its end could still be off the screen. Only on the main
                    // monitor, the one at 0,0: egui does not tell where the others are.
                    let on_main =
                        |r: &egui::Rect| egui::Rect::from_min_size(egui::Pos2::ZERO, monitor).contains(r.min);
                    if let Some(outer) = v.outer_rect.filter(on_main) {
                        let frame = outer.size() - window.size();
                        let room = (monitor - size - frame - egui::vec2(0.0, 48.0)).max(egui::Vec2::ZERO);
                        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition((room / 2.0).to_pos2()));
                    }
                }
            }
        }
        self.poll_build(ctx);
        self.poll_program(ctx);
        if self.unpacking.as_ref().is_some_and(|rx| rx.try_recv().is_ok()) {
            self.unpacking = None;
            self.probe();
        }

        // Closing the window with unsaved changes asks first, like File > Quit.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && self.is_dirty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending = Some(PendingAction::Quit);
        }

        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            self.add_files(ctx, dropped);
        }
        if self.needs_analysis && self.running.is_none() {
            self.analysis = self.project.analyze();
            self.needs_analysis = false;
            self.sync_planner();
        }

        let title = format!(
            "{}{} - Open Nexys",
            if self.is_dirty() { "*" } else { "" },
            self.project_path
                .as_ref()
                .and_then(|p| p.parent())
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "unsaved project".into())
        );
        if self.window_title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }

        egui::TopBottomPanel::top("menu").show(ctx, |ui| self.menu(ui));
        match self.updater.show(ctx, self.settings.skip_version.as_deref()) {
            updater::Action::None => {}
            updater::Action::Skip(v) => self.settings.skip_version = Some(v),
            updater::Action::Restart => {
                self.updater.relaunch_on_exit();
                self.request(ctx, PendingAction::Quit);
            }
        }
        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Project, RichText::new("Project").strong());
                let label = if self.planner_dirty() { "I/O Planner *" } else { "I/O Planner" };
                if ui.selectable_label(self.tab == Tab::Planner, RichText::new(label).strong()).clicked() {
                    self.open_planner();
                }
            });
        });
        if self.tab == Tab::Planner {
            self.planner_ui(ctx);
        } else {
            // The form takes only the height it needs (scrolling past ~55% of the window); the
            // buttons sit right below it and the log fills whatever space is left.
            egui::TopBottomPanel::top("form").show(ctx, |ui| {
                let max = ctx.screen_rect().height() * 0.55;
                egui::ScrollArea::vertical()
                    .max_height(max)
                    .min_scrolled_height(max)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if self.project.sources.is_empty() {
                            ui.label(
                                RichText::new(
                                    "Drop your .vhd and .ucf files here, or open a nexys.toml project.",
                                )
                                .italics(),
                            );
                            ui.add_space(6.0);
                        }
                        self.design_section(ui);
                        ui.add_space(8.0);
                        self.options_section(ui);
                        ui.add_space(8.0);
                        ui.separator();
                        self.checks_section(ui);
                    });
            });
            egui::TopBottomPanel::top("actions").show(ctx, |ui| {
                ui.add_space(4.0);
                self.actions_section(ui, ctx);
                ui.add_space(2.0);
            });
            egui::CentralPanel::default().show(ctx, |ui| self.log_panel(ui));
        }
        if let Some(v) = &mut self.layout_view {
            v.show(ctx);
            if !v.open {
                self.layout_view = None;
            }
        }
        if let Some(v) = &mut self.rtl_view {
            v.show(ctx);
            if !v.open {
                self.rtl_view = None;
            }
        }
        if let Some(v) = self.wave_view.as_mut().filter(|v| v.open) {
            v.show(ctx);
        }
        if let Some(v) = &mut self.emulator_view {
            v.show(ctx);
            if !v.open {
                self.emulator_view = None;
            }
        }
        self.unsaved_dialog(ctx);
        self.password_dialog(ctx);
        self.driver_dialog(ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
    }
}

/// "Something is running": dots going round, a few steps a second. `egui::Spinner` redraws
/// the whole window at the display's rate, taking CPU from the very tools it waits for.
pub(crate) fn busy_dots(ui: &mut egui::Ui) {
    const DOTS: usize = 8;
    const STEP: f64 = 0.125;
    let size = ui.style().spacing.interact_size.y;
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::hover());
    let step = (ui.input(|i| i.time) / STEP) as usize % DOTS;
    let color = ui.visuals().strong_text_color();
    for i in 0..DOTS {
        let angle = i as f32 / DOTS as f32 * std::f32::consts::TAU;
        let age = (step + DOTS - i) % DOTS;
        let at = rect.center() + egui::Vec2::angled(angle) * size * 0.32;
        ui.painter().circle_filled(at, size * 0.075, color.gamma_multiply(1.0 - age as f32 / DOTS as f32));
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(STEP));
}

fn display_rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).display().to_string()
}

fn open_folder(dir: &Path) {
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    let _ = std::process::Command::new(program).arg(dir).spawn();
}

#[cfg(test)]
mod window_tests {
    use super::*;

    #[test]
    fn fits_small_screens() {
        let default = egui::vec2(960.0, 760.0);
        assert_eq!(fit_to_monitor(default, egui::vec2(1920.0, 1080.0)), None);
        assert_eq!(fit_to_monitor(default, egui::vec2(1366.0, 768.0)), Some(egui::vec2(960.0, 680.0)));
        // Never under the smallest size the window can have.
        assert_eq!(fit_to_monitor(default, egui::vec2(640.0, 480.0)), Some(egui::vec2(640.0, 480.0)));
    }
}

#[cfg(test)]
mod log_tone_tests {
    use super::*;

    #[test]
    fn classifies_log_lines() {
        let t = |l: &str| tone(LineKind::classify(l), l);
        assert!(t("error: no HDL source files") == Tone::Error);
        assert!(t("Warning: Shift register inference not yet supported") == Tone::Warning);
        assert!(t("==> [1/2] Synthesize (GHDL + Yosys)") == Tone::Header);
        assert!(t("FPGA configured (DONE is high)") == Tone::Success);
        assert!(t("Loading the FPGA: 46%") == Tone::Progress);
        assert!(t("2.1. Executing Verilog-2005 frontend") == Tone::Section);
        assert!(t("Erasing the xcf04s") == Tone::Normal);
    }
}
