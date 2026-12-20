//! The I/O Planner tab: a table of top-level port bits with their pins and I/O settings,
//! the board's resources beside it, and a UCF written from it.

use std::path::PathBuf;

use eframe::egui::{self, RichText};
use open_nexys_core::board::{self, ResourceKind};
use open_nexys_core::check::CheckOptions;
use open_nexys_core::pinplan::{self, PinPlan, Pull};
use open_nexys_core::vhdl::{Entity, PortDir};
use open_nexys_core::{Diagnostic, Severity};

use crate::{display_rel, App, Tab, GREEN, RED, YELLOW};

pub struct Planner {
    pub plan: PinPlan,
    selected: Option<usize>,
    /// The UCF the plan was read from or last saved to.
    pub source: Option<PathBuf>,
    /// Edited since loaded or saved.
    pub dirty: bool,
    problems: Vec<(Option<usize>, Diagnostic)>,
    /// What happened when the plan was made (read from a file, matched by name, ...).
    note: Option<String>,
    /// The user agreed that saving over `source` drops its comments.
    comments_ok: bool,
    /// Waiting for the "drop comments?" answer.
    confirm_overwrite: bool,
}

impl Planner {
    fn refresh(&mut self, top: &Entity, opts: CheckOptions) {
        self.problems = self.plan.check(top, opts);
    }

    fn row_severity(&self, row: usize) -> Option<Severity> {
        self.problems.iter().filter(|(r, _)| *r == Some(row)).map(|(_, d)| d.severity).max()
    }
}

/// Cell text for an optional setting.
fn or_default(v: &str) -> &str {
    if v.is_empty() {
        "default"
    } else {
        v
    }
}

fn dir_label(d: PortDir) -> &'static str {
    match d {
        PortDir::In => "Input",
        PortDir::Out => "Output",
        PortDir::InOut => "Inout",
        PortDir::Buffer => "Buffer",
        PortDir::Linkage => "Linkage",
    }
}

impl App {
    pub(crate) fn top_entity(&self) -> Option<&Entity> {
        self.analysis.top.as_deref().and_then(|t| self.analysis.scan.entity(t))
    }

    fn check_options(&self) -> CheckOptions {
        CheckOptions { allow_unmatched: self.project.build.allow_unmatched_constraints }
    }

    /// Show the planner tab, making a plan first if there is none.
    pub(crate) fn open_planner(&mut self) {
        self.tab = Tab::Planner;
        if self.planner.is_none() {
            self.planner = self.top_entity().cloned().map(|top| self.new_planner(&top));
        }
    }

    /// A plan for `top` from the project's .ucf, or matched by name when there is none.
    fn new_planner(&self, top: &Entity) -> Planner {
        let source = self.project.constraints.clone();
        let (plan, note) = match pinplan::plan_from_file(top, &self.project.device, source.as_deref()) {
            Ok((plan, Some(report))) => {
                let mut note = format!(
                    "Read {} of {} pins from {}.",
                    plan.assigned(),
                    plan.rows.len(),
                    source.as_deref().map(|p| display_rel(&self.project.root, p)).unwrap_or_default()
                );
                if !report.dropped.is_empty() {
                    note.push_str(&format!(
                        " Left out nets that are not ports of `{}`: {}.",
                        top.name,
                        report.dropped.join(", ")
                    ));
                }
                (plan, note)
            }
            Ok((mut plan, None)) => {
                let n = plan.auto_assign();
                let note = format!(
                    "No .ucf yet: {n} of {} pins matched by port name. Assign the rest, then save.",
                    plan.rows.len()
                );
                (plan, note)
            }
            Err(e) => (PinPlan::new(top, &self.project.device), e),
        };
        let mut p = Planner {
            plan,
            selected: None,
            source: source.filter(|s| s.exists()),
            dirty: false,
            problems: Vec::new(),
            note: Some(note),
            comments_ok: false,
            confirm_overwrite: false,
        };
        p.refresh(top, self.check_options());
        p
    }

