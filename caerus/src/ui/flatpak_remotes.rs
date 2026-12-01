//! Flatpak remote (repository) manager. Modeled on repo_manager.rs's dialog
//! shell, but with no fingerprint/key-trust step — Flatpak remotes use a
//! different trust model (GPG signing baked into the repo itself), not the
//! XBPS rpool fingerprint-confirmation flow.
use crate::backend::flatpak_args::{valid_remote_name, valid_repo_url};
use crate::backend::flatpak_session::FlatpakScope;
use crate::backend::session::Session;
use crate::ui::dialog_util::{cancel_button_row, close_button, modal_window, present_focused};
use crate::ui::flatpak_page::{run_flatpak, scope_toggle_row, SystemActionGuard};
use gtk::glib;
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

const FLATHUB_URL: &str = "https://flathub.org/repo/flathub.flatpakrepo";

fn scope_flag(scope: FlatpakScope) -> &'static str {
    match scope {
        FlatpakScope::User => "--user",
        FlatpakScope::System => "--system",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlatpakRemote {
    pub name: String,
    pub url: String,
}

pub fn parse_remote_list(output: &str) -> Vec<FlatpakRemote> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next()?;
            let url = fields.next()?;
            if name.is_empty() {
                return None;
            }
            Some(FlatpakRemote {
                name: name.into(),
                url: url.into(),
            })
        })
        .collect()
}

/// Runs `flatpak remotes` for `scope`. The caller must run this off the GTK
/// main thread: it blocks on a child process, same as the Flatpak catalogue
/// loader in `backend::flatpak`.
fn list_remotes(scope: FlatpakScope) -> Result<Vec<FlatpakRemote>, String> {
    let output = std::process::Command::new("flatpak")
        .args(["remotes", scope_flag(scope), "--columns=name:full,url:full"])
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| format!("Could not run flatpak: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "flatpak remotes failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(parse_remote_list(&String::from_utf8_lossy(&output.stdout)))
}

fn confirm_remove_remote(parent: Option<&gtk::Window>, name: &str, cb: impl Fn(bool) + 'static) {
    let cb: Rc<dyn Fn(bool)> = Rc::new(cb);
    let (dlg, outer) = modal_window("Remove Remote?", parent, false, (420, -1), 10);

    let heading = gtk::Label::new(Some(
        "Removal fails while apps installed from this remote remain. Remove those apps first \
         if flatpak refuses.",
    ));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    outer.append(&heading);

    let name_label = gtk::Label::new(Some(name));
    name_label.set_xalign(0.0);
    name_label.set_selectable(true);
    name_label.add_css_class("dim-label");
    outer.append(&name_label);

    let (btn_box, cancel_btn) = cancel_button_row(4);
    let remove_btn = gtk::Button::with_label("Remove Remote");
    remove_btn.add_css_class("destructive-action");
    btn_box.append(&remove_btn);
    outer.append(&btn_box);

    dlg.set_default_widget(Some(&cancel_btn));

    {
        let cb = cb.clone();
        let dlg = dlg.clone();
        cancel_btn.connect_clicked(move |_| {
            cb(false);
            dlg.destroy();
        });
    }
    {
        let cb = cb.clone();
        let dlg = dlg.clone();
        remove_btn.connect_clicked(move |_| {
            cb(true);
            dlg.destroy();
        });
    }
    {
        let cb = cb.clone();
        dlg.connect_close_request(move |_| {
            cb(false);
            glib::Propagation::Proceed
        });
    }

    present_focused(&dlg, &cancel_btn);
}

struct Inner {
    // Weak: every other field a closure captures through `inner.clone()`
    // ends up reachable from `dlg`'s own widget tree (every button in this
    // dialog is a descendant of it), so a strong `dlg` here would make
    // `Inner` retain itself through its own window, independent of the
    // `remotes_list` row cycle fixed separately below — surviving the
    // dialog closing, since nothing then drops the `Inner` this field
    // keeps alive.
    dlg: glib::WeakRef<gtk::Window>,
    system_session: Rc<dyn Session>,
    guard: SystemActionGuard,
    scope: Rc<Cell<FlatpakScope>>,
    remotes_list: gtk::ListBox,
    on_changed: Box<dyn Fn()>,
    /// Bumped on every `refresh()` call. A reply is only rendered if this
    /// still matches the value it was issued with — the scope check alone
    /// doesn't catch a User->System->User sequence where an older User
    /// reply lands after a newer User reply already rendered.
    refresh_seq: Cell<u64>,
}

/// Runs `commands` in the dialog's current scope, through the same
/// guarded path as the Flatpak page's own actions.
fn run_in_scope(
    inner: &Inner,
    parent: &gtk::Window,
    commands: &[String],
    title: &str,
    done: impl Fn(bool) + 'static,
) {
    run_flatpak(
        Some(parent),
        inner.scope.get(),
        &inner.system_session,
        &inner.guard,
        commands,
        title,
        done,
    );
}

/// Whether the add-remote form holds something the protocol will accept,
/// so Add is only enabled when the command can actually be sent.
fn valid_new_remote(name: &str, url: &str) -> bool {
    valid_remote_name(name) && valid_repo_url(url)
}

/// Upgrades `inner.dlg`. `None` only if the dialog window itself has
/// already been destroyed, in which case there's nothing left to parent
/// a sub-dialog to.
fn dlg_of(inner: &Inner) -> Option<gtk::Window> {
    inner.dlg.upgrade()
}

/// Queries `flatpak remotes` for the scope selected right now, off the GTK
/// main thread (list_remotes blocks on a child process; running it inline
/// here froze the window — reported by CodeRabbit on PR #52 — every time
/// the dialog opened, the scope toggle was used, or any remote command
/// completed, all of which called this). The scope is captured before the
/// query starts; if it no longer matches `inner.scope` by the time the
/// reply arrives (the user toggled scope again while this query was still
/// running), the reply is discarded instead of being rendered for the
/// wrong scope.
fn refresh(inner: &Rc<Inner>, add_flathub: &gtk::Button) {
    let requested_scope = inner.scope.get();
    let seq = inner.refresh_seq.get() + 1;
    inner.refresh_seq.set(seq);
    // Clear rows and hide "Add Flathub" immediately so a remove/add click
    // can't reach the previous scope's remotes (or a remote of the same
    // name in the new scope) while this query is still in flight.
    render_loading(inner, add_flathub);
    let (tx, rx) = mpsc::channel();
    // `Builder::spawn`: this runs on a GTK action callback (scope toggle,
    // dialog open, command completion), where a thread::spawn panic from
    // OS thread-creation refusal would unwind across the C call boundary.
    // On failure, render the same error a worker that started but failed
    // would — there's no reply coming either way.
    if std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(list_remotes(requested_scope));
        })
        .is_err()
    {
        render_error(
            inner,
            add_flathub,
            "Could not start the Flatpak remotes query",
        );
        return;
    }
    let inner = inner.clone();
    let add_flathub = add_flathub.clone();
    glib::source::timeout_add_local(Duration::from_millis(30), move || match rx.try_recv() {
        Ok(result) => {
            if inner.scope.get() == requested_scope && inner.refresh_seq.get() == seq {
                match result {
                    Ok(remotes) => render_remotes(&inner, &add_flathub, remotes),
                    Err(error) => render_error(&inner, &add_flathub, &error),
                }
            }
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(mpsc::TryRecvError::Disconnected) => {
            if inner.scope.get() == requested_scope && inner.refresh_seq.get() == seq {
                render_error(&inner, &add_flathub, "Flatpak remotes query did not finish");
            }
            glib::ControlFlow::Break
        }
    });
}

