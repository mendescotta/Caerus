// SPDX-License-Identifier: GPL-3.0-or-later
//! The card with the overall progress, and one row per package below it.
use super::progress::{
    final_chip_state, initial_status, phase_chip_state_for_rows, phase_for_stage, phase_plan,
    requested_names, status_after, ChipState, ResultState,
};
use crate::ui::widgets::{set_pill, status_pill, PillKind};
use caerus_core::event::{Event, Restart};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

/// What is happening, how far along it is, in which phase, and for which
/// packages.
pub(super) struct Overview {
    pub(super) card: gtk::Box,
    pub(super) package_list: gtk::ScrolledWindow,
    pub(super) restarts: RefCell<Vec<Restart>>,
    status: gtk::Label,
    percent: gtk::Label,
    phase: gtk::Label,
    bar: gtk::ProgressBar,
    chips: Vec<gtk::Label>,
    rows_box: gtk::ListBox,
    rows: RefCell<BTreeMap<String, PackageRow>>,
    /// The packages the running command works on.
    active: RefCell<HashSet<String>>,
    plan: Vec<&'static str>,
    phase_index: Cell<usize>,
    /// The transaction's own percentage, from tools that report one.
    reported: Cell<Option<u8>>,
    /// A dependency package can be discovered mid-run (`Event::Package` for
    /// a name outside the original request), growing the total after some
    /// requested packages already finished. The bar must not visibly move
    /// backward, so the shown fraction only ever increases.
    max_fraction: Cell<f64>,
}

impl Overview {
    pub(super) fn new(commands: &[String], may_need_authorization: bool) -> Rc<Self> {
        let plan = phase_plan(commands);
        let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        card.add_css_class("card");
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let status = wrapped_label(initial_status(may_need_authorization), "heading");
        status.set_hexpand(true);
        let percent = gtk::Label::new(None);
        percent.add_css_class("title-2");
        top.append(&status);
        top.append(&percent);
        card.append(&top);
        let phase = wrapped_label("Preparing transaction", "dim-label");
        card.append(&phase);
        let bar = gtk::ProgressBar::new();
        card.append(&bar);
        let chips_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let chips = (1..)
            .zip(&plan)
            .map(|(number, name)| {
                let chip = gtk::Label::new(Some(&format!("{number} · {name}")));
                chip.add_css_class("phase-chip");
                chips_box.append(&chip);
                chip
            })
            .collect();
        card.append(&chips_box);

        let rows_box = gtk::ListBox::new();
        rows_box.set_selection_mode(gtk::SelectionMode::None);
        let mut rows = BTreeMap::new();
        for name in requested_names(commands) {
            let row = PackageRow::new(&name);
            rows_box.append(&row.widget);
            rows.insert(name, row);
        }
        let package_list = gtk::ScrolledWindow::new();
        package_list.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        package_list.set_widget_name("transaction-packages");
        package_list.set_max_content_height(144);
        package_list.set_propagate_natural_height(true);
        package_list.set_visible(!rows.is_empty());
        package_list.set_child(Some(&rows_box));
        Rc::new(Self {
            card,
            package_list,
            restarts: RefCell::default(),
            status,
            percent,
            phase,
            bar,
            chips,
            rows_box,
            rows: RefCell::new(rows),
            active: RefCell::default(),
            plan,
            phase_index: Cell::new(0),
            reported: Cell::new(None),
            max_fraction: Cell::new(0.0),
        })
    }

    /// Package rows give a real fraction; until then show activity.
    pub(super) fn pulse_while(self: &Rc<Self>, busy: &Rc<Cell<bool>>) {
        let overview = self.clone();
        let busy = busy.clone();
        glib::source::timeout_add_local(std::time::Duration::from_millis(100), move || {
            if !busy.get() {
                return glib::ControlFlow::Break;
            }
            if overview.rows.borrow().is_empty() {
                overview.bar.pulse();
            }
            glib::ControlFlow::Continue
        });
    }

    pub(super) fn apply(&self, event: Event) {
        debug_assert!(Event::parse(&event.encode()).is_some());
        if let Some(text) = status_after(&self.status.text(), &event) {
            self.status.set_text(text);
        }
        match event {
            Event::Command { verb, names } => {
                let rows = self.rows.borrow();
                *self.active.borrow_mut() = names
                    .into_iter()
                    .filter(|name| rows.contains_key(name))
                    .collect();
                self.phase.set_text(match verb.as_str() {
                    "SYNC" => "Refreshing repositories",
                    "INSTALL" | "UPDATE" | "UPGRADE" => "Resolving package changes",
                    "REMOVE" | "PURGE" => "Removing packages",
                    _ => "Running package operation",
                });
            }
            Event::Phase(stage) => {
                self.phase.set_text(&stage);
                self.phase
                    .update_property(&[gtk::accessible::Property::Description(&stage)]);
                self.reach_phase(phase_for_stage(&stage, &self.plan));
            }
            Event::Package {
                name,
                version,
                stage,
            } => self.show_package(name, &version, &stage),
            Event::Restart(item) => self.restarts.borrow_mut().push(item),
            Event::Progress(percent) => self.reported.set(Some(percent)),
            Event::Finished(success) => {
                let mut rows = self.rows.borrow_mut();
                for name in self.active.borrow().iter() {
                    if let Some(row) = rows.get_mut(name) {
                        row.settle(name, success);
                    }
                }
            }
        }
        self.refresh();
    }