    /// Follow the project after it was analyzed again: new ports, another board, another
    /// top entity or .ucf.
    pub(crate) fn sync_planner(&mut self) {
        let Some(top) = self.top_entity().cloned() else {
            if !self.planner.as_ref().is_some_and(|p| p.dirty) {
                self.planner = None;
            }
            return;
        };
        let opts = self.check_options();
        let device = self.project.device.clone();
        let constraints = self.project.constraints.clone();
        match &mut self.planner {
            Some(p)
                if p.plan.top.eq_ignore_ascii_case(&top.name)
                    && (p.dirty
                        || p.source == constraints
                        || p.source.is_none() && constraints.is_none()) =>
            {
                p.plan.resync(&top);
                if p.plan.device != device {
                    p.plan.set_device(&device);
                }
                p.selected = p.selected.filter(|&s| s < p.plan.rows.len());
                p.refresh(&top, opts);
            }
            Some(_) => self.planner = Some(self.new_planner(&top)),
            None if self.tab == Tab::Planner => self.planner = Some(self.new_planner(&top)),
            None => {}
        }
    }

    /// Write the plan to its .ucf (asking where when `ask` or when it has none yet) and use
    /// that file in the project. Returns whether it was written.
    pub(crate) fn save_ucf(&mut self, ask: bool) -> bool {
        let Some(p) = &mut self.planner else { return false };
        let path = match (&p.source, ask) {
            (Some(s), false) => {
                let has_comments = std::fs::read_to_string(s).is_ok_and(|t| t.contains('#'));
                if has_comments && !p.comments_ok {
                    p.confirm_overwrite = true;
                    return false;
                }
                Some(s.clone())
            }
            _ => {
                let dir = p.source.as_ref().and_then(|s| s.parent()).unwrap_or(&self.project.root);
                let name = p
                    .source
                    .as_ref()
                    .and_then(|s| s.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| format!("{}.ucf", p.plan.top));
                rfd::FileDialog::new()
                    .set_directory(dir)
                    .set_file_name(name)
                    .add_filter("UCF constraints", &["ucf"])
                    .save_file()
            }
        };
        let Some(path) = path else { return false };
        match std::fs::write(&path, p.plan.to_ucf()) {
            Ok(()) => {
                if p.source.as_ref() != Some(&path) {
                    p.comments_ok = false;
                }
                p.source = Some(path.clone());
                p.dirty = false;
                p.note = None;
                self.notice = Some(format!("Saved {}", path.display()));
                if self.project.constraints.as_ref() != Some(&path) {
                    self.project.constraints = Some(path);
                    self.changed();
                }
                true
            }
            Err(e) => {
                self.notice = Some(format!("Could not save {}: {e}", path.display()));
                false
            }
        }
    }

