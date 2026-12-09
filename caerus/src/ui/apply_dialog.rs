use crate::backend::progress::{self, Event};
use crate::backend::session::Session;
use crate::backend::transaction::DisconnectReason;
#[cfg(test)]
use crate::backend::transaction::Transaction;
use crate::ui::dialog_util::modal_window;
use crate::ui::widgets::{set_pill, status_pill, PillKind};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

thread_local! { static AUTO_CLOSE_ON_SUCCESS: Cell<bool> = const { Cell::new(false) }; }
/// Output past the log cap keeps its newest `TAIL_LINES` lines (cut to
/// `TAIL_LINE_CHARS`), which fit in the `TAIL_RESERVE` bytes set aside.
const TAIL_LINES: usize = 32;
const TAIL_LINE_CHARS: usize = 400;
const TAIL_RESERVE: usize = TAIL_LINES * (TAIL_LINE_CHARS + 1) + 64;

pub fn set_auto_close_on_success(enabled: bool) {
    AUTO_CLOSE_ON_SUCCESS.set(enabled);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ResultState {
    Pending,
    Working,
    Completed,
    Interrupted,
    NotProcessed,
}
impl ResultState {
    fn finish(self, success: bool) -> Self {
        match self {
            Self::Working | Self::Pending if success => Self::Completed,
            Self::Working => Self::Interrupted,
            Self::Pending => Self::NotProcessed,
            other => other,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Working => "Working",
            Self::Completed => "Completed",
            Self::Interrupted => "Failed or interrupted — inspect log",
            Self::NotProcessed => "Not processed",
        }
    }
}
impl ResultState {
    fn pill(self) -> (&'static str, PillKind) {
        match self {
            Self::Pending => ("Pending", PillKind::Neutral),
            Self::Working => ("Working", PillKind::Accent),
            Self::Completed => ("Completed", PillKind::Done),
            Self::Interrupted => ("Failed", PillKind::Failed),
            Self::NotProcessed => ("Not processed", PillKind::Warn),
        }
    }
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
    phase: Cell<usize>,
}

impl PackageRow {
    fn new(name: &str) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        widget.add_css_class("urow");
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
            phase: Cell::new(0),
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
    fn show_final(&self, name: &str) {
        let (text, kind) = self.state.pill();
        set_pill(&self.pill, text, kind);
        self.name
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "{name}, {}",
                self.state.label()
            ))]);
    }
}

/// The phases shown as chips in the overall card, in order.
fn phase_plan(commands: &[String]) -> Vec<&'static str> {
    let verbs: Vec<&str> = commands
        .iter()
        .map(|c| c.split_once(' ').map_or(c.as_str(), |(verb, _)| verb))
        .collect();
    let installs = |v: &&str| {
        matches!(
            *v,
            "INSTALL"
                | "INSTALL_FORCE"
                | "UPDATE"
                | "UPGRADE"
                | "REINSTALL"
                | "FLATPAK_INSTALL"
                | "FLATPAK_UPDATE"
        )
    };
    if verbs.iter().any(installs) {
        vec!["Download", "Install"]
    } else if !verbs.is_empty()
        && verbs.iter().all(|v| {
            matches!(
                *v,
                "REMOVE" | "REMOVE_FORCE" | "PURGE" | "PURGE_FORCE" | "FLATPAK_REMOVE"
            )
        })
    {
        vec!["Remove"]
    } else if !verbs.is_empty() && verbs.iter().all(|v| *v == "SYNC") {
        vec!["Refresh"]
    } else if !verbs.is_empty() && verbs.iter().all(|v| *v == "DOWNLOAD") {
        vec!["Download"]
    } else {
        vec!["Run"]
    }
}