/// Replaces the remote list with a placeholder while a query is in flight.
/// Used instead of leaving the previous scope's rows clickable.
fn render_loading(inner: &Rc<Inner>, add_flathub: &gtk::Button) {
    while let Some(child) = inner.remotes_list.first_child() {
        inner.remotes_list.remove(&child);
    }
    add_flathub.set_visible(false);

    let label = gtk::Label::new(Some("Loading remotes…"));
    label.set_margin_top(8);
    label.set_margin_bottom(8);
    let row = gtk::ListBoxRow::new();
    row.set_selectable(false);
    row.set_activatable(false);
    row.set_child(Some(&label));
    inner.remotes_list.append(&row);
}

/// Replaces the remote list with an explanation and a Retry action. Used
/// instead of rendering zero remotes, which would otherwise be
/// indistinguishable from "this installation genuinely has no remotes
/// configured" and would wrongly offer "Add Flathub" as if that were known
/// not to be the case already.
fn render_error(inner: &Rc<Inner>, add_flathub: &gtk::Button, error: &str) {
    while let Some(child) = inner.remotes_list.first_child() {
        inner.remotes_list.remove(&child);
    }
    add_flathub.set_visible(false);

    let row_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    row_box.set_margin_start(8);
    row_box.set_margin_end(8);
    row_box.set_margin_top(8);
    row_box.set_margin_bottom(8);
    let label = gtk::Label::new(Some(&format!("Could not list remotes: {error}")));
    label.set_xalign(0.0);
    label.set_wrap(true);
    row_box.append(&label);
    let retry = gtk::Button::with_label("Retry");
    retry.set_halign(gtk::Align::Start);
    {
        // Weak: this closure is reachable from `inner.remotes_list`, which
        // `Inner` owns directly, so a strong `Inner` capture here would be
        // `Inner` keeping itself alive — a self-cycle that survives the
        // dialog closing, since every other strong reference to `Inner`
        // lives in closures the dialog's own widget tree drops together
        // with it.
        let inner_weak = Rc::downgrade(inner);
        let add_flathub = add_flathub.clone();
        retry.connect_clicked(move |_| {
            if let Some(inner) = inner_weak.upgrade() {
                refresh(&inner, &add_flathub);
            }
        });
    }
    row_box.append(&retry);

    let row = gtk::ListBoxRow::new();
    row.set_selectable(false);
    row.set_activatable(false);
    row.set_child(Some(&row_box));
    inner.remotes_list.append(&row);
}

