use gtk::prelude::*;
use std::{cell::RefCell, rc::Rc};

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

/// A search box for a [`modal_window`]: Esc clears it, and closes the window
/// once it is empty.
pub fn dialog_search_entry(dlg: &gtk::Window, placeholder: &str, label: &str) -> gtk::SearchEntry {
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(placeholder));
    search.update_property(&[gtk::accessible::Property::Label(label)]);
    // Weak: a handler on a child that owns its window would keep it alive.
    let dlg = dlg.downgrade();
    clear_on_escape(&search, move || {
        if let Some(dlg) = dlg.upgrade() {
            dlg.close();
        }
    });
    search
}

/// Makes Esc clear `search` while it has the focus, or run `when_empty`. A
/// focused search entry keeps Esc for its `stop-search` signal, so key
/// handlers on the window never see it.
pub fn clear_on_escape(search: &gtk::SearchEntry, when_empty: impl Fn() + 'static) {
    search.connect_stop_search(move |search| {
        if search.text().is_empty() {
            when_empty();
        } else {
            search.set_text("");
        }
    });
}

pub fn cancel_button_row(margin_top: i32) -> (gtk::Box, gtk::Button) {
    let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_box.set_halign(gtk::Align::End);
    btn_box.set_margin_top(margin_top);
    let cancel_btn = gtk::Button::with_label("Cancel");
    btn_box.append(&cancel_btn);
    (btn_box, cancel_btn)
}

/// One paragraph of a [`Confirm`] body.
pub enum Line<'a> {
    Text(&'a str),
    /// What the question is about: dim, selectable.
    Detail(&'a str),
}

/// A question with one action and a way out.
pub struct Confirm<'a> {
    pub title: &'a str,
    pub body: &'a [Line<'a>],
    pub action: &'a str,
    pub destructive: bool, // else the action is styled as suggested
}

/// The most room one [`Line::Detail`] takes before it scrolls.
const DETAIL_HEIGHT: i32 = 360;