    fn overwrite_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.planner else { return };
        if !p.confirm_overwrite {
            return;
        }
        let name = p.source.as_deref().map(|s| display_rel(&self.project.root, s)).unwrap_or_default();
        let mut answer = None;
        egui::Window::new("Overwrite the .ucf?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "{name} has comments. The planner writes the file from the table, so they will be lost."
                ));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Overwrite").clicked() {
                        answer = Some(1);
                    }
                    if ui.button("Save as…").clicked() {
                        answer = Some(2);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(0);
                    }
                });
            });
        let Some(a) = answer else { return };
        if let Some(p) = &mut self.planner {
            p.confirm_overwrite = false;
            p.comments_ok = a == 1;
        }
        match a {
            1 => {
                self.save_ucf(false);
            }
            2 => {
                self.save_ucf(true);
            }
            _ => {}
        }
    }

    pub(crate) fn planner_ui(&mut self, ctx: &egui::Context) {
        let Some(top) = self.top_entity().cloned() else {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(
                            "Add your HDL sources and pick a top entity on the Project tab; \
                             the planner lists its ports here.",
                        )
                        .italics(),
                    );
                    if ui.button("Go to Project").clicked() {
                        self.tab = Tab::Project;
                    }
                });
            });
            return;
        };
        if self.planner.is_none() {
            self.planner = Some(self.new_planner(&top));
        }
        let opts = self.check_options();
        let mut edited = false;

        egui::TopBottomPanel::top("planner_toolbar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let can_reload = self.project.constraints.as_ref().is_some_and(|c| c.exists());
                let Some(p) = &mut self.planner else { return };
                if ui
                    .button("Auto-assign by name")
                    .on_hover_text("Give unassigned ports the board resource their name suggests (led, sw, btn, clk, seg, an, ...)")
                    .clicked()
                {
                    let n = p.plan.auto_assign();
                    p.note = Some(format!("{n} pin{} matched by port name.", if n == 1 { "" } else { "s" }));
                    edited |= n > 0;
                }
                if ui
                    .add_enabled(can_reload, egui::Button::new("Reload from .ucf"))
                    .on_hover_text("Throw away the table and read the project's .ucf again")
                    .clicked()
                {
                    self.planner = None;
                    self.planner = Some(self.new_planner(&top));
                    return;
                }
                if ui.button("Clear").on_hover_text("Remove every pin and setting").clicked() {
                    p.plan.clear();
                    p.note = None;
                    edited = true;
                }
                ui.separator();
                let save_tip = "Write the table as a .ucf and use it in the project. Comments in an existing file are not kept.";
                if ui.button(RichText::new("Save .ucf").strong()).on_hover_text(save_tip).clicked() {
                    self.save_ucf(false);
                }
                if ui.button("Save .ucf as…").clicked() {
                    self.save_ucf(true);
                }
            });
            if let Some(p) = &self.planner {
                ui.horizontal(|ui| {
                    let file = match &p.source {
                        Some(s) => format!("Editing {}", display_rel(&self.project.root, s)),
                        None => "New .ucf, not saved yet".into(),
                    };
                    ui.weak(file);
                    if p.dirty {
                        ui.label(RichText::new("(unsaved changes)").color(YELLOW));
                    }
                    if let Some(n) = &p.note {
                        ui.weak(format!("· {n}"));
                    }
                });
            }
            ui.add_space(2.0);
        });

        egui::TopBottomPanel::bottom("planner_status").show(ctx, |ui| {
            let Some(p) = &self.planner else { return };
            ui.add_space(2.0);
            let errors = p.problems.iter().filter(|(_, d)| d.severity == Severity::Error).count();
            let warnings = p.problems.iter().filter(|(_, d)| d.severity == Severity::Warning).count();
            ui.horizontal_wrapped(|ui| {
                let (n, total) = (p.plan.assigned(), p.plan.rows.len());
                let color = if n == total { GREEN } else { YELLOW };
                ui.label(RichText::new(format!("{n}/{total} I/Os assigned")).color(color).strong());
                ui.weak(format!(
                    "· Top: {} · Device {}-{} · Board: {}",
                    p.plan.top, p.plan.device.part, p.plan.device.package, board::BOARD_NAME
                ));
                if errors > 0 {
                    ui.label(RichText::new(format!("· {errors} error{}", if errors == 1 { "" } else { "s" })).color(RED));
                }
                if warnings > 0 {
                    ui.label(
                        RichText::new(format!("· {warnings} warning{}", if warnings == 1 { "" } else { "s" }))
                            .color(YELLOW),
                    );
                }
            });
            if !p.plan.unexpanded.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "The width of {} is unknown (a type from a package), so they are not in the table; add their pins to the .ucf by hand.",
                        p.plan.unexpanded.join(", ")
                    ))
                    .color(YELLOW),
                );
            }
            if !p.problems.is_empty() {
                egui::ScrollArea::vertical().id_salt("planner_problems").max_height(90.0).show(ui, |ui| {
                    for (_, d) in &p.problems {
                        let color = if d.severity == Severity::Error { RED } else { YELLOW };
                        ui.label(RichText::new(format!("{}: {}", d.severity, d.message)).color(color));
                    }
                });
            }
            if let Some(n) = &self.notice {
                ui.weak(n);
            }
            ui.add_space(2.0);
        });

        egui::SidePanel::right("board_resources").resizable(true).default_width(250.0).show(ctx, |ui| {
            let Some(p) = &mut self.planner else { return };
            ui.add_space(4.0);
            ui.strong("Board resources");
            ui.weak(match p.selected {
                Some(i) => format!("Click to place {}", p.plan.rows[i].net()),
                None => "Select a row, then click a resource".into(),
            });
            ui.add_space(4.0);
            let selected_loc = p.selected.map(|i| p.plan.rows[i].loc.clone()).unwrap_or_default();
            let mut pick = None;
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for group in board::GROUPS {
                    let open = !group.starts_with("Pmod");
                    egui::CollapsingHeader::new(*group).default_open(open).show(ui, |ui| {
                        for r in board::NEXYS2.iter().filter(|r| r.group == *group) {
                            let loc = r.loc(&p.plan.device);
                            let owner = p.plan.owner_of_loc(loc, None);
                            let mut text =
                                RichText::new(format!("{:<12} {:<4} {}", r.name, loc, r.label)).monospace();
                            if owner.is_some() {
                                text = text.strikethrough().weak();
                            }
                            let is_sel = !selected_loc.is_empty() && selected_loc.eq_ignore_ascii_case(loc);
                            let mut resp = ui.selectable_label(is_sel, text);
                            if let Some(o) = owner {
                                resp = resp.on_hover_text(format!("Used by {}", p.plan.rows[o].net()));
                            }
                            if resp.clicked() {
                                pick = Some(loc);
                            }
                        }
                    });
                }
            });
            if let (Some(loc), Some(i)) = (pick, p.selected) {
                assign(&mut p.plan, i, loc);
                // Next row, so a bus can be placed with a run of clicks.
                p.selected = Some((i + 1).min(p.plan.rows.len() - 1));
                edited = true;
            }
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            let Some(p) = &mut self.planner else { return };
            if p.plan.rows.is_empty() {
                ui.label(RichText::new(format!("`{}` has no ports.", p.plan.top)).italics());
                return;
            }
            egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                egui::Grid::new("pin_table").striped(true).spacing([10.0, 4.0]).show(ui, |ui| {
                    for h in [
                        "I/O Name",
                        "Direction",
                        "Board Resource",
                        "Site",
                        "I/O Std.",
                        "Drive",
                        "Slew",
                        "Pull",
                        "Clock period (ns)",
                    ] {
                        ui.strong(h);
                    }
                    ui.end_row();
                    for i in 0..p.plan.rows.len() {
                        edited |= table_row(ui, p, i);
                        ui.end_row();
                    }
                });
            });
        });

        if let Some(p) = &mut self.planner {
            if edited {
                p.dirty = true;
                p.refresh(&top, opts);
            }
        }
        self.overwrite_dialog(ctx);
    }
}

