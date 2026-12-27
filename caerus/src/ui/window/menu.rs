// SPDX-License-Identifier: GPL-3.0-or-later

use super::about::show_about_dialog;
use super::WindowState;
use crate::ui::theme::{self, BuiltinTheme, ColorScheme};
use gtk::prelude::*;
use std::rc::Rc;

fn flat_menu_button(label: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.set_has_frame(false);
    if let Some(l) = btn.child().and_downcast::<gtk::Label>() {
        l.set_xalign(0.0);
    }
    btn
}

fn menu_page_header(stack: &gtk::Stack, title: &str) -> gtk::Box {
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let back = gtk::Button::with_label("\u{2039}");
    back.update_property(&[gtk::accessible::Property::Label("Back to main menu")]);
    back.set_has_frame(false);
    {
        let stack = stack.clone();
        back.connect_clicked(move |_| stack.set_visible_child_name("root"));
    }
    let title_label = gtk::Label::new(Some(title));
    title_label.add_css_class("heading");
    title_label.set_xalign(0.0);
    title_label.set_hexpand(true);
    header.append(&back);
    header.append(&title_label);
    header
}

fn switch_row_with(switch: &gtk::Switch, label: &str, accel: Option<&str>) -> gtk::Box {
    switch.update_property(&[gtk::accessible::Property::Label(label)]);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.set_margin_start(8);
    row.set_margin_end(8);
    row.set_margin_top(3);
    row.set_margin_bottom(3);

    let l = gtk::Label::new(Some(label));
    l.set_xalign(0.0);
    l.set_hexpand(true);
    row.append(&l);

    if let Some(accel) = accel {
        let kbd = gtk::Label::new(Some(accel));
        kbd.add_css_class("keycap");
        row.append(&kbd);
    }

    switch.set_valign(gtk::Align::Center);
    row.append(switch);
    row
}

fn switch_row(label: &str, accel: Option<&str>) -> (gtk::Box, gtk::Switch) {
    let switch = gtk::Switch::new();
    let row = switch_row_with(&switch, label, accel);
    (row, switch)
}

/// A settings row backed by a `gtk::DropDown` over a small enumerable choice
/// (color scheme, theme): the caller supplies the option labels, the
/// currently-selected index, and what to do when a new index is picked.
fn appearance_dropdown(
    label: &str,
    tooltip: &str,
    labels: &[&str],
    selected: u32,
    on_change: impl Fn(u32) + 'static,
) -> gtk::Box {
    let dropdown = gtk::DropDown::from_strings(labels);
    dropdown.set_selected(selected);
    dropdown.set_tooltip_text(Some(tooltip));
    dropdown.connect_selected_notify(move |dd| on_change(dd.selected()));
    dropdown_row(label, &dropdown)
}

fn apply_appearance(state: &WindowState) {
    theme::apply(
        state.color_scheme.get(),
        state.theme.get(),
        state.desktop_accent.get(),
    );
}

fn dropdown_row(label: &str, dropdown: &gtk::DropDown) -> gtk::Box {
    dropdown.update_property(&[gtk::accessible::Property::Label(label)]);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.set_margin_start(8);
    row.set_margin_end(8);
    row.set_margin_top(3);
    row.set_margin_bottom(3);
    let l = gtk::Label::new(Some(label));
    l.set_xalign(0.0);
    l.set_hexpand(true);
    row.append(&l);
    dropdown.set_valign(gtk::Align::Center);
    row.append(dropdown);
    row
}

