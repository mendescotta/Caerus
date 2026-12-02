//! Flatpak browsing page: a sibling of the native package list, bound to a
//! `FlatpakStore`.
use crate::backend::flatpak::{
    install_command, remove_command, update_command, FlatpakApp, FlatpakAppObject, FlatpakStore,
};
use crate::backend::flatpak_session::{FlatpakScope, FlatpakSession};
use crate::backend::session::Session;
use crate::ui::apply_dialog;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const FLATHUB_URL: &str = "https://flathub.org/repo/flathub.flatpakrepo";

/// Resolves the session to use for the current scope. User scope always
/// gets a fresh, unprivileged `FlatpakSession` (no persistent process, per
/// its own doc comment); system scope reuses the app's shared privileged
/// session, which now recognizes the FLATPAK_* verbs caerus-helper added.
pub fn session_for_scope(scope: FlatpakScope, system_session: &Rc<dyn Session>) -> Rc<dyn Session> {
    match scope {
        FlatpakScope::User => Rc::new(FlatpakSession::new(FlatpakScope::User)),
        FlatpakScope::System => system_session.clone(),
    }
}

/// A linked pair of toggle buttons for picking user vs. system scope,
/// shared (by construction, not just by value) between the Flatpak page
/// and its remote manager dialog via the same `Rc<Cell<FlatpakScope>>`.
pub fn scope_toggle_row(
    scope: &Rc<Cell<FlatpakScope>>,
    on_toggle: impl Fn(FlatpakScope) + 'static,
) -> (gtk::Box, gtk::ToggleButton, gtk::ToggleButton) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.add_css_class("linked");
    let user_btn = gtk::ToggleButton::with_label("User");
    let system_btn = gtk::ToggleButton::with_label("System");
    // A GTK radio group, not independent toggles: it's GTK itself that
    // keeps exactly one of the two active, including refusing to let the
    // active button be clicked off. Manually mirroring that with
    // `set_active(false)` calls inside each `connect_toggled` handler let
    // the user turn both buttons off (clicking the already-active one
    // toggles it off, and the guard below only acts `if btn.is_active()`),
    // leaving the scope `Cell` out of sync with what the UI showed.
    system_btn.set_group(Some(&user_btn));
    user_btn.set_active(scope.get() == FlatpakScope::User);
    system_btn.set_active(scope.get() == FlatpakScope::System);

    let on_toggle: Rc<dyn Fn(FlatpakScope)> = Rc::new(on_toggle);
    {
        let scope = scope.clone();
        let on_toggle = on_toggle.clone();
        user_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                scope.set(FlatpakScope::User);
                on_toggle(FlatpakScope::User);
            }
        });
    }
    {
        let scope = scope.clone();
        system_btn.connect_toggled(move |btn| {
            if btn.is_active() {
                scope.set(FlatpakScope::System);
                on_toggle(FlatpakScope::System);
            }
        });
    }
    row.append(&user_btn);
    row.append(&system_btn);
    (row, user_btn, system_btn)
}

struct GuardHooks {
    try_begin: Box<dyn Fn() -> bool>,
    end: Box<dyn Fn()>,
}

/// Serializes system-scope Flatpak actions with the window's own package
/// actions. Both run through the one shared privileged session, so a
/// Flatpak action started during a sync (even the silent launch sync) or a
/// transaction would queue behind it while its progress dialog showed the
/// other job's output. The window installs hooks that refuse to start
/// while it is busy and mark it busy while a system action runs.
/// User-scope actions use their own unprivileged session and skip this.
#[derive(Clone, Default)]
pub struct SystemActionGuard {
    hooks: Rc<RefCell<Option<GuardHooks>>>,
}

impl SystemActionGuard {
    /// `try_begin` returns whether an action may start now (and, if so,
    /// marks the window busy); `end` clears that busy state.
    pub fn install(&self, try_begin: impl Fn() -> bool + 'static, end: impl Fn() + 'static) {
        self.hooks.replace(Some(GuardHooks {
            try_begin: Box::new(try_begin),
            end: Box::new(end),
        }));
    }

