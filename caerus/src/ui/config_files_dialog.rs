//! "Configuration Files": lists the `<file>.new-<version>` / `.apk-new`
//! files the package manager left next to modified configuration, shows the
//! difference and lets the user take the new version or keep the current
//! one. Listing and diffing are unprivileged (`backend::pending_configs`);
//! both actions run through the helper (`CONFNEW_ACCEPT` / `CONFNEW_DISCARD`).
use crate::backend::confnew::{accept_command, discard_command};
use crate::backend::pending_configs::{
    classify_line, diff_pending, scan_system, BaseState, Diff, FileInfo, LineKind, PendingConfig,
};
use crate::backend::session::Session;
use crate::ui::apply_dialog;
use crate::ui::dialog_util::{
    cancel_button_row, close_button, modal_window, present_focused, run_async,
};
use crate::ui::widgets::EmptyState;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Diff lines turned into widgets; the rest is summarised.
const MAX_SHOWN_LINES: usize = 2000;

struct Inner {
    /// Weak: the dialog owns this state through its handlers, not the reverse.
    dlg: glib::WeakRef<gtk::Window>,
    session: Rc<dyn Session>,
    stack: gtk::Stack,
    list: gtk::ListBox,
    items: RefCell<Vec<PendingConfig>>,
    diff_box: gtk::Box,
    details: gtk::Label,
    use_btn: gtk::Button,
    keep_btn: gtk::Button,
    /// The entry whose comparison finished successfully for the current
    /// selection; the buttons act on this (and its identities), never on
    /// whatever is selected later.
    reviewed: RefCell<Option<PendingConfig>>,
    /// Bumped by every request so a slow diff cannot overwrite a newer one.
    generation: Cell<u64>,
}

fn format_time(time: Option<std::time::SystemTime>) -> Option<String> {
    let secs = time?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    glib::DateTime::from_unix_local(i64::try_from(secs).ok()?)
        .ok()?
        .format("%Y-%m-%d %H:%M")
        .ok()
        .map(Into::into)
}

fn describe_file(label: &str, info: &FileInfo) -> String {
    let mut parts = vec![format!("{label}: {}", glib::format_size(info.size))];
    if let Some(time) = format_time(info.modified) {
        parts.push(format!("modified {time}"));
    }
    if !info.readable {
        parts.push("cannot read as your user".to_string());
    }
    parts.join(", ")
}

fn summary_of(item: &PendingConfig) -> String {
    let mut text = match &item.version {
        Some(version) => format!("New version {version}"),
        None => "New version".to_string(),
    };
    text.push_str(&format!(" \u{b7} {}", describe_file("new", &item.new_info)));
    text.push_str(&match &item.base_state {
        BaseState::Regular(info) => format!("\n{}", describe_file("current", info)),
        BaseState::Missing => "\nThere is no current file".to_string(),
        BaseState::Unsupported(what) => {
            format!("\nThe current path is {what}; Caerus will not replace it")
        }
    });
    text
}

fn row_for(item: &PendingConfig) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
    content.set_margin_top(6);
    content.set_margin_bottom(6);
    content.set_margin_start(8);
    content.set_margin_end(8);
    let title = gtk::Label::new(Some(&item.base.display().to_string()));
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::Start);
    title.set_tooltip_text(Some(&item.new_path.display().to_string()));
    content.append(&title);
    let version = gtk::Label::new(Some(&match &item.version {
        Some(version) => format!("new version {version}"),
        None => "new version".to_string(),
    }));
    version.set_xalign(0.0);
    version.add_css_class("dim-label");
    content.append(&version);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    row
}

impl Inner {
    fn selected(&self) -> Option<PendingConfig> {
        let row = self.list.selected_row()?;
        self.items
            .borrow()
            .get(usize::try_from(row.index()).ok()?)
            .cloned()
    }

    fn clear_diff(&self) {
        while let Some(child) = self.diff_box.first_child() {
            self.diff_box.remove(&child);
        }
    }

    fn show_notice(&self, text: &str) {
        self.clear_diff();
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.add_css_class("dim-label");
        self.diff_box.append(&label);
    }

    fn render(&self, diff: &Diff) {
        let Diff::Text(text) = diff else {
            self.show_notice(diff.notice().unwrap_or_default());
            return;
        };
        self.clear_diff();
        for line in text.lines().take(MAX_SHOWN_LINES) {
            let label = gtk::Label::new(Some(line));
            label.set_xalign(0.0);
            label.add_css_class("monospace");
            label.add_css_class("diff-line");
            label.add_css_class(match classify_line(line) {
                LineKind::Header => "diff-head",
                LineKind::Hunk => "diff-hunk",
                LineKind::Added => "diff-add",
                LineKind::Removed => "diff-del",
                LineKind::Context => "diff-context",
            });
            self.diff_box.append(&label);
        }
        let extra = text.lines().count().saturating_sub(MAX_SHOWN_LINES);
        if extra > 0 {
            let note = gtk::Label::new(Some(&format!("\u{2026} {extra} more lines not shown")));
            note.set_xalign(0.0);
            note.add_css_class("dim-label");
            self.diff_box.append(&note);
        }
    }
}