/// Put row `i` on `loc`, taking the pin away from any other row that had it.
fn assign(plan: &mut PinPlan, i: usize, loc: &str) {
    while let Some(o) = plan.owner_of_loc(loc, Some(i)) {
        plan.rows[o].loc.clear();
    }
    plan.rows[i].loc = loc.to_string();
    if board::at_loc(&plan.device, loc).next().is_some_and(|r| r.name == "clk")
        && plan.rows[i].period_ns.is_empty()
    {
        plan.rows[i].period_ns = "20".into();
    }
}

/// One table row. Returns whether anything changed.
fn table_row(ui: &mut egui::Ui, p: &mut Planner, i: usize) -> bool {
    let mut changed = false;
    let severity = p.row_severity(i);
    let row = &p.plan.rows[i];
    let mut name = RichText::new(row.net()).monospace();
    name = match severity {
        Some(Severity::Error) => name.color(RED),
        Some(Severity::Warning) => name.color(YELLOW),
        _ => name,
    };
    let mut resp = ui.selectable_label(p.selected == Some(i), name);
    let row_problems: Vec<String> =
        p.problems.iter().filter(|(r, _)| *r == Some(i)).map(|(_, d)| d.message.clone()).collect();
    if !row_problems.is_empty() {
        resp = resp.on_hover_text(row_problems.join("\n"));
    }
    if resp.clicked() {
        p.selected = Some(i);
    }
    ui.label(dir_label(row.dir));

    // Board resource.
    let device = p.plan.device.clone();
    let current = p.plan.resource_of(row);
    let label = match (current, row.loc.is_empty()) {
        (Some(r), _) => format!("{} ({})", r.name, r.loc(&device)),
        (None, true) => "—".into(),
        (None, false) => "other pin".into(),
    };
    let mut pick: Option<Option<&str>> = None;
    egui::ComboBox::from_id_salt(("res", i)).selected_text(label).width(150.0).height(420.0).show_ui(
        ui,
        |ui| {
            if ui.selectable_label(row.loc.is_empty(), "—  (none)").clicked() {
                pick = Some(None);
            }
            for group in board::GROUPS {
                ui.label(RichText::new(*group).strong().small());
                for r in board::NEXYS2.iter().filter(|r| r.group == *group) {
                    let loc = r.loc(&device);
                    let owner = p.plan.owner_of_loc(loc, Some(i));
                    let unsuitable = r.kind == ResourceKind::Input && row.dir != PortDir::In;
                    let mut text = RichText::new(format!("{} ({loc})  {}", r.name, r.label));
                    if owner.is_some() {
                        text = text.strikethrough().weak();
                    } else if unsuitable {
                        text = text.weak();
                    }
                    let mut resp = ui.selectable_label(current.is_some_and(|c| c.name == r.name), text);
                    if let Some(o) = owner {
                        resp = resp.on_hover_text(format!(
                            "Used by {}; choosing it moves it here",
                            p.plan.rows[o].net()
                        ));
                    } else if unsuitable {
                        resp = resp.on_hover_text("An input of the board: an output cannot drive it");
                    }
                    if resp.clicked() {
                        pick = Some(Some(loc));
                    }
                }
            }
        },
    );
    match pick {
        Some(Some(loc)) => {
            assign(&mut p.plan, i, loc);
            changed = true;
        }
        Some(None) => {
            p.plan.rows[i].loc.clear();
            changed = true;
        }
        None => {}
    }

    let row = &mut p.plan.rows[i];
    let site = ui.add(egui::TextEdit::singleline(&mut row.loc).desired_width(44.0).hint_text("—"));
    if site.changed() {
        row.loc = row.loc.trim().to_ascii_uppercase();
        changed = true;
    }

    changed |= choice(ui, ("std", i), &mut row.iostandard, pinplan::IOSTANDARDS, 90.0);
    changed |= choice(ui, ("drive", i), &mut row.drive, pinplan::DRIVES, 60.0);
    changed |= choice(ui, ("slew", i), &mut row.slew, pinplan::SLEWS, 70.0);
    let pull_text = |p: Pull| if p == Pull::None { "none" } else { p.keyword() };
    egui::ComboBox::from_id_salt(("pull", i)).selected_text(pull_text(row.pull)).width(80.0).show_ui(
        ui,
        |ui| {
            for v in Pull::ALL {
                changed |= ui.selectable_value(&mut row.pull, v, pull_text(v)).changed();
            }
        },
    );
    changed |= ui
        .add(egui::TextEdit::singleline(&mut row.period_ns).desired_width(60.0).hint_text("—"))
        .on_hover_text("For clock inputs: the period in ns (20 for the 50 MHz oscillator)")
        .changed();
    changed
}

/// A combo box over `options` ("" shown as "default"), keeping a value that is not in the
/// list (e.g. read from a hand-written .ucf).
fn choice(ui: &mut egui::Ui, id: (&str, usize), value: &mut String, options: &[&str], width: f32) -> bool {
    let mut changed = false;
    egui::ComboBox::from_id_salt(id).selected_text(or_default(value)).width(width).show_ui(ui, |ui| {
        if !options.contains(&value.as_str()) {
            let _ = ui.selectable_label(true, value.as_str());
        }
        for o in options {
            if ui.selectable_label(value == o, or_default(o)).clicked() {
                *value = o.to_string();
                changed = true;
            }
        }
    });
    changed
}