    fn begin(&self) -> bool {
        self.hooks
            .borrow()
            .as_ref()
            .is_none_or(|hooks| (hooks.try_begin)())
    }

    fn end(&self) {
        if let Some(hooks) = self.hooks.borrow().as_ref() {
            (hooks.end)();
        }
    }
}

/// Runs Flatpak `commands` in `scope` with a progress dialog. System scope
/// goes through `guard` first and does nothing if the window is busy.
pub fn run_flatpak(
    parent: Option<&gtk::Window>,
    scope: FlatpakScope,
    system_session: &Rc<dyn Session>,
    guard: &SystemActionGuard,
    commands: &[String],
    title: &str,
    done: impl Fn(bool) + 'static,
) {
    let system = scope == FlatpakScope::System;
    if system && !guard.begin() {
        return;
    }
    let session = session_for_scope(scope, system_session);
    let guard = guard.clone();
    let ended = Cell::new(false);
    apply_dialog::run_recorded(parent, &session, commands, title, move |success| {
        if system && !ended.replace(true) {
            guard.end();
        }
        done(success);
    });
}

fn run_action(
    button: &gtk::Button,
    store: &FlatpakStore,
    scope: FlatpakScope,
    system_session: &Rc<dyn Session>,
    guard: &SystemActionGuard,
    command: String,
    title: &str,
) {
    let parent = button.root().and_downcast::<gtk::Window>();
    let store = store.downgrade();
    run_flatpak(
        parent.as_ref(),
        scope,
        system_session,
        guard,
        &[command],
        title,
        move |success| {
            if let Some(store) = store.upgrade().filter(|_| success) {
                store.load_async();
            }
        },
    );
}

struct Inner {
    widget: gtk::Box,
    guard: SystemActionGuard,
    // Never read: held so the store (and its worker) lives as long as the
    // page; the row handlers hold their own clones.
    #[allow(dead_code)]
    store: FlatpakStore,
}

#[derive(Clone)]
pub struct FlatpakPage {
    inner: Rc<Inner>,
}

fn app_of(obj: &glib::Object) -> FlatpakApp {
    obj.clone()
        .downcast::<FlatpakAppObject>()
        .map(|o| o.app())
        .unwrap_or_default()
}

fn label_cell(item: &gtk::ListItem) {
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    item.set_child(Some(&label));
}

fn make_col(title: &str, bind: impl Fn(&gtk::ListItem) + 'static) -> gtk::ColumnViewColumn {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            label_cell(item);
        }
    });
    factory.connect_bind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            bind(item);
        }
    });
    let col = gtk::ColumnViewColumn::new(Some(title), Some(factory));
    col.set_resizable(true);
    col
}

fn set_label_text(item: &gtk::ListItem, text: &str) {
    if let Some(label) = item.child().and_downcast::<gtk::Label>() {
        label.set_text(text);
    }
}

/// Picks the result page from `store`'s current state rather than just the
/// list's item count, so a failed load (e.g. the Flatpak worker erroring
/// out, or a scope with no apps and no error) is shown as an explicit error
/// with a retry action instead of being indistinguishable from "no apps
/// installed yet".
fn refresh_result_page(
    result_stack: &gtk::Stack,
    error_label: &gtk::Label,
    warning_label: &gtk::Label,
    store: &FlatpakStore,
    list: &gio::ListStore,
) {
    let page = if store.loading() {
        "loading"
    } else if let Some(error) = store.error() {
        error_label.set_text(&error);
        "error"
    } else if list.n_items() == 0 {
        "empty"
    } else {
        "list"
    };
    result_stack.set_visible_child_name(page);
    let warnings = store.warnings();
    warning_label.set_visible(matches!(page, "list" | "empty") && !warnings.is_empty());
    warning_label.set_text(&format!(
        "Some remotes could not be listed; their apps are missing below.\n{}",
        warnings.join("\n")
    ));
}