fn render_remotes(inner: &Rc<Inner>, add_flathub: &gtk::Button, remotes: Vec<FlatpakRemote>) {
    while let Some(child) = inner.remotes_list.first_child() {
        inner.remotes_list.remove(&child);
    }
    add_flathub.set_visible(!remotes.iter().any(|r| r.name == "flathub"));
    for remote in remotes {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row_box.set_margin_start(8);
        row_box.set_margin_end(8);
        row_box.set_margin_top(4);
        row_box.set_margin_bottom(4);

        let l = gtk::Label::new(Some(&format!("{} — {}", remote.name, remote.url)));
        l.set_xalign(0.0);
        l.set_hexpand(true);
        l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        l.set_selectable(true);
        row_box.append(&l);

        let btn = gtk::Button::from_icon_name("user-trash-symbolic");
        btn.set_tooltip_text(Some("Remove this remote"));
        btn.add_css_class("flat");
        // Weak for the same reason as the Retry button's capture above:
        // this closure is reachable from `inner.remotes_list`.
        let inner_weak = Rc::downgrade(inner);
        let add_flathub = add_flathub.clone();
        let name = remote.name.clone();
        btn.connect_clicked(move |_| {
            let Some(inner2) = inner_weak.upgrade() else {
                return;
            };
            let Some(dlg) = dlg_of(&inner2) else {
                return;
            };
            let inner_weak = Rc::downgrade(&inner2);
            let add_flathub = add_flathub.clone();
            let name2 = name.clone();
            confirm_remove_remote(Some(&dlg), &name, move |confirmed| {
                if !confirmed {
                    return;
                }
                let Some(inner3) = inner_weak.upgrade() else {
                    return;
                };
                let Some(dlg) = dlg_of(&inner3) else {
                    return;
                };
                let inner_weak = Rc::downgrade(&inner3);
                let add_flathub = add_flathub.clone();
                let commands = vec![format!("FLATPAK_REMOTE_REMOVE {name2}")];
                run_in_scope(
                    &inner3,
                    &dlg,
                    &commands,
                    "Removing Remote",
                    move |_success| {
                        if let Some(inner4) = inner_weak.upgrade() {
                            refresh(&inner4, &add_flathub);
                            (inner4.on_changed)();
                        }
                    },
                );
            });
        });
        row_box.append(&btn);

        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        row.set_child(Some(&row_box));
        inner.remotes_list.append(&row);
    }
}

