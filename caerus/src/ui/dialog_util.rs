use gtk::prelude::*;

pub fn modal_window(
    title: &str,
    parent: Option<&gtk::Window>,
    resizable: bool,
    default_size: (i32, i32),
    spacing: i32,
) -> (gtk::Window, gtk::Box) {
    #[cfg(feature = "adwaita")]
    let adw_dlg = adw::Window::new();
    #[cfg(feature = "adwaita")]
    let dlg: gtk::Window = adw_dlg.clone().upcast();
    #[cfg(not(feature = "adwaita"))]
    let dlg = gtk::Window::new();
    dlg.set_title(Some(title));
    dlg.add_css_class("utility-dialog");
    crate::ui::theme::style_toplevel(&dlg);
    if let Some(p) = parent {
        dlg.set_transient_for(Some(p));
    }
    dlg.set_modal(true);
    dlg.set_resizable(resizable);
    dlg.set_default_size(default_size.0, default_size.1);

    let outer = gtk::Box::new(gtk::Orientation::Vertical, spacing);
    outer.add_css_class("utility-dialog-content");
    outer.set_margin_start(20);
    outer.set_margin_end(20);
    outer.set_margin_top(20);
    outer.set_margin_bottom(20);
    #[cfg(feature = "adwaita")]
    {
        // AdwWindow owns its chrome and does not support GtkWindow:child or
        // GtkWindow:titlebar. Its content must contain the toolbar view.
        use adw::prelude::AdwWindowExt;

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&outer));
        adw_dlg.set_content(Some(&toolbar));
    }
    #[cfg(not(feature = "adwaita"))]
    {
        dlg.set_titlebar(Some(&gtk::HeaderBar::new()));
        dlg.set_child(Some(&outer));
    }

    let key = gtk::EventControllerKey::new();
    let dlg_weak = dlg.downgrade();
    key.connect_key_pressed(move |_, keyval, _keycode, _state| {
        if keyval == gtk::gdk::Key::Escape {
            if let Some(d) = dlg_weak.upgrade() {
                d.close();
            }
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    dlg.add_controller(key);

    (dlg, outer)
}

pub fn text_list_row(text: &str, wrap: bool) -> gtk::ListBoxRow {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l.set_selectable(true);
    l.set_wrap(wrap);
    l.set_margin_start(8);
    l.set_margin_top(4);
    l.set_margin_bottom(4);
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&l));
    row
}

pub fn close_button(outer: &gtk::Box, dlg: &gtk::Window, margin_top: i32) -> gtk::Button {
    let close_btn = gtk::Button::with_label("Close");
    close_btn.set_halign(gtk::Align::End);
    close_btn.set_margin_top(margin_top);
    outer.append(&close_btn);
    // Weak: a handler on a child that owns its window would keep it alive.
    let dlg = dlg.downgrade();
    close_btn.connect_clicked(move |_| {
        if let Some(dlg) = dlg.upgrade() {
            dlg.destroy();
        }
    });
    close_btn
}

pub fn cancel_button_row(margin_top: i32) -> (gtk::Box, gtk::Button) {
    let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_box.set_halign(gtk::Align::End);
    btn_box.set_margin_top(margin_top);
    let cancel_btn = gtk::Button::with_label("Cancel");
    btn_box.append(&cancel_btn);
    (btn_box, cancel_btn)
}

pub fn count_pill() -> gtk::Label {
    let l = gtk::Label::new(None);
    l.add_css_class("count-pill");
    l.set_visible(false);
    l.set_valign(gtk::Align::Center);
    l
}

pub fn set_count(pill: &gtk::Label, count: Option<usize>) {
    match count {
        Some(n) => {
            pill.set_text(&n.to_string());
            pill.set_visible(true);
        }
        None => pill.set_visible(false),
    }
}

pub fn present_focused(dlg: &gtk::Window, widget: &impl IsA<gtk::Widget>) {
    dlg.present();
    widget.grab_focus();
}

#[track_caller]
pub fn expect_item_child<T: IsA<gtk::Widget>>(item: &gtk::ListItem) -> Option<T> {
    let child = item.child().and_downcast::<T>();
    if child.is_none() {
        eprintln!(
            "caerus: expected {} child at {}",
            std::any::type_name::<T>(),
            std::panic::Location::caller()
        );
    }
    child
}