impl FlatpakPage {
    pub fn new(
        store: FlatpakStore,
        system_session: Rc<dyn Session>,
        scope: Rc<Cell<FlatpakScope>>,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        widget.set_margin_start(12);
        widget.set_margin_end(12);
        widget.set_margin_top(12);
        widget.set_margin_bottom(12);

        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search Flatpak apps"));
        search.set_hexpand(true);
        toolbar.append(&search);
        let (user_btn, system_btn) = {
            let store = store.clone();
            let (toggle_row, user_btn, system_btn) = scope_toggle_row(&scope, move |new_scope| {
                store.set_scope(new_scope);
            });
            toolbar.append(&toggle_row);
            (user_btn, system_btn)
        };
        let manage_remotes = gtk::Button::with_label("Manage Remotes");
        toolbar.append(&manage_remotes);
        widget.append(&toolbar);
        let guard = SystemActionGuard::default();

        let warning_label = gtk::Label::new(None);
        warning_label.set_xalign(0.0);
        warning_label.set_wrap(true);
        warning_label.set_selectable(true);
        warning_label.add_css_class("warning");
        warning_label.set_visible(false);
        widget.append(&warning_label);

        let result_stack = gtk::Stack::new();
        result_stack.set_vexpand(true);

        let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        empty.set_vexpand(true);
        empty.set_valign(gtk::Align::Center);
        empty.set_halign(gtk::Align::Center);
        let empty_label = gtk::Label::new(Some("No Flatpak apps yet"));
        empty.append(&empty_label);
        let add_flathub_empty = gtk::Button::with_label("Add Flathub");
        add_flathub_empty.add_css_class("suggested-action");
        add_flathub_empty.set_halign(gtk::Align::Center);
        empty.append(&add_flathub_empty);
        result_stack.add_named(&empty, Some("empty"));

        let loading_page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        loading_page.set_vexpand(true);
        loading_page.set_valign(gtk::Align::Center);
        loading_page.set_halign(gtk::Align::Center);
        loading_page.append(&gtk::Spinner::builder().spinning(true).build());
        loading_page.append(&gtk::Label::new(Some("Loading Flatpak apps…")));
        result_stack.add_named(&loading_page, Some("loading"));

        let error_page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        error_page.set_vexpand(true);
        error_page.set_valign(gtk::Align::Center);
        error_page.set_halign(gtk::Align::Center);
        let error_label = gtk::Label::new(None);
        error_label.set_wrap(true);
        error_label.set_justify(gtk::Justification::Center);
        error_page.append(&error_label);
        let retry = gtk::Button::with_label("Retry");
        retry.set_halign(gtk::Align::Center);
        error_page.append(&retry);
        result_stack.add_named(&error_page, Some("error"));
        {
            let store = store.clone();
            retry.connect_clicked(move |_| store.load_async());
        }

        let name_filter = gtk::CustomFilter::new({
            let search = search.clone();
            move |obj| {
                let needle = search.text();
                needle.is_empty()
                    || app_of(obj)
                        .name
                        .to_lowercase()
                        .contains(&needle.to_lowercase())
            }
        });
        let filtered_list =
            gtk::FilterListModel::new(Some(store.list()), Some(name_filter.clone()));
        search.connect_search_changed(move |_| {
            name_filter.changed(gtk::FilterChange::Different);
        });

        let selection = gtk::NoSelection::new(Some(filtered_list));
        let column_view = gtk::ColumnView::new(Some(selection));
        column_view.append_column(&make_col("Name", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &app.name);
        }));
        column_view.append_column(&make_col("Version", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &app.version);
        }));
        column_view.append_column(&make_col("Branch", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &app.branch);
        }));
        column_view.append_column(&make_col("Remote", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(item, &app.remote);
        }));
        column_view.append_column(&make_col("Status", |item| {
            let app = app_of(&item.item().unwrap());
            set_label_text(
                item,
                if app.installed {
                    "Installed"
                } else {
                    "Available"
                },
            );
        }));
        {
            let store = store.clone();
            let scope = scope.clone();
            let system_session = system_session.clone();
            let guard = guard.clone();
            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let primary = gtk::Button::new();
                let update = gtk::Button::with_label("Update");
                row.append(&primary);
                row.append(&update);
                item.set_child(Some(&row));

                // Weak: the item owns the row, which owns these handlers.
                let li = item.downgrade();
                let store_for_primary = store.clone();
                let scope_for_primary = scope.clone();
                let system_session_for_primary = system_session.clone();
                let guard_for_primary = guard.clone();
                primary.connect_clicked(move |button| {
                    let Some(app) = li.upgrade().and_then(|li| li.item()).map(|o| app_of(&o))
                    else {
                        return;
                    };
                    let (command, title) = if app.installed {
                        (remove_command(&app), "Removing Flatpak App")
                    } else {
                        (install_command(&app), "Installing Flatpak App")
                    };
                    run_action(
                        button,
                        &store_for_primary,
                        scope_for_primary.get(),
                        &system_session_for_primary,
                        &guard_for_primary,
                        command,
                        title,
                    );
                });

                // Weak: the item owns the row, which owns these handlers.
                let li = item.downgrade();
                let store_for_update = store.clone();
                let scope_for_update = scope.clone();
                let system_session_for_update = system_session.clone();
                let guard_for_update = guard.clone();
                update.connect_clicked(move |button| {
                    let Some(app) = li.upgrade().and_then(|li| li.item()).map(|o| app_of(&o))
                    else {
                        return;
                    };
                    run_action(
                        button,
                        &store_for_update,
                        scope_for_update.get(),
                        &system_session_for_update,
                        &guard_for_update,
                        update_command(&app),
                        "Updating Flatpak App",
                    );
                });
            });
            factory.connect_bind(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let Some(app) = item.item().map(|o| app_of(&o)) else {
                    return;
                };
                let Some(row) = item.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                let Some(primary) = row.first_child().and_downcast::<gtk::Button>() else {
                    return;
                };
                let Some(update) = primary
                    .next_sibling()
                    .and_then(|w| w.downcast::<gtk::Button>().ok())
                else {
                    return;
                };
                primary.set_label(if app.installed { "Remove" } else { "Install" });
                update.set_visible(app.installed);
            });
            column_view.append_column(&gtk::ColumnViewColumn::new(Some("Actions"), Some(factory)));
        }
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&column_view));
        result_stack.add_named(&scroller, Some("list"));
        let list = store.list();
        widget.append(&result_stack);

        refresh_result_page(&result_stack, &error_label, &warning_label, &store, &list);
        {
            // Weak store *and* weak widgets: `list` lives inside the
            // store's `Inner`, so a strong store capture in a closure
            // attached to `list` itself would keep `Inner` alive through
            // this signal handler forever. Weakening only the store isn't
            // enough by itself, though — `result_stack` contains the Retry
            // button, whose own click handler captures a strong
            // `FlatpakStore`, and `result_stack` contains the row actions'
            // factories, which do too. A strong `result_stack` capture
            // here would therefore keep `Inner` alive through *that* path
            // instead, so both sides of this closure must be weak.
            let result_stack_weak = result_stack.downgrade();
            let error_label_weak = error_label.downgrade();
            let warning_label_weak = warning_label.downgrade();
            let store_weak = store.downgrade();
            let list_for_closure = list.clone();
            list.connect_items_changed(move |_, _, _, _| {
                let (Some(result_stack), Some(error_label), Some(warning_label), Some(store)) = (
                    result_stack_weak.upgrade(),
                    error_label_weak.upgrade(),
                    warning_label_weak.upgrade(),
                    store_weak.upgrade(),
                ) else {
                    return;
                };
                refresh_result_page(
                    &result_stack,
                    &error_label,
                    &warning_label,
                    &store,
                    &list_for_closure,
                );
            });
        }
        {
            // Weak for the same reason: this closure is stored in
            // `Inner.on_update`, so a strong capture of the store or of
            // `result_stack`/`error_label` here would be `Inner` keeping
            // itself alive, either directly or via the Retry button/row
            // actions reachable from `result_stack`.
            let result_stack_weak = result_stack.downgrade();
            let error_label_weak = error_label.downgrade();
            let warning_label_weak = warning_label.downgrade();
            let store_weak = store.downgrade();
            let list = list.clone();
            store.connect_update(move || {
                let (Some(result_stack), Some(error_label), Some(warning_label), Some(store)) = (
                    result_stack_weak.upgrade(),
                    error_label_weak.upgrade(),
                    warning_label_weak.upgrade(),
                    store_weak.upgrade(),
                ) else {
                    return;
                };
                refresh_result_page(&result_stack, &error_label, &warning_label, &store, &list);
            });
        }

        {
            let store = store.clone();
            let scope = scope.clone();
            let system_session = system_session.clone();
            let guard = guard.clone();
            add_flathub_empty.connect_clicked(move |button| {
                run_action(
                    button,
                    &store,
                    scope.get(),
                    &system_session,
                    &guard,
                    format!("FLATPAK_REMOTE_ADD flathub {FLATHUB_URL}"),
                    "Adding Flathub",
                );
            });
        }
        {
            let store = store.clone();
            let scope = scope.clone();
            let system_session = system_session.clone();
            let user_btn = user_btn.clone();
            let system_btn = system_btn.clone();
            let guard = guard.clone();
            manage_remotes.connect_clicked(move |button| {
                let parent = button.root().and_downcast::<gtk::Window>();
                let store = store.clone();
                let user_btn = user_btn.clone();
                let system_btn = system_btn.clone();
                crate::ui::flatpak_remotes::show(
                    parent.as_ref(),
                    system_session.clone(),
                    guard.clone(),
                    scope.clone(),
                    move || {
                        store.load_async();
                    },
                    move |new_scope| {
                        // Scope was changed from inside the remote manager
                        // dialog, via the same shared `scope` Cell. Only the
                        // page's toggle buttons need syncing: their own
                        // handler then calls `store.set_scope`. Calling it
                        // here as well ran a second full catalogue load.
                        user_btn.set_active(new_scope == FlatpakScope::User);
                        system_btn.set_active(new_scope == FlatpakScope::System);
                    },
                );
            });
        }

        Self {
            inner: Rc::new(Inner {
                widget,
                guard,
                store,
            }),
        }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.inner.widget.upcast_ref()
    }

    /// Installs the window's busy-state hooks for system-scope actions
    /// (see `SystemActionGuard`).
    pub fn guard_system_actions(
        &self,
        try_begin: impl Fn() -> bool + 'static,
        end: impl Fn() + 'static,
    ) {
        self.inner.guard.install(try_begin, end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unhooked_guard_lets_actions_start() {
        assert!(SystemActionGuard::default().begin());
    }

    #[test]
    fn blocked_window_refuses_system_actions_and_never_ends_them() {
        let guard = SystemActionGuard::default();
        let ended = Rc::new(Cell::new(false));
        {
            let ended = ended.clone();
            guard.install(|| false, move || ended.set(true));
        }
        assert!(!guard.begin());
        assert!(!ended.get());
    }

    #[test]
    fn started_system_action_marks_the_window_busy_until_it_ends() {
        let guard = SystemActionGuard::default();
        let busy = Rc::new(Cell::new(false));
        {
            let begin_busy = busy.clone();
            let end_busy = busy.clone();
            guard.install(
                move || {
                    begin_busy.set(true);
                    true
                },
                move || end_busy.set(false),
            );
        }
        assert!(guard.begin());
        assert!(busy.get());
        guard.end();
        assert!(!busy.get());
    }
}