pub fn show(
    parent: Option<&gtk::Window>,
    system_session: Rc<dyn Session>,
    guard: SystemActionGuard,
    scope: Rc<Cell<FlatpakScope>>,
    on_changed: impl Fn() + 'static,
    on_scope_changed: impl Fn(FlatpakScope) + 'static,
) {
    let (dlg, outer) = modal_window("Flatpak Remotes", parent, true, (480, 380), 8);

    let remotes_scroll = gtk::ScrolledWindow::new();
    remotes_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    remotes_scroll.set_vexpand(true);
    let remotes_list = gtk::ListBox::new();
    remotes_list.set_selection_mode(gtk::SelectionMode::None);
    remotes_scroll.set_child(Some(&remotes_list));
    outer.append(&remotes_scroll);

    let add_flathub = gtk::Button::with_label("Add Flathub");
    add_flathub.add_css_class("suggested-action");
    add_flathub.set_halign(gtk::Align::Start);
    add_flathub.set_margin_top(8);
    outer.append(&add_flathub);

    let add_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    add_row.set_margin_top(8);
    let name_entry = gtk::Entry::new();
    name_entry.set_placeholder_text(Some("Remote name"));
    let url_entry = gtk::Entry::new();
    url_entry.set_placeholder_text(Some("Repo URL (.flatpakrepo)"));
    url_entry.set_hexpand(true);
    let add_btn = gtk::Button::with_label("Add");
    add_btn.add_css_class("suggested-action");
    add_row.append(&name_entry);
    add_row.append(&url_entry);
    add_row.append(&add_btn);
    outer.append(&add_row);

    close_button(&outer, &dlg, 4);
    dlg.set_default_widget(Some(&add_btn));
    add_btn.set_sensitive(false);
    add_btn.set_tooltip_text(Some(
        "Name: letters, digits, '.', '_' or '-', starting with a letter or digit. \
         URL: https://, http://, ftp://, file:// or an absolute path, no spaces.",
    ));
    {
        // Weak: each entry owns this handler, and `add_btn`'s click
        // handler owns `Inner`, so strong captures here would keep the
        // whole closed dialog alive.
        let update_add = {
            let add_btn = add_btn.downgrade();
            let name_entry = name_entry.downgrade();
            let url_entry = url_entry.downgrade();
            move || {
                let (Some(add_btn), Some(name_entry), Some(url_entry)) =
                    (add_btn.upgrade(), name_entry.upgrade(), url_entry.upgrade())
                else {
                    return;
                };
                add_btn.set_sensitive(valid_new_remote(
                    name_entry.text().trim(),
                    url_entry.text().trim(),
                ));
            }
        };
        let update_for_url = update_add.clone();
        name_entry.connect_changed(move |_| update_add());
        url_entry.connect_changed(move |_| update_for_url());
    }

    let inner = Rc::new(Inner {
        dlg: dlg.downgrade(),
        system_session,
        guard,
        scope: scope.clone(),
        remotes_list,
        on_changed: Box::new(on_changed),
        refresh_seq: Cell::new(0),
    });

    let toggle_row = {
        let inner = inner.clone();
        let add_flathub_for_toggle = add_flathub.clone();
        let (toggle_row, _user_btn, _system_btn) = scope_toggle_row(&scope, move |new_scope| {
            refresh(&inner, &add_flathub_for_toggle);
            on_scope_changed(new_scope);
        });
        toggle_row
    };
    outer.append(&toggle_row);
    outer.reorder_child_after(&toggle_row, None::<&gtk::Widget>);

    {
        let inner = inner.clone();
        let add_flathub_for_refresh = add_flathub.clone();
        add_flathub.connect_clicked(move |_| {
            let Some(dlg) = dlg_of(&inner) else {
                return;
            };
            let inner2 = inner.clone();
            let add_flathub2 = add_flathub_for_refresh.clone();
            let commands = vec![format!("FLATPAK_REMOTE_ADD flathub {FLATHUB_URL}")];
            run_in_scope(&inner, &dlg, &commands, "Adding Flathub", move |_success| {
                refresh(&inner2, &add_flathub2);
                (inner2.on_changed)();
            });
        });
    }
    {
        let inner = inner.clone();
        let add_flathub_for_refresh = add_flathub.clone();
        add_btn.connect_clicked(move |_| {
            let name = name_entry.text().trim().to_string();
            let url = url_entry.text().trim().to_string();
            if !valid_new_remote(&name, &url) {
                return;
            }
            let Some(dlg) = dlg_of(&inner) else {
                return;
            };
            let inner2 = inner.clone();
            let add_flathub2 = add_flathub_for_refresh.clone();
            let commands = vec![format!("FLATPAK_REMOTE_ADD {name} {url}")];
            name_entry.set_text("");
            url_entry.set_text("");
            run_in_scope(&inner, &dlg, &commands, "Adding Remote", move |_success| {
                refresh(&inner2, &add_flathub2);
                (inner2.on_changed)();
            });
        });
    }

    refresh(&inner, &add_flathub);
    present_focused(&dlg, &add_flathub);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_remote_list_reads_name_and_url() {
        let output = "flathub\thttps://dl.flathub.org/repo/\tsystem\n";
        let remotes = parse_remote_list(output);
        assert_eq!(
            remotes,
            vec![FlatpakRemote {
                name: "flathub".into(),
                url: "https://dl.flathub.org/repo/".into()
            }]
        );
    }

    #[test]
    fn add_remote_form_rejects_names_and_urls_flatpak_would_misread() {
        assert!(valid_new_remote(
            "flathub",
            "https://dl.flathub.org/repo/flathub.flatpakrepo"
        ));
        assert!(!valid_new_remote("my remote", "https://example.org/repo"));
        assert!(!valid_new_remote("--from", "https://example.org/repo"));
        assert!(!valid_new_remote("ok", "not a url"));
        assert!(!valid_new_remote("", "https://example.org/repo"));
    }

    #[test]
    fn parse_remote_list_on_empty_output_is_empty() {
        assert!(parse_remote_list("").is_empty());
    }
}