/// Which chip a reported stage belongs to.
fn phase_for_stage(stage: &str, plan: &[&str]) -> usize {
    let wanted = match stage {
        "Downloading" | "Verifying" | "Checking" => "Download",
        "Removing" | "Purging" => "Remove",
        _ => "Install",
    };
    plan.iter()
        .position(|p| *p == wanted)
        .unwrap_or(plan.len().saturating_sub(1))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChipState {
    Idle,
    Active,
    Done,
    Failed,
}

fn phase_chip_state(index: usize, current: usize) -> ChipState {
    match index.cmp(&current) {
        std::cmp::Ordering::Less => ChipState::Done,
        std::cmp::Ordering::Equal => ChipState::Active,
        std::cmp::Ordering::Greater => ChipState::Idle,
    }
}

/// Mid-run chip state, derived from every row's own (state, phase) instead
/// of a single ratchet: a phase beyond anything reported yet is Idle, a
/// phase some row is currently working in is Active even if other rows are
/// further along, and a reached phase with nothing currently in it is Done.
fn phase_chip_state_for_rows(
    index: usize,
    furthest: usize,
    mut rows: impl Iterator<Item = (ResultState, usize)>,
) -> ChipState {
    if index > furthest {
        return ChipState::Idle;
    }
    let active_here = rows.any(|(state, phase)| state == ResultState::Working && phase == index);
    if active_here {
        ChipState::Active
    } else {
        ChipState::Done
    }
}

/// After the command ends: success completes every phase, a failure marks the
/// phase it stopped in.
fn final_chip_state(index: usize, current: usize, success: bool) -> ChipState {
    if success {
        ChipState::Done
    } else {
        match phase_chip_state(index, current) {
            ChipState::Active => ChipState::Failed,
            other => other,
        }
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

fn requested_names(commands: &[String]) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for command in commands {
        let command = command
            .split_once(" @EXPECT ")
            .map_or(command.as_str(), |(cmd, _)| cmd);
        let (verb, rest) = command.split_once(' ').unwrap_or((command, ""));
        // Forced variants target the same packages as their plain verbs.
        let verb = verb.strip_suffix("_FORCE").unwrap_or(verb);
        if [
            "INSTALL",
            "UPDATE",
            "REMOVE",
            "PURGE",
            "HOLD",
            "UNHOLD",
            "REINSTALL",
            "DOWNLOAD",
            "RECONFIGURE",
        ]
        .contains(&verb)
        {
            names.extend(rest.split_whitespace().map(str::to_owned));
        } else if let Some(app) = flatpak_requested_app(verb, rest) {
            names.insert(app);
        }
    }
    names.into_iter().collect()
}

#[derive(Default)]
struct ProgressSource {
    structured: bool,
}

impl ProgressSource {
    fn event(&mut self, line: &str) -> Option<Event> {
        if line.starts_with("READY ") {
            self.structured |= line
                .split_ascii_whitespace()
                .any(|token| token == "progress=1");
        }
        if let Some(event) = Event::parse(line) {
            // Earlier helpers emit Command before any package logs, even
            // when READY did not advertise structured progress.
            self.structured = true;
            return Some(event);
        }
        if self.structured {
            return None;
        }
        if line == "OK" {
            return Some(Event::Finished(true));
        }
        progress::observe(line.strip_prefix("LOG ")?)
    }
}

/// The application a Flatpak transaction line acts on, named the way its
/// progress events name it (`flatpak_progress::ref_id`). Parsed with the
/// shared command protocol, so `FLATPAK_INSTALL <remote> <ref>`'s remote
/// never becomes a package row and a branch-qualified ref
/// (`org.example.App//stable`) doesn't get a row of its own beside the one
/// its progress events report against. Remote management has no rows.
#[cfg(feature = "flatpak")]
fn flatpak_requested_app(verb: &str, rest: &str) -> Option<String> {
    use crate::backend::flatpak_args::{parse, Command};
    let app_ref = match parse(verb, rest)?.ok()? {
        Command::Install { app_ref, .. }
        | Command::Update { app_ref }
        | Command::Remove { app_ref } => app_ref,
        Command::RemoteAdd { .. } | Command::RemoteRemove { .. } => return None,
    };
    let id = crate::backend::flatpak_progress::ref_id(app_ref);
    (!id.is_empty()).then(|| id.to_string())
}

/// Without the Flatpak backend no `FLATPAK_*` line is ever submitted.
#[cfg(not(feature = "flatpak"))]
fn flatpak_requested_app(_verb: &str, _rest: &str) -> Option<String> {
    None
}

const WAITING_FOR_AUTHORIZATION: &str = "Waiting for authorization…";
const STARTING: &str = "Starting…";
const APPLYING: &str = "Applying changes…";

fn initial_status(may_need_authorization: bool) -> &'static str {
    if may_need_authorization {
        WAITING_FOR_AUTHORIZATION
    } else {
        STARTING
    }
}

/// The headline once `event` arrives while the dialog shows `current`.
/// Only the native helper sends `Command`; Flatpak reports `Package` and
/// `Phase` alone, so either of those also ends the wait.
fn status_after(current: &str, event: &Event) -> Option<&'static str> {
    match event {
        Event::Command { .. } => Some(APPLYING),
        Event::Phase(_) | Event::Package { .. } | Event::Progress(_)
            if current == WAITING_FOR_AUTHORIZATION || current == STARTING =>
        {
            Some(APPLYING)
        }
        _ => None,
    }
}