fn on_selection_changed(inner: &Rc<Inner>) {
    inner.generation.set(inner.generation.get() + 1);
    let generation = inner.generation.get();
    // Nothing can be changed until this selection has been compared.
    inner.reviewed.replace(None);
    inner.use_btn.set_sensitive(false);
    inner.keep_btn.set_sensitive(false);
    let Some(item) = inner.selected() else {
        inner.clear_diff();
        inner.details.set_text("");
        return;
    };
    inner.details.set_text(&summary_of(&item));
    inner.show_notice("Comparing\u{2026}");
    let inner = inner.clone();
    run_async(
        {
            let item = item.clone();
            move || diff_pending(&item)
        },
        move |result| {
            if inner.generation.get() != generation {
                return;
            }
            match result {
                Ok(diff) if reviewable(&diff) => {
                    inner.render(&diff);
                    if item.actionable() {
                        inner.use_btn.set_sensitive(true);
                        inner.keep_btn.set_sensitive(true);
                        inner.reviewed.replace(Some(item));
                    }
                }
                Ok(diff) => {
                    inner.show_notice(&format!(
                        "{}\n\nThe comparison is unavailable, so Caerus will not change this file.",
                        diff.notice().unwrap_or_default()
                    ));
                }
                Err(message) => inner.show_notice(&format!(
                    "Could not compare: {message}\n\nThe comparison is unavailable, so Caerus \
                     will not change this file."
                )),
            }
        },
    );
}

/// Comparisons that completed: the user saw what can be shown.
fn reviewable(diff: &Diff) -> bool {
    matches!(
        diff,
        Diff::Text(_) | Diff::Identical | Diff::Binary | Diff::TooLarge
    )
}

fn refresh(inner: &Rc<Inner>) {
    let inner = inner.clone();
    run_async(scan_system, move |result| {
        let items = result.unwrap_or_default();
        while let Some(row) = inner.list.row_at_index(0) {
            inner.list.remove(&row);
        }
        for item in &items {
            inner.list.append(&row_for(item));
        }
        let empty = items.is_empty();
        inner.items.replace(items);
        inner
            .stack
            .set_visible_child_name(if empty { "empty" } else { "list" });
        if let Some(first) = inner.list.row_at_index(0) {
            inner.list.select_row(Some(&first));
        } else {
            on_selection_changed(&inner);
        }
    });
}

fn confirm(
    parent: &gtk::Window,
    title: &str,
    message: &str,
    path: &str,
    action_label: &str,
    destructive: bool,
    on_confirm: impl Fn() + 'static,
) {
    let (dlg, outer) = modal_window(title, Some(parent), false, (460, -1), 10);
    let heading = gtk::Label::new(Some(message));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    outer.append(&heading);
    let path_label = gtk::Label::new(Some(path));
    path_label.set_xalign(0.0);
    path_label.set_wrap(true);
    path_label.set_selectable(true);
    path_label.add_css_class("dim-label");
    outer.append(&path_label);
    let (buttons, cancel_btn) = cancel_button_row(4);
    let action_btn = gtk::Button::with_label(action_label);
    action_btn.add_css_class(if destructive {
        "destructive-action"
    } else {
        "suggested-action"
    });
    buttons.append(&action_btn);
    outer.append(&buttons);
    dlg.set_default_widget(Some(&cancel_btn));
    // Weak: a button handler holding its own window would keep it alive.
    {
        let dlg = dlg.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(dlg) = dlg.upgrade() {
                dlg.destroy();
            }
        });
    }
    {
        let dlg = dlg.downgrade();
        action_btn.connect_clicked(move |_| {
            if let Some(dlg) = dlg.upgrade() {
                dlg.destroy();
            }
            on_confirm();
        });
    }
    present_focused(&dlg, &cancel_btn);
}

fn run_action(inner: &Rc<Inner>, accept: bool) {
    let Some(item) = inner.reviewed.borrow().clone() else {
        return;
    };
    let Some(path) = item.helper_path().map(str::to_owned) else {
        return;
    };
    if !item.actionable() {
        return;
    }
    let Some(parent) = inner.dlg.upgrade() else {
        return;
    };
    // The helper only acts on the very files that were listed and compared.
    let command = if accept {
        accept_command(&path, &item.new_identity, item.base_identity.as_ref())
    } else {
        discard_command(&path, &item.new_identity)
    };
    let base = item.base.display().to_string();
    let (title, message, label, destructive, progress) = if accept {
        (
            "Use New Version?",
            format!(
                "The package's new version will replace {base}. The current file is kept as \
                 {base}.caerus-old (an older .caerus-old is overwritten)."
            ),
            "Use New Version",
            true,
            "Installing New Configuration",
        )
    } else {
        (
            "Keep Current File?",
            format!(
                "The current {base} stays as it is and the pending new version is deleted. \
                 It is only offered again when the package is reinstalled or updated."
            ),
            "Keep Current",
            false,
            "Discarding New Configuration",
        )
    };
    let inner2 = inner.clone();
    let shown_path = path.clone();
    confirm(
        &parent,
        title,
        &message,
        &shown_path,
        label,
        destructive,
        move || {
            let inner3 = inner2.clone();
            let Some(parent) = inner2.dlg.upgrade() else {
                return;
            };
            apply_dialog::run_recorded(
                Some(&parent),
                &inner2.session,
                std::slice::from_ref(&command),
                progress,
                move |_success| refresh(&inner3),
            );
        },
    );
}

