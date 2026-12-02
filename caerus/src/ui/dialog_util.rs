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
    let dlg = dlg.clone();
    close_btn.connect_clicked(move |_| dlg.destroy());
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

/// Runs `work` on a worker thread and hands its result to `on_done` back
/// on the main thread. `on_done` always runs exactly once: if the thread
/// can't be started, or panics (dropping its sender without a reply), it
/// gets `Err` instead of being skipped. Callers typically disable a button
/// until `on_done` runs, so a skipped completion would leave it disabled
/// forever.
pub fn run_async<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(Result<T, String>) + 'static,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    // `Builder::spawn`, not `thread::spawn`: this runs on GTK callbacks,
    // where a panic from OS thread-creation refusal would unwind across
    // the C call boundary.
    if std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(work());
        })
        .is_err()
    {
        on_done(Err("could not start a worker thread".to_string()));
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

/// A resizable text column whose cells are `label_cell`s filled by `bind`.
#[cfg(any(feature = "flatpak", feature = "appimage"))]
pub fn text_column(title: &str, bind: impl Fn(&gtk::ListItem) + 'static) -> gtk::ColumnViewColumn {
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

/// Sets the text of a `label_cell`.
#[cfg(any(feature = "flatpak", feature = "appimage"))]
pub fn set_label_text(item: &gtk::ListItem, text: &str) {
    if let Some(label) = item.child().and_downcast::<gtk::Label>() {
        label.set_text(text);
    }
}