fn run_inner(
    parent: Option<&gtk::Window>,
    session: &Rc<dyn Session>,
    commands: &[String],
    title: &str,
    changes: Option<String>,
    done_cb: impl Fn(bool) + 'static,
    done_after_close: bool,
) {
    let (dlg, outer) = modal_window(title, parent, true, (620, -1), 12);
    // Overall card: what is happening, how far along, and which phase.
    let plan = phase_plan(commands);
    let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
    card.add_css_class("overall-card");
    card.add_css_class("card");
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let status = gtk::Label::new(Some(initial_status(session.may_need_authorization())));
    status.set_xalign(0.0);
    status.set_hexpand(true);
    status.set_wrap(true);
    status.add_css_class("heading");
    status.add_css_class("overall-title");
    let pct = gtk::Label::new(None);
    pct.add_css_class("overall-pct");
    top.append(&status);
    top.append(&pct);
    card.append(&top);
    let phase = gtk::Label::new(Some("Preparing transaction"));
    phase.set_xalign(0.0);
    phase.set_wrap(true);
    phase.add_css_class("dim-label");
    phase.add_css_class("overall-meta");
    card.append(&phase);
    let progress = gtk::ProgressBar::new();
    progress.add_css_class("overall-bar");
    card.append(&progress);
    let chips_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let chips: Vec<gtk::Label> = plan
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let chip = gtk::Label::new(Some(&format!("{} · {name}", i + 1)));
            chip.add_css_class("phase-chip");
            chips_box.append(&chip);
            chip
        })
        .collect();
    card.append(&chips_box);
    outer.append(&card);
    let phase_index = Rc::new(Cell::new(0usize));
    let rows_box = gtk::ListBox::new();
    rows_box.set_selection_mode(gtk::SelectionMode::None);
    let rows: Rc<RefCell<BTreeMap<String, PackageRow>>> = Rc::new(RefCell::new(BTreeMap::new()));
    for name in requested_names(commands) {
        let row = PackageRow::new(&name);
        rows_box.append(&row.widget);
        rows.borrow_mut().insert(name, row);
    }
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_widget_name("transaction-packages");
    scroll.set_max_content_height(144);
    scroll.set_propagate_natural_height(true);
    scroll.set_visible(!rows.borrow().is_empty());
    scroll.set_child(Some(&rows_box));
    outer.append(&scroll);
    // The raw output is behind a toggle; the card is the default view.
    let log_scroll = gtk::ScrolledWindow::new();
    log_scroll.set_widget_name("transaction-log");
    log_scroll.set_min_content_height(180);
    log_scroll.set_vexpand(true);
    log_scroll.set_visible(false);
    let text = gtk::TextView::new();
    text.set_editable(false);
    text.set_cursor_visible(false);
    // Never focus the read-only console: ibus can dereference an unrooted native surface.
    text.set_focusable(false);
    text.set_monospace(true);
    text.set_wrap_mode(gtk::WrapMode::WordChar);
    log_scroll.set_child(Some(&text));
    outer.append(&log_scroll);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let toggle_output = gtk::ToggleButton::with_label("Show output");
    toggle_output.set_halign(gtk::Align::Start);
    toggle_output.set_hexpand(true);
    {
        let log_scroll = log_scroll.clone();
        toggle_output.connect_toggled(move |button| {
            log_scroll.set_visible(button.is_active());
            button.set_label(if button.is_active() {
                "Hide output"
            } else {
                "Show output"
            });
        });
    }
    let copy = gtk::Button::with_label("Copy log");
    let close = gtk::Button::with_label("Close");
    close.set_sensitive(false);
    actions.append(&toggle_output);
    actions.append(&copy);
    actions.append(&close);
    outer.append(&actions);
    let log_text = Rc::new(RefCell::new(String::new()));
    // Once `log_text` is full, the newest lines are still kept (see TAIL_*).
    let tail: Rc<RefCell<std::collections::VecDeque<String>>> = Rc::default();
    let omitted = Rc::new(Cell::new(0usize));
    let text_for_tail = text.clone();
    {
        let log = log_text.clone();
        copy.connect_clicked(move |b| b.clipboard().set_text(&log.borrow()));
    }
    // The transaction's own percentage, from tools that report one.
    let reported: Rc<Cell<Option<u8>>> = Rc::default();
    let busy = Rc::new(Cell::new(true));
    {
        let busy = busy.clone();
        let progress = progress.clone();
        let rows = rows.clone();
        glib::source::timeout_add_local(std::time::Duration::from_millis(100), move || {
            if !busy.get() {
                return glib::ControlFlow::Break;
            }
            // Package rows give a real fraction; until then show activity.
            if rows.borrow().is_empty() {
                progress.pulse();
            }
            glib::ControlFlow::Continue
        });
    }
    let refresh_overall: Rc<dyn Fn()> = {
        let rows = rows.clone();
        let progress = progress.clone();
        let pct = pct.clone();
        let chips = chips.clone();
        let phase_index = phase_index.clone();
        // A dependency package can be discovered mid-run (Event::Package for
        // a name outside the original request), growing `total` after some
        // requested packages already finished. The progress bar must not
        // visibly move backward, so the shown fraction only ever increases.
        let max_fraction = Rc::new(Cell::new(0.0f64));
        let reported = reported.clone();
        Rc::new(move || {
            let rows_ref = rows.borrow();
            let total = rows_ref.len();
            let done = rows_ref
                .values()
                .filter(|row| row.state == ResultState::Completed)
                .count();
            // A tool that reports its own progress (Flatpak) moves the bar
            // while its few rows are still working.
            let reported = reported.get().map(|percent| f64::from(percent) / 100.0);
            if total > 0 || reported.is_some() {
                let rows_fraction = if total > 0 {
                    done as f64 / total as f64
                } else {
                    0.0
                };
                let fraction = rows_fraction
                    .max(reported.unwrap_or(0.0))
                    .max(max_fraction.get());
                max_fraction.set(fraction);
                progress.set_fraction(fraction);
                pct.set_text(&format!("{}%", (fraction * 100.0).round()));
            }
            for (i, chip) in chips.iter().enumerate() {
                let states = rows_ref.values().map(|row| (row.state, row.phase.get()));
                set_phase_chip(
                    chip,
                    phase_chip_state_for_rows(i, phase_index.get(), states),
                );
            }
        })
    };
    let active = Rc::new(RefCell::new(HashSet::<String>::new()));
    let restarts: Rc<RefCell<Vec<progress::Restart>>> = Rc::default();
    let apply_event: Rc<dyn Fn(Event)> = {
        let rows = rows.clone();
        let active = active.clone();
        let phase = phase.clone();
        let status = status.clone();
        let refresh_overall = refresh_overall.clone();
        let phase_index = phase_index.clone();
        let plan = plan.clone();
        let restarts = restarts.clone();
        let reported = reported.clone();
        Rc::new(move |event| {
            debug_assert!(Event::parse(&event.encode()).is_some());
            if let Some(text) = status_after(&status.text(), &event) {
                status.set_text(text);
            }
            match event {
                Event::Command { verb, names } => {
                    active.borrow_mut().clear();
                    for name in names {
                        if rows.borrow().contains_key(&name) {
                            active.borrow_mut().insert(name.clone());
                        }
                    }
                    let label = match verb.as_str() {
                        "SYNC" => "Refreshing repositories",
                        "INSTALL" | "UPDATE" | "UPGRADE" => "Resolving package changes",
                        "REMOVE" | "PURGE" => "Removing packages",
                        _ => "Running package operation",
                    };
                    phase.set_text(label);
                }
                Event::Phase(stage) => {
                    phase.set_text(&stage);
                    phase.update_property(&[gtk::accessible::Property::Description(&stage)]);
                    phase_index.set(phase_for_stage(&stage, &plan).max(phase_index.get()));
                }
                Event::Package {
                    name,
                    version,
                    stage,
                } => {
                    let stage_phase = phase_for_stage(&stage, &plan);
                    {
                        let mut rows = rows.borrow_mut();
                        let row = rows.entry(name.clone()).or_insert_with(|| {
                            let row = PackageRow::new(&name);
                            rows_box.append(&row.widget);
                            scroll.set_visible(true);
                            row
                        });
                        row.state = if stage == "Completed" {
                            ResultState::Completed
                        } else {
                            ResultState::Working
                        };
                        row.phase.set(stage_phase);
                        row.show(&name, &version, &stage);
                    }
                    active.borrow_mut().insert(name);
                    phase.set_text(&stage);
                    phase_index.set(stage_phase.max(phase_index.get()));
                }
                Event::Restart(item) => restarts.borrow_mut().push(item),
                Event::Progress(percent) => reported.set(Some(percent)),
                Event::Finished(success) => {
                    for name in active.borrow().iter() {
                        if let Some(row) = rows.borrow_mut().get_mut(name) {
                            row.state = row.state.finish(success);
                            row.show_final(name);
                        }
                    }
                }
            }
            refresh_overall();
        })
    };
    let log_id = {
        let log = log_text.clone();
        let tail = tail.clone();
        let omitted = omitted.clone();
        let text = text;
        let apply_event = apply_event.clone();
        let source = std::cell::RefCell::new(ProgressSource::default());
        session.connect_log(Box::new(move |line| {
            if let Some(event) = source.borrow_mut().event(line) {
                apply_event(event);
                if line.starts_with("EVENT ") {
                    return;
                }
            }
            let raw = line.strip_prefix("LOG ").unwrap_or(line);
            let mut log = log.borrow_mut();
            // Leave room for the tail kept below, so a failure reported last
            // is never the part that was dropped.
            if log.len() + raw.len() < crate::backend::history::MAX_TRANSACTION_LOG - TAIL_RESERVE {
                log.push_str(raw);
                log.push('\n');
                let buffer = text.buffer();
                let mut end = buffer.end_iter();
                buffer.insert(&mut end, &format!("{raw}\n"));
            } else {
                let mut tail = tail.borrow_mut();
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(raw.chars().take(TAIL_LINE_CHARS).collect());
                omitted.set(omitted.get() + 1);
            }
        }))
    };
    let auth_failed = Rc::new(Cell::new(false));
    let disconnected_id = {
        let auth = auth_failed.clone();
        session.connect_disconnected(Box::new(move |reason| {
            if reason == DisconnectReason::AuthFailed {
                auth.set(true);
            }
        }))
    };
    let result_on_close = Rc::new(Cell::new(None));
    let done_cb = Rc::new(done_cb);
    {
        let dlg = dlg.clone();
        let result_on_close = result_on_close.clone();
        let done_cb = done_cb.clone();
        close.connect_clicked(move |_| {
            dlg.destroy();
            if let Some(success) = result_on_close.take() {
                done_cb(success);
            }
        });
    }
    {
        let busy = busy.clone();
        let result_on_close = result_on_close.clone();
        let done_cb = done_cb.clone();
        dlg.connect_close_request(move |_| {
            if busy.get() {
                glib::Propagation::Stop
            } else {
                if let Some(success) = result_on_close.take() {
                    let done_cb = done_cb.clone();
                    glib::idle_add_local_once(move || done_cb(success));
                }
                glib::Propagation::Proceed
            }
        });
    }
    dlg.present();
    let session_cleanup = session.clone();
    let commands = commands.to_vec();
    let recorded_commands = commands.clone();
    session.run_batch(
        commands,
        Box::new(move |success| {
            busy.set(false);
            let mut details = changes.clone().unwrap_or_default();
            for (name, row) in rows.borrow_mut().iter_mut() {
                row.state = row.state.finish(success);
                row.show_final(name);
                details.push_str(&format!("\n{name} · {}", row.state.label()));
            }
            refresh_overall();
            let completed = rows
                .borrow()
                .values()
                .filter(|row| row.state == ResultState::Completed)
                .count();
            if success {
                progress.set_fraction(1.0);
                pct.set_text("100%");
                card.add_css_class("overall-ok");
            } else if completed > 0 {
                card.add_css_class("overall-warn");
            } else {
                card.add_css_class("overall-err");
            }
            for (i, chip) in chips.iter().enumerate() {
                set_phase_chip(chip, final_chip_state(i, phase_index.get(), success));
            }
            phase.set_text(if success {
                "Completed"
            } else {
                "Stopped — review the results and the output"
            });
            let message = if success {
                "Finished successfully."
            } else if auth_failed.get() {
                "Authorization failed. Check that a polkit authentication agent is running."
            } else {
                "Failed or partially completed. Reload package state before trying again."
            };
            status.set_text(message);
            status.update_property(&[gtk::accessible::Property::Description(message)]);
            // A restart notice keeps the dialog open: closing it would lose it.
            // It is shown after a failure too: earlier commands of the batch,
            // or the failed one before it stopped, may have replaced libraries.
            let mut has_restart_notice = false;
            if let Some(notice) = crate::ui::restart_card::build(&restarts.borrow()) {
                outer.insert_child_after(&notice, Some(&card));
                has_restart_notice = true;
            }
            close.set_sensitive(true);
            close.grab_focus();
            if !success {
                toggle_output.set_active(true);
            }
            if omitted.get() > 0 {
                let mut shown = format!("[... {} lines omitted ...]\n", omitted.get());
                for line in tail.borrow().iter() {
                    shown.push_str(line);
                    shown.push('\n');
                }
                log_text.borrow_mut().push_str(&shown);
                let buffer = text_for_tail.buffer();
                let mut end = buffer.end_iter();
                buffer.insert(&mut end, &shown);
            }
            if changes.is_some() {
                crate::backend::history::record_detailed(
                    &recorded_commands,
                    success,
                    &details,
                    &log_text.borrow(),
                );
            }
            session_cleanup.disconnect_log(log_id);
            session_cleanup.disconnect_disconnected(disconnected_id);
            if done_after_close {
                result_on_close.set(Some(success));
            } else {
                done_cb(success);
            }
            if success && AUTO_CLOSE_ON_SUCCESS.get() && !has_restart_notice {
                close.emit_clicked();
            }
        }),
    );
}