    fn show_package(&self, name: String, version: &str, stage: &str) {
        let stage_phase = phase_for_stage(stage, &self.plan);
        {
            let mut rows = self.rows.borrow_mut();
            let row = rows.entry(name.clone()).or_insert_with(|| {
                let row = PackageRow::new(&name);
                self.rows_box.append(&row.widget);
                self.package_list.set_visible(true);
                row
            });
            row.state = if stage == "Completed" {
                ResultState::Completed
            } else {
                ResultState::Working
            };
            row.phase = stage_phase;
            row.show(&name, version, stage);
        }
        self.active.borrow_mut().insert(name);
        self.phase.set_text(stage);
        self.reach_phase(stage_phase);
    }

    fn reach_phase(&self, index: usize) {
        self.phase_index.set(index.max(self.phase_index.get()));
    }

    fn refresh(&self) {
        let rows = self.rows.borrow();
        let done = rows
            .values()
            .filter(|row| row.state == ResultState::Completed)
            .count();
        // A tool that reports its own progress (Flatpak) moves the bar
        // while its few rows are still working.
        let reported = self
            .reported
            .get()
            .map(|percent| f64::from(percent) / 100.0);
        if !rows.is_empty() || reported.is_some() {
            let fraction = (done as f64 / rows.len().max(1) as f64)
                .max(reported.unwrap_or(0.0))
                .max(self.max_fraction.get());
            self.max_fraction.set(fraction);
            self.bar.set_fraction(fraction);
            self.percent
                .set_text(&format!("{}%", (fraction * 100.0).round()));
        }
        for (i, chip) in self.chips.iter().enumerate() {
            let states = rows.values().map(|row| (row.state, row.phase));
            set_phase_chip(
                chip,
                phase_chip_state_for_rows(i, self.phase_index.get(), states),
            );
        }
    }

    /// Shows the final result and returns one line per package for the
    /// history.
    pub(super) fn finish(&self, success: bool, auth_failed: bool) -> String {
        let mut results = String::new();
        for (name, row) in self.rows.borrow_mut().iter_mut() {
            row.settle(name, success);
            results.push_str(&format!("\n{name} · {}", row.state.label()));
        }
        self.refresh();
        if success {
            self.bar.set_fraction(1.0);
            self.percent.set_text("100%");
        }
        for (i, chip) in self.chips.iter().enumerate() {
            set_phase_chip(chip, final_chip_state(i, self.phase_index.get(), success));
        }
        self.phase.set_text(if success {
            "Completed"
        } else {
            "Stopped — review the results and the output"
        });
        let message = if success {
            "Finished successfully."
        } else if auth_failed {
            "Authorization failed. Check that a polkit authentication agent is running."
        } else {
            "Failed or partially completed. Reload package state before trying again."
        };
        self.status.set_text(message);
        self.status
            .update_property(&[gtk::accessible::Property::Description(message)]);
        results
    }
}

fn wrapped_label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.add_css_class(class);
    label
}

/// One package line: its name and version, and a status pill.
struct PackageRow {
    widget: gtk::Box,
    name: gtk::Label,
    pill: gtk::Label,
    state: ResultState,
    /// Index into the overall phase plan of the last stage reported for this
    /// package, so a chip reflects every row currently in it rather than only
    /// the furthest phase any row has reached.
    phase: usize,
}

impl PackageRow {
    fn new(name: &str) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let label = gtk::Label::new(Some(name));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_wrap(true);
        let (text, kind) = ResultState::Pending.pill();
        let pill = status_pill(text, kind);
        widget.append(&label);
        widget.append(&pill);
        Self {
            widget,
            name: label,
            pill,
            state: ResultState::Pending,
            phase: 0,
        }
    }

    /// A stage reported while the command runs.
    fn show(&self, name: &str, version: &str, stage: &str) {
        self.name.set_text(&format!("{name} {version}"));
        let kind = if self.state == ResultState::Completed {
            PillKind::Done
        } else {
            PillKind::Accent
        };
        set_pill(&self.pill, stage, kind);
        self.name
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "{name}, {stage}"
            ))]);
    }

    /// The settled result once the command is over.
    fn settle(&mut self, name: &str, success: bool) {
        self.state = self.state.finish(success);
        let (text, kind) = self.state.pill();
        set_pill(&self.pill, text, kind);
        self.name
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "{name}, {}",
                self.state.label()
            ))]);
    }
}

fn set_phase_chip(chip: &gtk::Label, state: ChipState) {
    for class in ["active", "done", "err"] {
        chip.remove_css_class(class);
    }
    match state {
        ChipState::Idle => {}
        ChipState::Active => chip.add_css_class("active"),
        ChipState::Done => chip.add_css_class("done"),
        ChipState::Failed => chip.add_css_class("err"),
    }
}
