//! Updates: the latest release checked at every start (unless turned off), a banner when
//! there is a newer one, and the update downloaded and installed in place
//! ([`open_nexys_core::update`]), then the program started again.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText};
use open_nexys_core::update::{self, Install, Release};

/// Set when the program should start again as it exits (after an update): the executable.
pub static RELAUNCH: Mutex<Option<PathBuf>> = Mutex::new(None);

enum State {
    Idle,
    Checking {
        rx: Receiver<Result<Release, String>>,
        manual: bool,
    },
    UpToDate,
    Available(Release),
    Downloading {
        rx: Receiver<Result<(), String>>,
        release: Release,
        done: Arc<AtomicU64>,
        total: Arc<AtomicU64>,
    },
    Installed(Release),
    Failed {
        error: String,
        page: Option<String>,
    },
}

pub struct Updater {
    state: State,
    install: Install,
    /// The banner closed for this session.
    dismissed: bool,
    /// Checked from the menu: shown even when it is the skipped version.
    manual: bool,
}

/// What the app should do after the banner.
pub enum Action {
    None,
    /// Skip this version from now on.
    Skip(String),
    /// Quit, to start the new version.
    Restart,
}

impl Updater {
    pub fn new() -> Self {
        // What an earlier update left aside.
        std::thread::spawn(update::cleanup);
        Updater { state: State::Idle, install: Install::detect(), dismissed: false, manual: false }
    }

    /// Check for a newer release in the background. `manual`: asked from the menu (say so
    /// when there is none, show it even if skipped).
    pub fn check(&mut self, ctx: &egui::Context, manual: bool) {
        if matches!(self.state, State::Checking { .. } | State::Downloading { .. } | State::Installed(_)) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(update::latest());
            ctx.request_repaint();
        });
        self.state = State::Checking { rx, manual };
        self.manual = manual;
        if manual {
            self.dismissed = false;
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self.state, State::Checking { .. } | State::Downloading { .. })
    }

    /// The banner (a top panel), when there is something to say. `skipped`: the version
    /// the user chose to skip.
    pub fn show(&mut self, ctx: &egui::Context, skipped: Option<&str>) -> Action {
        self.poll();
        let mut action = Action::None;
        let visible = match &self.state {
            State::Idle | State::Checking { manual: false, .. } => false,
            State::Available(r) => !self.dismissed && (self.manual || skipped != Some(r.version.as_str())),
            _ => !self.dismissed,
        };
        if !visible {
            return action;
        }
        egui::TopBottomPanel::top("update-banner").show(ctx, |ui| {
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                let mut close = false;
                match &self.state {
                    State::Idle => {}
                    State::Checking { .. } => {
                        ui.add(egui::Spinner::new());
                        ui.label("Checking for updates…");
                    }
                    State::UpToDate => {
                        ui.label(format!("✔ Open Nexys {} is the latest release.", update::current()));
                        close = ui.small_button("OK").clicked();
                    }
                    State::Available(r) => {
                        ui.label(
                            RichText::new(format!(
                                "⬆ Open Nexys {} is available (you have {}).",
                                r.version,
                                update::current()
                            ))
                            .strong(),
                        );
                        let r = r.clone();
                        if r.asset_for(&self.install).is_some() {
                            if ui
                                .button("Update now")
                                .on_hover_text(format!("Download it and replace {}", self.install.describe()))
                                .clicked()
                            {
                                self.start(ctx, r.clone());
                            }
                        } else {
                            ui.hyperlink_to("Download", &r.page).on_hover_text(
                                "This copy was not installed from a release file, so it cannot replace itself",
                            );
                        }
                        ui.hyperlink_to("What's new", &r.page);
                        if ui.small_button("Skip this version").clicked() {
                            action = Action::Skip(r.version.clone());
                        }
                        close = ui.small_button("Later").clicked();
                    }
                    State::Downloading { release, done, total, .. } => {
                        let (d, t) = (done.load(Ordering::Relaxed), total.load(Ordering::Relaxed));
                        let f = if t > 0 { d as f32 / t as f32 } else { 0.0 };
                        ui.label(format!("Downloading Open Nexys {}…", release.version));
                        ui.add(
                            egui::ProgressBar::new(f)
                                .desired_width(220.0)
                                .text(format!("{:.1} / {:.1} MB", d as f64 / 1e6, t as f64 / 1e6)),
                        );
                    }
                    State::Installed(r) => {
                        ui.label(
                            RichText::new(format!("✔ Open Nexys {} is installed.", r.version))
                                .color(Color32::from_rgb(70, 180, 90))
                                .strong(),
                        );
                        if ui.button("Restart now").clicked() {
                            action = Action::Restart;
                        }
                        ui.weak("(or it starts next time)");
                    }
                    State::Failed { error, page } => {
                        ui.colored_label(Color32::from_rgb(230, 80, 80), format!("✖ Update failed: {error}"));
                        if let Some(p) = page {
                            ui.hyperlink_to("Download it by hand", p);
                        }
                        close = ui.small_button("OK").clicked();
                    }
                }
                if close {
                    self.dismissed = true;
                }
            });
            ui.add_space(3.0);
        });
        if let State::Downloading { .. } = self.state {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        action
    }

    fn start(&mut self, ctx: &egui::Context, release: Release) {
        let (tx, rx) = mpsc::channel();
        let done = Arc::new(AtomicU64::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let (d, t, install, r, ctx) =
            (done.clone(), total.clone(), self.install.clone(), release.clone(), ctx.clone());
        std::thread::spawn(move || {
            let res = update::update(&install, &r, &mut |a, b| {
                d.store(a, Ordering::Relaxed);
                t.store(b, Ordering::Relaxed);
            });
            let _ = tx.send(res);
            ctx.request_repaint();
        });
        self.state = State::Downloading { rx, release, done, total };
    }

    fn poll(&mut self) {
        let next = match &self.state {
            State::Checking { rx, manual } => match rx.try_recv() {
                Ok(Ok(r)) if r.is_newer() => Some(State::Available(r)),
                Ok(Ok(_)) => Some(if *manual { State::UpToDate } else { State::Idle }),
                // At startup a failed check (offline) says nothing.
                Ok(Err(e)) => {
                    Some(if *manual { State::Failed { error: e, page: None } } else { State::Idle })
                }
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(State::Idle),
            },
            State::Downloading { rx, release, .. } => match rx.try_recv() {
                Ok(Ok(())) => Some(State::Installed(release.clone())),
                Ok(Err(error)) => Some(State::Failed { error, page: Some(release.page.clone()) }),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(State::Failed {
                    error: "the download stopped".into(),
                    page: Some(release.page.clone()),
                }),
            },
            _ => None,
        };
        if let Some(s) = next {
            self.state = s;
        }
    }

    /// Ask for the new version to start when this one exits.
    pub fn relaunch_on_exit(&self) {
        if let Some(p) = self.install.relaunch_path() {
            *RELAUNCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
        }
    }
}

/// Start the new version, if an update asked for it (after the window closed).
pub fn relaunch_if_asked() {
    let p = RELAUNCH.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(p) = p {
        if let Err(e) = update::relaunch(&p) {
            eprintln!("open-nexys: {e}");
        }
    }
}