pub fn run_recorded(
    parent: Option<&gtk::Window>,
    session: &Rc<dyn Session>,
    commands: &[String],
    title: &str,
    done_cb: impl Fn(bool) + 'static,
) {
    run_inner(
        parent,
        session,
        commands,
        title,
        Some(String::new()),
        done_cb,
        false,
    );
}

/// Records the command result and its previewed changes when it finishes,
/// then calls `done_cb` after the progress window closes so another modal
/// can be opened safely.
pub fn run_recorded_until_closed(
    parent: Option<&gtk::Window>,
    session: &Rc<dyn Session>,
    commands: &[String],
    title: &str,
    changes: String,
    done_cb: impl Fn(bool) + 'static,
) {
    run_inner(
        parent,
        session,
        commands,
        title,
        Some(changes),
        done_cb,
        true,
    );
}

/// Exercises the real transaction pipe and history writer with an unprivileged
/// fixture. Called by the one display test so GTK stays on one test thread.
#[cfg(test)]
pub fn smoke_test_transaction_history() {
    // The package results must fit their rows; spare dialog height belongs to
    // the visible log, including after a failed transaction.
    fn check_layout(widget: &gtk::Widget) {
        if widget.widget_name() == "transaction-packages" {
            assert!(
                widget.height() <= 144,
                "package results must not reserve blank space"
            );
        }
        if widget.widget_name() == "transaction-log" {
            assert!(
                widget.is_visible() && widget.height() >= 150,
                "a failed transaction must show its output ({} high)",
                widget.height()
            );
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            check_layout(&current);
            child = current.next_sibling();
        }
    }
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("caerus-ui-transaction-{}", std::process::id()));
    // The helper trust check rejects group-writable ancestors; do not depend
    // on the caller's umask or reuse a directory left by another process.
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let launcher = root.join("pkexec");
    std::fs::write(&launcher, "#!/bin/sh\nexec \"$@\"\n").unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    let helper = root.join("helper");
    std::fs::write(
        &helper,
        r#"#!/bin/sh
printf 'READY backend=BACKEND progress=1\n'
while IFS= read -r command; do
    case "$command" in
        QUIT) exit 0 ;;
        'INSTALL foo bar')
            printf 'EVENT 1\tcommand\tINSTALL\tfoo bar\n'
            printf 'LOG foo-2.0_1: installed successfully.\n'
            printf 'EVENT 1\tpackage\tfoo\t2.0_1\tCompleted\n'
            printf 'EVENT 1\tpackage\tdependency\t1.0_1\tConfiguring\n'
            printf 'LOG simulated dependency configuration failure\n'
            printf 'EVENT 1\tfinished\terror\n'
            printf 'ERROR fixture failed\n' ;;
    esac