pub fn show(parent: Option<&gtk::Window>, session: &Rc<dyn Session>) {
    let (dlg, outer) = modal_window("Configuration Files", parent, true, (900, 560), 8);

    let hint = gtk::Label::new(Some(
        "When a package update changes a configuration file you edited, the package manager \
         keeps your file and saves the new one next to it. Review the difference, then use the \
         new version or keep yours.",
    ));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    outer.append(&hint);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    let list_scroll = gtk::ScrolledWindow::new();
    list_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    list_scroll.set_child(Some(&list));
    list_scroll.set_min_content_width(260);

    let details = gtk::Label::new(None);
    details.set_xalign(0.0);
    details.set_wrap(true);
    details.set_selectable(true);
    details.add_css_class("dim-label");
    let diff_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    diff_box.add_css_class("diff-view");
    let diff_scroll = gtk::ScrolledWindow::new();
    diff_scroll.set_vexpand(true);
    diff_scroll.set_child(Some(&diff_box));
    let right = gtk::Box::new(gtk::Orientation::Vertical, 6);
    right.append(&details);
    right.append(&diff_scroll);

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_start_child(Some(&list_scroll));
    paned.set_end_child(Some(&right));
    paned.set_position(300);
    paned.set_shrink_start_child(false);
    paned.set_shrink_end_child(false);

    let empty = EmptyState::new(
        "object-select-symbolic",
        "No pending configuration files",
        "Nothing was left next to your modified configuration files.",
    );
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.add_named(&paned, Some("list"));
    stack.add_named(empty.widget(), Some("empty"));
    stack.set_visible_child_name("empty");
    outer.append(&stack);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.set_margin_top(8);
    let reload_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    reload_btn.set_tooltip_text(Some("Look for pending configuration files again"));
    reload_btn.update_property(&[gtk::accessible::Property::Label("Refresh")]);
    let keep_btn = gtk::Button::with_label("Keep current");
    keep_btn.set_tooltip_text(Some("Delete the new version and keep your file"));
    keep_btn.set_sensitive(false);
    let use_btn = gtk::Button::with_label("Use new version");
    use_btn.set_tooltip_text(Some(
        "Replace your file with the new version (yours is kept as .caerus-old)",
    ));
    use_btn.add_css_class("destructive-action");
    use_btn.set_sensitive(false);
    buttons.append(&reload_btn);
    buttons.append(&keep_btn);
    buttons.append(&use_btn);
    outer.append(&buttons);
    let close_btn = close_button(&outer, &dlg, 0);

    let inner = Rc::new(Inner {
        dlg: dlg.downgrade(),
        session: session.clone(),
        stack,
        list: list.clone(),
        items: RefCell::new(Vec::new()),
        diff_box,
        details,
        use_btn: use_btn.clone(),
        keep_btn: keep_btn.clone(),
        reviewed: RefCell::new(None),
        generation: Cell::new(0),
    });

    {
        let inner_weak = Rc::downgrade(&inner);
        list.connect_row_selected(move |_, _| {
            if let Some(inner) = inner_weak.upgrade() {
                on_selection_changed(&inner);
            }
        });
    }
    {
        let inner_weak = Rc::downgrade(&inner);
        reload_btn.connect_clicked(move |_| {
            if let Some(inner) = inner_weak.upgrade() {
                refresh(&inner);
            }
        });
    }
    {
        let inner_weak = Rc::downgrade(&inner);
        use_btn.connect_clicked(move |_| {
            if let Some(inner) = inner_weak.upgrade() {
                run_action(&inner, true);
            }
        });
    }
    {
        let inner_weak = Rc::downgrade(&inner);
        keep_btn.connect_clicked(move |_| {
            if let Some(inner) = inner_weak.upgrade() {
                run_action(&inner, false);
            }
        });
    }
    // The window's handler owns the only long-lived strong reference to
    // `inner`; `inner` refers back to the window only weakly, so closing the
    // dialog releases the window, its diff widgets and this state.
    {
        let inner = inner.clone();
        dlg.connect_destroy(move |_| {
            inner.generation.set(inner.generation.get() + 1);
        });
    }

    refresh(&inner);
    present_focused(&dlg, &close_btn);
}