/// Cancel is focused and default. `done` runs exactly once: after the window
/// is gone, or while it goes if something else destroyed it.
pub fn confirm(
    parent: Option<&gtk::Window>,
    ask: &Confirm,
    done: impl FnOnce(bool) + 'static,
) -> gtk::Window {
    let (dlg, outer) = modal_window(ask.title, parent, false, (440, -1), 10);
    for line in ask.body {
        let (text, detail) = match *line {
            Line::Text(text) => (text, false),
            Line::Detail(text) => (text, true),
        };
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        label.set_wrap(true);
        // Key fingerprints and file names can be one long word.
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        if detail {
            label.set_selectable(true);
            label.add_css_class("dim-label");
        }
        // A long list must not push the buttons off the screen. Only then: a
        // scroller is never lower than its scrollbar, more than a short line.
        if detail && label.measure(gtk::Orientation::Vertical, 400).1 > DETAIL_HEIGHT {
            let scroll = gtk::ScrolledWindow::new();
            scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
            scroll.set_propagate_natural_height(true);
            scroll.set_max_content_height(DETAIL_HEIGHT);
            scroll.set_child(Some(&label));
            outer.append(&scroll);
        } else {
            outer.append(&label);
        }
    }
    let (buttons, cancel_btn) = cancel_button_row(4);
    let action_btn = gtk::Button::with_label(ask.action);
    action_btn.add_css_class(if ask.destructive {
        "destructive-action"
    } else {
        "suggested-action"
    });
    buttons.append(&action_btn);
    outer.append(&buttons);
    dlg.set_default_widget(Some(&cancel_btn));

    // Every way out takes `done` first, so the signals that destroying the
    // window raises find nothing left to answer.
    let done = Rc::new(RefCell::new(Some(done)));
    // Weak: a handler holding its own window would keep it alive.
    let weak = dlg.downgrade();
    let answer = Rc::new(move |yes: bool| {
        let taken = done.borrow_mut().take();
        let Some(done) = taken else {
            return false;
        };
        if let Some(dlg) = weak.upgrade() {
            dlg.destroy();
        }
        done(yes);
        true
    });
    {
        let answer = answer.clone();
        cancel_btn.connect_clicked(move |_| {
            answer(false);
        });
    }
    {
        let answer = answer.clone();
        action_btn.connect_clicked(move |_| {
            answer(true);
        });
    }
    {
        let answer = answer.clone();
        dlg.connect_close_request(move |_| {
            if answer(false) {
                // Already destroyed: nothing is left for GTK to close.
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
    }
    dlg.connect_destroy(move |_| {
        answer(false);
    });

    present_focused(&dlg, &cancel_btn);
    dlg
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
#[cfg(feature = "appimage")]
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

#[cfg(test)]
mod confirm_tests {
    use super::*;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    fn button(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
        if let Some(found) = widget.downcast_ref::<gtk::Button>() {
            if found.label().as_deref() == Some(label) {
                return Some(found.clone());
            }
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            if let Some(found) = button(&widget, label) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }

    fn click(dlg: &gtk::Window, label: &str) {
        button(dlg.upcast_ref(), label)
            .unwrap_or_else(|| panic!("no {label} button"))
            .emit_clicked();
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn confirm_answers_exactly_once() {
        crate::ui::run_on_gtk_thread(|| {
            type WayOut = fn(&gtk::Window);
            let ways: [(&str, WayOut, bool); 4] = [
                ("action", |d| click(d, "Do it"), true),
                ("cancel", |d| click(d, "Cancel"), false),
                ("close", |d| d.close(), false),
                ("destroy", |d| d.destroy(), false),
            ];
            for (name, leave, expected) in ways {
                let answers = Rc::new(RefCell::new(Vec::new()));
                let seen = answers.clone();
                let gone = Rc::new(Cell::new(false));
                let window = Rc::new(glib::WeakRef::<gtk::Window>::new());
                let (at_answer, asked) = (gone.clone(), window.clone());
                let dlg = confirm(
                    None,
                    &Confirm {
                        title: "Sure?",
                        body: &[Line::Text("Message"), Line::Detail("detail")],
                        action: "Do it",
                        destructive: true,
                    },
                    move |yes| {
                        at_answer.set(asked.upgrade().is_none_or(|w| !w.is_visible()));
                        seen.borrow_mut().push(yes);
                    },
                );
                window.set(Some(&dlg));
                let cancel = button(dlg.upcast_ref(), "Cancel").expect("Cancel button");
                let cancel = cancel.upcast::<gtk::Widget>();
                assert_eq!(dlg.default_widget().as_ref(), Some(&cancel), "{name}");
                let focus = gtk::prelude::GtkWindowExt::focus(&dlg);
                assert_eq!(focus, Some(cancel), "{name}");
                assert!(answers.borrow().is_empty(), "{name}: answered early");
                let weak = dlg.downgrade();
                leave(&dlg);
                drop(dlg);
                assert_eq!(*answers.borrow(), [expected], "{name}");
                if name != "destroy" {
                    assert!(gone.get(), "{name}: answered with the window still up");
                }
                assert!(weak.upgrade().is_none(), "{name}: window kept alive");
            }
        });
    }

    /// A question about `line`, once it has its size on screen.
    fn ask_about(line: Line) -> gtk::Window {
        let ask = Confirm {
            title: "Sure?",
            body: &[Line::Text("Message"), line],
            action: "Do it",
            destructive: true,
        };
        let dlg = confirm(None, &ask, |_| {});
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while dlg.height() == 0 {
            assert!(Instant::now() < deadline, "the question never got a size");
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        dlg
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn long_details_leave_the_buttons_on_screen() {
        crate::ui::run_on_gtk_thread(|| {
            let kernels: Vec<String> = (0..60).map(|i| format!("6.1.{i}_1")).collect();
            let dlg = ask_about(Line::Detail(&kernels.join("\n")));
            assert!(dlg.height() <= 600, "{} high", dlg.height());
            let action = button(dlg.upcast_ref(), "Do it").expect("action button");
            let bounds = action.compute_bounds(&dlg).expect("button in the window");
            assert!(bounds.height() > 0.0);
            assert!(
                bounds.y() + bounds.height() <= dlg.height() as f32,
                "{bounds:?} in {}",
                dlg.height()
            );
            dlg.destroy();

            // Details that fit take exactly the room of a plain paragraph.
            let url = format!("https://example.org/{}", "long-path/".repeat(20));
            for detail in ["6.1.1_1", "6.1.1_1\n6.1.2_1\n6.1.3_1", &url] {
                let plain = ask_about(Line::Text(detail));
                let dlg = ask_about(Line::Detail(detail));
                assert_eq!(dlg.height(), plain.height(), "{detail}");
                assert_eq!(dlg.width(), plain.width(), "{detail}");
                plain.destroy();
                dlg.destroy();
            }
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn an_unbroken_word_does_not_widen_the_question() {
        crate::ui::run_on_gtk_thread(|| {
            let short = ask_about(Line::Detail("abc"));
            let long = ask_about(Line::Detail(&"a".repeat(200)));
            assert_eq!(long.width(), short.width());
            short.destroy();
            long.destroy();
        });
    }
}

#[cfg(test)]
mod search_entry_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn escape_clears_a_dialog_search_then_closes() {
        crate::ui::run_on_gtk_thread(|| {
            let (dlg, outer) = modal_window("Search", None, false, (300, -1), 0);
            let search = dialog_search_entry(&dlg, "Find…", "Find things");
            outer.append(&search);
            let closes = Rc::new(Cell::new(0));
            let seen = closes.clone();
            dlg.connect_close_request(move |_| {
                seen.set(seen.get() + 1);
                glib::Propagation::Proceed
            });
            let queries = Rc::new(RefCell::new(Vec::new()));
            let seen = queries.clone();
            search.connect_search_changed(move |s| seen.borrow_mut().push(s.text().to_string()));
            present_focused(&dlg, &search);

            search.set_text("abc");
            search.emit_by_name::<()>("stop-search", &[]);
            assert_eq!(search.text(), "");
            assert!(dlg.is_visible());
            assert_eq!(closes.get(), 0);
            // At once, not after the typing delay: the full list comes back.
            assert_eq!(queries.borrow().last().map(String::as_str), Some(""));

            search.emit_by_name::<()>("stop-search", &[]);
            assert_eq!(closes.get(), 1);
            assert!(!dlg.is_visible());
        });
    }
}