done
"#
        .replace(
            "BACKEND",
            if cfg!(feature = "apk") { "apk" } else { "xbps" },
        ),
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let data = std::env::var_os("XDG_DATA_HOME");
    std::env::set_var("XDG_DATA_HOME", root.join("data"));
    let transaction = Transaction::with_fixture(launcher, helper);
    let session: Rc<dyn Session> = Rc::new(transaction.clone());
    let finished = Rc::new(Cell::new(None));
    let result = finished.clone();
    run_inner(
        None,
        &session,
        &["INSTALL foo bar".into()],
        "Fixture transaction",
        Some("foo · 1.0_1 → 2.0_1".into()),
        move |success| result.set(Some(success)),
        false,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let context = glib::MainContext::default();
    while finished.get().is_none() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Let the dialog re-measure after the failure revealed its output.
    for _ in 0..30 {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let entries = crate::backend::history::load();
    transaction.shutdown();
    for widget in gtk::Window::list_toplevels() {
        if let Ok(window) = widget.downcast::<gtk::Window>() {
            if window.title().as_deref() == Some("Fixture transaction") {
                check_layout(window.upcast_ref());
                window.destroy();
            }
        }
    }
    if let Some(data) = data {
        std::env::set_var("XDG_DATA_HOME", data);
    } else {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(finished.get(), Some(false));
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0].changes.contains("foo · Completed"),
        "fixture changes: {}; log: {}",
        entries[0].changes,
        entries[0].log
    );
    assert!(entries[0].changes.contains("bar · Not processed"));
    assert!(entries[0]
        .changes
        .contains("dependency · Failed or interrupted"));
    assert!(entries[0].changes.contains("1.0_1 → 2.0_1"));
    assert!(entries[0]
        .log
        .contains("simulated dependency configuration failure"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatpak_progress_ends_the_authorization_wait() {
        let package = Event::Package {
            name: "org.example.App".into(),
            version: String::new(),
            stage: "Installing".into(),
        };
        let phase = Event::Phase("Downloading".into());
        for initial in [initial_status(true), initial_status(false)] {
            assert_eq!(status_after(initial, &package), Some(APPLYING));
            assert_eq!(status_after(initial, &phase), Some(APPLYING));
        }
        assert_eq!(status_after(APPLYING, &package), None);
        assert_eq!(status_after("Finished successfully.", &phase), None);
        assert_eq!(
            status_after(WAITING_FOR_AUTHORIZATION, &Event::Finished(true)),
            None
        );
    }

    #[test]
    fn helper_commands_still_mark_the_batch_applying() {
        let command = Event::Command {
            verb: "INSTALL".into(),
            names: vec!["a".into()],
        };
        assert_eq!(
            status_after(WAITING_FOR_AUTHORIZATION, &command),
            Some(APPLYING)
        );
    }

    #[test]
    fn sessions_without_authorization_do_not_claim_to_wait_for_it() {
        assert_eq!(initial_status(true), WAITING_FOR_AUTHORIZATION);
        assert_eq!(initial_status(false), STARTING);
    }
    #[test]
    fn reviewed_plan_is_not_a_package_row() {
        assert_eq!(
            requested_names(&["INSTALL a @EXPECT a-1_1:install".into()]),
            ["a"]
        );
    }

    #[test]
    fn partial_failure_preserves_completed_and_unprocessed_states() {
        assert_eq!(ResultState::Completed.finish(false), ResultState::Completed);
        assert_eq!(ResultState::Working.finish(false), ResultState::Interrupted);
        assert_eq!(
            ResultState::Pending.finish(false),
            ResultState::NotProcessed
        );
    }
    #[test]
    fn command_targets_exclude_repository_urls_and_deduplicate() {
        assert_eq!(
            requested_names(&[
                "INSTALL foo bar".into(),
                "REMOVE foo".into(),
                "ADDREPO https://example.org".into()
            ]),
            vec!["bar", "foo"]
        );
    }
    #[cfg(feature = "flatpak")]
    #[test]
    fn flatpak_commands_contribute_their_package_name() {
        assert_eq!(
            requested_names(&[
                "FLATPAK_INSTALL flathub org.example.App".into(),
                "FLATPAK_UPDATE org.example.Other//stable".into(),
                "FLATPAK_REMOVE app/org.example.App/x86_64/stable".into(),
                "FLATPAK_REMOTE_REMOVE flathub".into(),
            ]),
            vec!["org.example.App", "org.example.Other"]
        );
    }
    #[cfg(feature = "flatpak")]
    #[test]
    fn flatpak_install_names_only_the_app_not_its_remote_or_branch() {
        // The real shape `flatpak::install_command` produces. The row must
        // be the ID progress events report (`flatpak_progress::ref_id`).
        assert_eq!(
            requested_names(&["FLATPAK_INSTALL flathub org.example.App//stable".into()]),
            vec!["org.example.App"]
        );
        assert!(
            requested_names(&["FLATPAK_INSTALL flathub".into()]).is_empty(),
            "a malformed line names no package"
        );
    }
    #[test]
    fn forced_commands_still_list_their_packages() {
        assert_eq!(
            requested_names(&[
                "REMOVE_FORCE foo bar".into(),
                "PURGE_FORCE baz".into(),
                "INSTALL_FORCE qux".into(),
            ]),
            vec!["bar", "baz", "foo", "qux"]
        );
    }
    #[test]
    fn whole_system_commands_have_no_package_rows() {
        assert!(
            requested_names(&["SYNC".into(), "UPGRADE".into(), "CLEANCACHE".into()]).is_empty()
        );
        assert!(requested_names(&["INSTALL".into()]).is_empty());
    }
    #[test]
    fn phase_plan_follows_the_command_verbs() {
        let plan =
            |cmds: &[&str]| phase_plan(&cmds.iter().map(|c| (*c).to_string()).collect::<Vec<_>>());
        assert_eq!(plan(&["INSTALL foo"]), ["Download", "Install"]);
        assert_eq!(plan(&["UPGRADE"]), ["Download", "Install"]);
        assert_eq!(plan(&["REMOVE foo", "PURGE bar"]), ["Remove"]);
        assert_eq!(plan(&["SYNC"]), ["Refresh"]);
        assert_eq!(plan(&["DOWNLOAD foo"]), ["Download"]);
        assert_eq!(plan(&["CLEANCACHE"]), ["Run"]);
        assert_eq!(plan(&[]), ["Run"]);
        assert_eq!(
            plan(&["FLATPAK_INSTALL org.example.App"]),
            ["Download", "Install"]
        );
        assert_eq!(
            plan(&["FLATPAK_UPDATE org.example.App"]),
            ["Download", "Install"]
        );
        assert_eq!(plan(&["FLATPAK_REMOVE org.example.App"]), ["Remove"]);
    }

    #[test]
    fn streams_use_one_source_for_package_and_completion_events() {
        let log = "LOG foo-2.0_1: installed successfully.";
        let package = "EVENT 1\tpackage\tfoo\t2.0_1\tCompleted";
        let finished = "EVENT 1\tfinished\tok";
        let command = "EVENT 1\tcommand\tINSTALL\tfoo";
        for lines in [
            vec!["READY", log, "OK"],
            vec!["READY", command, log, package, finished, "OK"],
            vec![
                "READY backend=xbps progress=1",
                log,
                package,
                finished,
                "OK",
            ],
        ] {
            let mut source = ProgressSource::default();
            let events: Vec<_> = lines
                .into_iter()
                .filter_map(|line| source.event(line))
                .collect();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e, Event::Package { .. }))
                    .count(),
                1
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e, Event::Finished(true)))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn stages_map_to_phases_and_chips_progress() {
        let plan = ["Download", "Install"];
        assert_eq!(phase_for_stage("Downloading", &plan), 0);
        assert_eq!(phase_for_stage("Verifying", &plan), 0);
        assert_eq!(phase_for_stage("Installing", &plan), 1);
        assert_eq!(phase_for_stage("Removing", &plan), 1);
        assert_eq!(phase_for_stage("Removing", &["Remove"]), 0);
        assert_eq!(phase_for_stage("Configuring", &["Run"]), 0);
        assert_eq!(phase_chip_state(0, 1), ChipState::Done);
        assert_eq!(phase_chip_state(1, 1), ChipState::Active);
        assert_eq!(phase_chip_state(2, 1), ChipState::Idle);
        assert_eq!(final_chip_state(1, 1, true), ChipState::Done);
        assert_eq!(final_chip_state(1, 1, false), ChipState::Failed);
        assert_eq!(final_chip_state(0, 1, false), ChipState::Done);
        assert_eq!(final_chip_state(2, 1, false), ChipState::Idle);
    }
    #[test]
    fn overlapping_packages_keep_an_earlier_phase_active() {
        // One package has reached Install (phase 1, furthest=1) while
        // another is still Working in Download (phase 0): phase 0 must stay
        // Active, not freeze as Done just because something moved ahead.
        let rows = vec![
            (ResultState::Working, 1usize),
            (ResultState::Working, 0usize),
        ];
        assert_eq!(
            phase_chip_state_for_rows(0, 1, rows.clone().into_iter()),
            ChipState::Active
        );
        assert_eq!(
            phase_chip_state_for_rows(1, 1, rows.clone().into_iter()),
            ChipState::Active
        );
        assert_eq!(
            phase_chip_state_for_rows(2, 1, rows.into_iter()),
            ChipState::Idle
        );
        // Once nothing is left working in the earlier phase, it reads Done.
        let rows = vec![(ResultState::Completed, 0usize), (ResultState::Working, 1)];
        assert_eq!(
            phase_chip_state_for_rows(0, 1, rows.into_iter()),
            ChipState::Done
        );
    }

    #[test]
    fn success_completes_every_unfinished_row() {
        assert_eq!(ResultState::Pending.finish(true), ResultState::Completed);
        assert_eq!(ResultState::Working.finish(true), ResultState::Completed);
        assert_eq!(
            ResultState::NotProcessed.finish(true),
            ResultState::NotProcessed
        );
    }
}