#[cfg(test)]
thread_local! {
    /// Tests only: make `run_async` behave as if no thread could be started.
    static TEST_REFUSE_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    static UNFINISHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Held while something that must not be cut off runs: closing the window
/// asks first.
pub struct Unfinished(());

impl Unfinished {
    #[cfg(any(feature = "appimage", test))]
    pub fn begin() -> Self {
        UNFINISHED.with(|count| count.set(count.get() + 1));
        Self(())
    }

    pub fn any() -> bool {
        UNFINISHED.with(std::cell::Cell::get) > 0
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        UNFINISHED.with(|count| count.set(count.get() - 1));
    }
}

/// `run_async` for work that changes files, see `Unfinished`.
#[cfg(any(feature = "appimage", test))]
pub fn run_async_unfinished<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(Result<T, String>) + 'static,
) {
    let unfinished = Unfinished::begin();
    run_async(work, move |result| {
        drop(unfinished);
        on_done(result);
    });
}

/// Runs `work` on a worker thread and hands its result to `on_done` back
/// on the main thread. `on_done` always runs exactly once: if the thread
/// can't be started, or panics (dropping its sender without a reply), it
/// gets `Err` instead of being skipped. Callers typically disable a button
/// until `on_done` runs, so a skipped completion would leave it disabled
/// forever. `on_done` is never called before `run_async` returns, so the
/// caller may hold borrows while calling it.
pub fn run_async<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(Result<T, String>) + 'static,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    // `Builder::spawn`, not `thread::spawn`: this runs on GTK callbacks,
    // where a panic from OS thread-creation refusal would unwind across
    // the C call boundary.
    #[cfg(test)]
    let spawn_refused = TEST_REFUSE_SPAWN.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let spawn_refused = false;
    if spawn_refused
        || std::thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(work());
            })
            .is_err()
    {
        // From the main loop, never inline: the caller may still hold a
        // `RefCell` borrow (or other state) that `on_done` takes again.
        glib::idle_add_local_once(move || {
            on_done(Err("could not start a worker thread".to_string()));
        });
        return;
    }
    let mut on_done = Some(on_done);
    glib::source::timeout_add_local(std::time::Duration::from_millis(15), move || {
        let result = match rx.try_recv() {
            Ok(result) => Ok(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the worker thread stopped unexpectedly".to_string())
            }
        };
        if let Some(on_done) = on_done.take() {
            on_done(result);
        }
        glib::ControlFlow::Break
    });
}

/// Runs `cmd` to completion off the main thread (`run_async`).
pub fn run_command_async(
    mut cmd: std::process::Command,
    on_done: impl FnOnce(Result<std::process::Output, String>) + 'static,
) {
    run_async(
        move || cmd.output().map_err(|e| e.to_string()),
        move |result| on_done(result.and_then(|output| output)),
    );
}

/// A cell holding one left-aligned, ellipsized label.
pub fn label_cell(item: &gtk::ListItem) {
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    item.set_child(Some(&label));
}

#[cfg(test)]
mod run_async_tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_refused_thread_reports_the_error_from_the_main_loop_not_inline() {
        crate::ui::run_on_gtk_thread(|| {
            let context = glib::MainContext::default();
            TEST_REFUSE_SPAWN.with(|c| c.set(true));
            let borrowed = Rc::new(RefCell::new(0));
            let seen = Rc::new(RefCell::new(None));
            {
                // The caller holds a mutable borrow, as theme.rs does with its state.
                let _held = borrowed.borrow_mut();
                let (b, s) = (borrowed.clone(), seen.clone());
                run_async(
                    || 1,
                    move |r| {
                        *b.borrow_mut() += 1; // would panic if run inline
                        *s.borrow_mut() = Some(r.is_err());
                    },
                );
                assert!(seen.borrow().is_none(), "completion ran inline");
            }
            TEST_REFUSE_SPAWN.with(|c| c.set(false));
            for _ in 0..100 {
                if seen.borrow().is_some() {
                    break;
                }
                context.iteration(false);
            }
            assert_eq!(*seen.borrow(), Some(true));
            assert_eq!(*borrowed.borrow(), 1);
        });
    }
}