pub(super) fn populate_menu_popover(state: &Rc<WindowState>) {
    let stack = &state.header.menu_stack;
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);

    let popover = gtk::Popover::new();
    popover.set_child(Some(stack));
    state.header.menu_button.set_popover(Some(&popover));

    {
        let stack = stack.clone();
        popover.connect_closed(move |_| stack.set_visible_child_name("root"));
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 2);
    root.set_width_request(230);

    let nav_row = |label: &str, target: &'static str| -> gtk::Button {
        let btn = gtk::Button::new();
        btn.set_has_frame(false);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let l = gtk::Label::new(Some(label));
        l.set_xalign(0.0);
        l.set_hexpand(true);
        let chevron = gtk::Label::new(Some("\u{25b8}"));
        chevron.add_css_class("dim-label");
        row.append(&l);
        row.append(&chevron);
        btn.set_child(Some(&row));
        let stack = stack.clone();
        btn.connect_clicked(move |_| stack.set_visible_child_name(target));
        btn
    };

    root.append(&nav_row("View", "view"));
    root.append(&nav_row("Settings", "settings"));
    root.append(&nav_row("Keyboard Shortcuts", "shortcuts"));
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    let btn_about = flat_menu_button("About Caerus");
    {
        let window = state.window.clone();
        let popover = popover.clone();
        btn_about.connect_clicked(move |_| {
            popover.popdown();
            show_about_dialog(&window);
        });
    }
    root.append(&btn_about);
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    let btn_quit = gtk::Button::new();
    btn_quit.set_has_frame(false);
    {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let l = gtk::Label::new(Some("Quit"));
        l.set_xalign(0.0);
        l.set_hexpand(true);
        let kbd = gtk::Label::new(Some("Ctrl+Q"));
        kbd.add_css_class("keycap");
        row.append(&l);
        row.append(&kbd);
        btn_quit.set_child(Some(&row));
    }
    {
        let window = state.window.clone();
        btn_quit.connect_clicked(move |_| window.close());
    }
    root.append(&btn_quit);
    stack.add_named(&root, Some("root"));

    let view = gtk::Box::new(gtk::Orientation::Vertical, 2);
    view.set_width_request(250);
    view.append(&menu_page_header(stack, "View"));

    let (stale_row, sw_stale) = switch_row("Stale Repositories", None);
    stale_row.set_tooltip_text(Some(
        "Show repositories that installed packages came from but that are no longer \
         configured in xbps.d",
    ));
    sw_stale.set_active(state.sidebar.show_stale_repositories());
    {
        let weak = Rc::downgrade(state);
        sw_stale.connect_active_notify(move |sw| {
            let Some(state) = weak.upgrade() else { return };
            state.sidebar.set_show_stale_repositories(sw.is_active());
        });
    }
    view.append(&stale_row);

    view.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let (detail_row, sw_detail) = switch_row("Detail Pane", None);
    state
        .header
        .btn_toggle_detail_pane
        .bind_property("active", &sw_detail, "active")
        .bidirectional()
        .sync_create()
        .build();
    view.append(&detail_row);

    let (status_row, sw_status) = switch_row("Status Bar", None);
    state
        .status_bar
        .bind_property("visible", &sw_status, "active")
        .bidirectional()
        .sync_create()
        .build();
    view.append(&status_row);
    let (discover_row, sw_discover) = switch_row("Show Discover", None);
    state
        .workflows
        .discover_button
        .bind_property("visible", &sw_discover, "active")
        .bidirectional()
        .sync_create()
        .build();
    view.append(&discover_row);
    stack.add_named(&view, Some("view"));

    let settings = gtk::Box::new(gtk::Orientation::Vertical, 2);
    settings.set_width_request(290);
    settings.append(&menu_page_header(stack, "Settings"));

    let (sync_row, sw_sync) = switch_row("Sync repositories at launch", None);
    sync_row.set_tooltip_text(Some(
        "When enabled, Caerus syncs repository indexes (a privileged action, prompting for \
         your password) automatically every time it starts. Disable this to skip that prompt \
         at launch — you can still sync manually any time via the refresh button.",
    ));
    sw_sync.set_active(state.sync_at_launch.get());
    {
        let weak = Rc::downgrade(state);
        sw_sync.connect_active_notify(move |sw| {
            let Some(state) = weak.upgrade() else { return };
            state.sync_at_launch.set(sw.is_active());
        });
    }
    settings.append(&sync_row);

    let (search_row, sw_search) = switch_row("Search names only by default", None);
    search_row.set_tooltip_text(Some(
        "Controls what the name-only search toggle starts as the next time \
         Caerus launches — doesn't change the current session's search mode.",
    ));
    sw_search.set_active(state.search_name_only_default.get());
    {
        let weak = Rc::downgrade(state);
        sw_search.connect_active_notify(move |sw| {
            let Some(state) = weak.upgrade() else { return };
            state.search_name_only_default.set(sw.is_active());
        });
    }
    settings.append(&search_row);

    let (auto_close_row, sw_auto_close) =
        switch_row("Close dialogs automatically on success", None);
    auto_close_row.set_tooltip_text(Some(
        "When enabled, progress dialogs (install, upgrade, remove, purge, \u{2026}) close \
         themselves as soon as they finish successfully, instead of waiting for you to click \
         Close. Dialogs that finish with errors always stay open.",
    ));
    sw_auto_close.set_active(state.auto_close_on_success.get());
    {
        let weak = Rc::downgrade(state);
        sw_auto_close.connect_active_notify(move |sw| {
            let Some(state) = weak.upgrade() else { return };
            let enabled = sw.is_active();
            state.auto_close_on_success.set(enabled);
            crate::ui::apply_dialog::set_auto_close_on_success(enabled);
        });
    }
    settings.append(&auto_close_row);

    settings.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let appearance = gtk::Label::new(Some("Appearance"));
    appearance.add_css_class("section-header");
    appearance.set_xalign(0.0);
    appearance.set_margin_start(8);
    settings.append(&appearance);
    if theme::BUILTIN_THEME_SUPPORTED {
        let labels: Vec<&str> = BuiltinTheme::ALL.iter().map(|t| t.label()).collect();
        let weak = Rc::downgrade(state);
        settings.append(&appearance_dropdown(
            "Theme",
            "System keeps the desktop's GTK theme. Caerus replaces it with a built-in \
             green theme.",
            &labels,
            state.theme.get().index(),
            move |index| {
                let Some(state) = weak.upgrade() else { return };
                state.theme.set(BuiltinTheme::from_index(index));
                apply_appearance(&state);
            },
        ));
        let (accent_row, sw_accent) = switch_row("Use desktop accent colour", None);
        accent_row.set_tooltip_text(Some(
            "With the Caerus theme, take the accent colour from the desktop (your GTK 4 \
             colours or the system accent setting) instead of the built-in green. Colours \
             that would be hard to read are adjusted or ignored.",
        ));
        sw_accent.set_active(state.desktop_accent.get());
        let weak = Rc::downgrade(state);
        sw_accent.connect_active_notify(move |sw| {
            let Some(state) = weak.upgrade() else { return };
            state.desktop_accent.set(sw.is_active());
            apply_appearance(&state);
        });
        settings.append(&accent_row);
    }
    {
        let labels: Vec<&str> = ColorScheme::ALL.iter().map(|s| s.label()).collect();
        let weak = Rc::downgrade(state);
        settings.append(&appearance_dropdown(
            "Color scheme",
            "System follows the desktop's light or dark preference.",
            &labels,
            state.color_scheme.get().index(),
            move |index| {
                let Some(state) = weak.upgrade() else { return };
                state.color_scheme.set(ColorScheme::from_index(index));
                apply_appearance(&state);
            },
        ));
    }
    stack.add_named(&settings, Some("settings"));

    let shortcuts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    shortcuts.set_width_request(260);
    shortcuts.append(&menu_page_header(stack, "Keyboard Shortcuts"));

    let essentials: &[(&str, &str)] = &[
        ("Search", "Ctrl+F"),
        ("Reload Package List", "F5"),
        ("Select All", "Ctrl+A"),
        ("Show package filters", "F9"),
        ("Settings", "Ctrl+,"),
        ("Quit", "Ctrl+Q"),
    ];
    for (desc, key) in essentials {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_margin_start(8);
        row.set_margin_end(8);
        row.set_margin_top(2);
        row.set_margin_bottom(2);
        let l = gtk::Label::new(Some(desc));
        l.set_xalign(0.0);
        l.set_hexpand(true);
        let kbd = gtk::Label::new(Some(key));
        kbd.add_css_class("keycap");
        row.append(&l);
        row.append(&kbd);
        shortcuts.append(&row);
    }
    let caption = gtk::Label::new(Some("Essentials only — press Ctrl+? for the full overlay"));
    caption.add_css_class("dim-label");
    caption.set_margin_top(4);
    shortcuts.append(&caption);
    stack.add_named(&shortcuts, Some("shortcuts"));
}
