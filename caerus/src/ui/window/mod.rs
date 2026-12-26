// SPDX-License-Identifier: GPL-3.0-or-later

use crate::backend::package::{Package, PkgMark, PkgState};
use crate::backend::package_store::PackageStore;
use crate::backend::transaction::Transaction;
use crate::backend::transaction_preview::PreviewOp;
use crate::ui::apply_confirm;
use crate::ui::apply_dialog;
use crate::ui::detail_pane::DetailPane;
use crate::ui::dialog_util::Unfinished;
use crate::ui::filter_sidebar::FilterSidebar;
use crate::ui::package_list::PackageList;
use crate::ui::theme::{self, BuiltinTheme, ColorScheme};
use crate::ui::updates_page::UpgradeRequest;
use gio::prelude::*;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

struct WindowState {
    window: gtk::ApplicationWindow,
    store: PackageStore,
    session: Transaction,
    session_dyn: Rc<dyn crate::backend::session::Session>,
    sidebar: FilterSidebar,
    pkg_list: PackageList,
    detail_pane: DetailPane,
    header: gtk::HeaderBar,
    root_box: gtk::Box,
    filters_button: gtk::MenuButton,
    repositories_button: gtk::MenuButton,
    filter_row: gtk::Box,
    right_paned: gtk::Paned,
    desktop_tools: gtk::Box,
    btn_toggle_sidebar: gtk::ToggleButton,
    detail_page: gtk::Box,
    workflows: crate::ui::workflows::Workflows,
    pending_bar: gtk::Box,
    pending_label: gtk::Label,
    narrow: std::cell::Cell<bool>,
    wide_header_min: std::cell::Cell<i32>,

    spinner: gtk::Spinner,
    btn_update: gtk::Button,
    btn_reload: gtk::Button,
    btn_mark_upgrades: gtk::Button,
    btn_unmark_all: gtk::Button,
    btn_apply: gtk::Button,
    apply_count_pill: gtk::Label,
    menu_button: gtk::MenuButton,
    menu_stack: gtk::Stack,
    btn_toggle_detail_pane: gtk::ToggleButton,
    status_bar: gtk::Box,
    search_entry: gtk::SearchEntry,
    btn_search_name_only: gtk::ToggleButton,
    status_label: gtk::Label,

    #[cfg(feature = "adwaita")]
    toast_overlay: adw::ToastOverlay,
    #[cfg(not(feature = "adwaita"))]
    toasts: crate::ui::toast::ToastHost,

    selected_pkg: RefCell<Option<Package>>,

    sync_at_launch: std::cell::Cell<bool>,

    search_name_only_default: std::cell::Cell<bool>,
    auto_close_on_success: std::cell::Cell<bool>,
    color_scheme: Cell<ColorScheme>,
    theme: Cell<BuiltinTheme>,
    desktop_accent: Cell<bool>,
    flatpak_scope: Rc<Cell<crate::backend::flatpak_session::FlatpakScope>>,
    action_busy: Cell<bool>,
    /// A repository SYNC is in flight. Marks stay editable, but nothing may
    /// preview or run a transaction against the index it is about to replace.
    syncing: Cell<bool>,
    /// Debounce state for package database changes made outside Caerus.
    db_changes: crate::backend::db_watch::ChangeTracker,
    /// The Pending Changes review dialog is open; an external reload waits.
    review_open: Cell<bool>,
    review_dialog: RefCell<Option<glib::WeakRef<gtk::Window>>>,
    db_watch: RefCell<Option<crate::backend::db_watch::DbWatch>>,
}

struct WindowGeometry {
    width: i32,
    height: i32,
    sync_at_launch: bool,
    search_name_only_default: bool,
    section_expanded: [bool; 4],
    section_visible: [bool; 4],
    detail_pane_visible: bool,
    status_bar_visible: bool,
    stale_repos_visible: bool,
    auto_close_on_success: bool,
    discovery_visible: bool,
    color_scheme: ColorScheme,
    theme: BuiltinTheme,
    desktop_accent: bool,
    flatpak_scope: crate::backend::flatpak_session::FlatpakScope,
}

const SECTION_KEYS: [&str; 4] = ["filters", "repositories", "maintenance", "tools"];

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            width: 1240,
            height: 820,
            sync_at_launch: false,
            search_name_only_default: false,
            section_expanded: [true; 4],
            section_visible: [true; 4],
            detail_pane_visible: true,
            status_bar_visible: true,
            stale_repos_visible: true,
            auto_close_on_success: false,
            discovery_visible: true,
            color_scheme: ColorScheme::System,
            theme: BuiltinTheme::System,
            desktop_accent: true,
            flatpak_scope: crate::backend::flatpak_session::FlatpakScope::User,
        }
    }
}

const VERTICAL_PANEL_DETAIL_WIDTH: i32 = 334;

fn set_right_paned_position(right_paned: &gtk::Paned, available_width_hint: i32) {
    // A surface resize arrives before the paned gets its new allocation.
    // Use the new content width instead of the previous narrow allocation.
    right_paned.set_position((available_width_hint - VERTICAL_PANEL_DETAIL_WIDTH).max(200));
    // GTK shifts and clamps that position when the allocation changes, so
    // correct it against the actual width afterwards. Behind another page the
    // paned gets no allocation until it is shown: wait for that.
    if right_paned.is_mapped() {
        correct_right_paned_position(right_paned);
        return;
    }
    let handler = Rc::new(Cell::new(None));
    let id = right_paned.connect_map({
        let handler = handler.clone();
        move |paned| {
            if let Some(id) = handler.take() {
                paned.disconnect(id);
                correct_right_paned_position(paned);
            }
        }
    });
    handler.set(Some(id));
}

/// Wait one layout frame, then place the divider and stop ticking.
fn correct_right_paned_position(right_paned: &gtk::Paned) {
    let allocated_once = Cell::new(false);
    right_paned.add_tick_callback(move |paned, _| {
        if !allocated_once.replace(true) {
            return glib::ControlFlow::Continue;
        }
        paned.set_position((paned.width() - VERTICAL_PANEL_DETAIL_WIDTH).max(200));
        glib::ControlFlow::Break
    });
}

fn state_file_path() -> Option<std::path::PathBuf> {
    crate::backend::user_dirs::config_file("window-state.conf")
}

impl WindowGeometry {
    fn load() -> Self {
        let mut geometry = Self::default();
        let Some(path) = state_file_path() else {
            return geometry;
        };
        let Ok(contents) = std::fs::read_to_string(&path) else {
            return geometry;
        };
        geometry.apply_contents(&contents);
        geometry
    }

    /// Parse `key=value` lines over the current values. Unknown keys and
    /// unparsable values are skipped, so old and new files both load.
    fn apply_contents(&mut self, contents: &str) {
        let geometry = self;
        for line in contents.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "color_scheme" => {
                    if let Some(scheme) = ColorScheme::parse(value) {
                        geometry.color_scheme = scheme;
                    }
                    continue;
                }
                "theme" => {
                    if let Some(theme) = BuiltinTheme::parse(value) {
                        geometry.theme = theme;
                    }
                    continue;
                }
                "desktop_accent" => {
                    if let Ok(b) = value.parse::<i32>() {
                        geometry.desktop_accent = b != 0;
                    }
                    continue;
                }
                "flatpak_scope" => {
                    if let Some(scope) = crate::backend::flatpak_session::FlatpakScope::parse(value)
                    {
                        geometry.flatpak_scope = scope;
                    }
                    continue;
                }
                "discovery_visible"
                | "sync_at_launch"
                | "search_name_only_default"
                | "auto_close_on_success" => {
                    if let Ok(b) = value.parse::<i32>().map(|b| b != 0) {
                        match key {
                            "discovery_visible" => geometry.discovery_visible = b,
                            "sync_at_launch" => geometry.sync_at_launch = b,
                            "search_name_only_default" => geometry.search_name_only_default = b,
                            "auto_close_on_success" => geometry.auto_close_on_success = b,
                            _ => unreachable!(),
                        }
                    }
                    continue;
                }
                "width" | "height" => {
                    if let Ok(n) = value.parse::<i32>() {
                        if n > 0 {
                            match key {
                                "width" => geometry.width = n,
                                "height" => geometry.height = n,
                                _ => unreachable!(),
                            }
                        }
                    }
                    continue;
                }
                _ => {}
            }
            if let Ok(b) = value.parse::<i32>().map(|b| b != 0) {
                if let Some(name) = key.strip_prefix("expanded_") {
                    if let Some(i) = SECTION_KEYS.iter().position(|k| *k == name) {
                        geometry.section_expanded[i] = b;
                        continue;
                    }
                }
                if let Some(name) = key.strip_prefix("visible_") {
                    if let Some(i) = SECTION_KEYS.iter().position(|k| *k == name) {
                        geometry.section_visible[i] = b;
                        continue;
                    }
                    match name {
                        "detail_pane" => geometry.detail_pane_visible = b,
                        "status_bar" => geometry.status_bar_visible = b,
                        "stale_repos" => geometry.stale_repos_visible = b,
                        _ => {}
                    }
                }
            }
        }
    }

    fn contents(&self) -> String {
        let mut contents = format!(
            "width={}\nheight={}\nsync_at_launch={}\nsearch_name_only_default={}\nauto_close_on_success={}\n",
            self.width,
            self.height,
            i32::from(self.sync_at_launch),
            i32::from(self.search_name_only_default),
            i32::from(self.auto_close_on_success)
        );
        contents.push_str(&format!(
            "discovery_visible={}\n",
            i32::from(self.discovery_visible)
        ));
        for (i, key) in SECTION_KEYS.iter().enumerate() {
            contents.push_str(&format!(
                "expanded_{key}={}\nvisible_{key}={}\n",
                i32::from(self.section_expanded[i]),
                i32::from(self.section_visible[i])
            ));
        }
        contents.push_str(&format!(
            "visible_detail_pane={}\nvisible_status_bar={}\nvisible_stale_repos={}\n",
            i32::from(self.detail_pane_visible),
            i32::from(self.status_bar_visible),
            i32::from(self.stale_repos_visible)
        ));
        contents.push_str(&format!(
            "color_scheme={}\ntheme={}\ndesktop_accent={}\n",
            self.color_scheme.key(),
            self.theme.key(),
            i32::from(self.desktop_accent)
        ));
        contents.push_str(&format!("flatpak_scope={}\n", self.flatpak_scope.key()));
        contents
    }

    fn save(&self) {
        crate::backend::user_dirs::save_setting(state_file_path(), &self.contents());
    }
}

pub fn build_window(app: &gtk::Application) -> gtk::ApplicationWindow {
    // Taken before the initial package load starts, so a database write
    // after that snapshot is recognised once the monitor is attached.
    let snapshot_started = std::time::SystemTime::now();
    let state = build_window_state(app, WindowGeometry::load(), PackageStore::new(), true);
    start_db_watch(&state, snapshot_started);
    let window = state.window.clone();
    let handler = Rc::new(Cell::new(None));
    let connection = handler.clone();
    let id = app.connect_window_removed(move |app, removed| {
        if removed == state.window.upcast_ref::<gtk::Window>() {
            if let Some(id) = connection.take() {
                app.disconnect(id);
            }
        }
    });
    handler.set(Some(id));
    window
}

fn build_window_state(
    app: &gtk::Application,
    geometry: WindowGeometry,
    store: PackageStore,
    load_packages: bool,
) -> Rc<WindowState> {
    let window = gtk::ApplicationWindow::new(app);
    window.set_title(Some("Caerus"));
    window.set_default_size(geometry.width, geometry.height);

    install_css(&window);
    theme::apply(
        geometry.color_scheme,
        geometry.theme,
        geometry.desktop_accent,
    );
    theme::style_toplevel(&window);
    ensure_icon_theme_fallback(&window);

    let header = gtk::HeaderBar::new();

    let btn_toggle_sidebar = gtk::ToggleButton::new();
    btn_toggle_sidebar.set_icon_name("sidebar-show-symbolic");
    btn_toggle_sidebar.set_active(true);
    btn_toggle_sidebar.set_tooltip_text(Some("Show package filters (F9)"));

    let spinner = gtk::Spinner::new();
    let btn_update = gtk::Button::from_icon_name("software-update-available-symbolic");
    btn_update.set_tooltip_text(Some("Sync repositories and reload package list"));
    let btn_reload = gtk::Button::from_icon_name("view-refresh-symbolic");
    btn_reload.set_tooltip_text(Some("Reload local package list without syncing (F5)"));
    let btn_mark_upgrades = gtk::Button::from_icon_name("software-update-urgent-symbolic");
    btn_mark_upgrades.set_tooltip_text(Some("Mark All Updates"));
    let btn_unmark_all = gtk::Button::from_icon_name("edit-clear-all-symbolic");
    btn_unmark_all.set_sensitive(false);
    btn_unmark_all.set_tooltip_text(Some("Unmark All"));
    let mark_state_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    mark_state_group.add_css_class("linked");
    mark_state_group.append(&btn_mark_upgrades);
    mark_state_group.append(&btn_unmark_all);

    // The 0.7 header toolbar; narrow windows keep only the essentials.
    let desktop_tools = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    desktop_tools.append(&btn_toggle_sidebar);
    header.pack_start(&desktop_tools);
    header.pack_start(&btn_update);
    let desktop_marks = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    desktop_marks.append(&btn_reload);
    desktop_marks.append(&mark_state_group);
    desktop_tools
        .bind_property("visible", &desktop_marks, "visible")
        .sync_create()
        .build();
    header.pack_start(&desktop_marks);
    header.pack_start(&spinner);

    let btn_apply = gtk::Button::new();
    btn_apply.set_sensitive(false);
    btn_apply.add_css_class("suggested-action");
    btn_apply.set_tooltip_text(Some("Review pending changes before applying (Ctrl+Enter)"));
    let apply_btn_content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    apply_btn_content.append(&gtk::Image::from_icon_name("object-select-symbolic"));
    let apply_count_pill = crate::ui::dialog_util::count_pill();
    apply_btn_content.append(&apply_count_pill);
    btn_apply.set_child(Some(&apply_btn_content));

    let btn_search_name_only = gtk::ToggleButton::new();
    btn_search_name_only.set_icon_name("edit-find-symbolic");
    btn_search_name_only
        .set_tooltip_text(Some("Search by name only (default: name + description)"));

    let search_entry = gtk::SearchEntry::new();
    search_entry.set_width_request(180);
    search_entry.set_placeholder_text(Some("Search packages\u{2026}"));

    let btn_toggle_detail_pane = gtk::ToggleButton::new();
    btn_toggle_detail_pane.set_icon_name("sidebar-show-right-symbolic");
    btn_toggle_detail_pane.set_active(geometry.detail_pane_visible);
    btn_toggle_detail_pane.set_tooltip_text(Some("Show/hide the detail panel"));
    header.pack_end(&btn_toggle_detail_pane);

    let menu_button = gtk::MenuButton::new();
    menu_button.set_icon_name("open-menu-symbolic");
    menu_button.set_tooltip_text(Some("Menu"));
    let menu_stack = gtk::Stack::new();
    header.pack_end(&menu_button);

    let search_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    search_group.add_css_class("linked");
    search_group.append(&search_entry);
    search_group.append(&btn_search_name_only);
    header.pack_end(&search_group);
    header.pack_end(&btn_apply);

    window.set_titlebar(Some(&header));

    let session = Transaction::new();
    let session_dyn: Rc<dyn crate::backend::session::Session> = Rc::new(session.clone());

    let sidebar = FilterSidebar::new();
    let pkg_list = PackageList::new(store.clone());
    let detail_pane = DetailPane::new(store.clone());
    let right_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    right_paned.set_resize_start_child(true);
    right_paned.set_shrink_start_child(false);
    right_paned.set_resize_end_child(false);
    right_paned.set_shrink_end_child(false);
    right_paned.set_start_child(Some(pkg_list.widget()));
    right_paned.set_end_child(Some(detail_pane.widget()));
    set_right_paned_position(
        &right_paned,
        geometry.width - crate::ui::filter_sidebar::FULL_WIDTH,
    );

    let filters_button =
        sidebar.filter_button(crate::ui::filter_sidebar::Section::Filters, "All packages");
    filters_button.set_tooltip_text(Some("Filter by package state or a custom filter (F9)"));
    let repositories_button = sidebar.filter_button(
        crate::ui::filter_sidebar::Section::Repositories,
        "All repositories",
    );
    repositories_button.set_tooltip_text(Some("Filter by repository"));
    // Narrow windows replace the sidebar with these two dropdowns.
    let filter_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    filter_row.add_css_class("narrow-filters");
    filter_row.append(&filters_button);
    filter_row.append(&repositories_button);
    // The sidebar's Maintenance and Tools sections, reachable without it.
    let actions_button = sidebar.actions_menu_button();
    actions_button.set_hexpand(true);
    actions_button.set_halign(gtk::Align::End);
    filter_row.append(&actions_button);
    filter_row.set_visible(false);

    let main_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    main_paned.set_vexpand(true);
    main_paned.set_position(crate::ui::filter_sidebar::FULL_WIDTH);
    main_paned.set_resize_start_child(false);
    main_paned.set_shrink_start_child(false);
    main_paned.set_resize_end_child(true);
    main_paned.set_start_child(Some(sidebar.widget()));
    main_paned.set_end_child(Some(&right_paned));

    let packages_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    packages_page.add_css_class("packages-page");
    packages_page.append(&filter_row);
    packages_page.append(&main_paned);

    let status_label = gtk::Label::new(Some("Loading\u{2026}"));
    status_label.set_xalign(0.0);
    status_label.set_margin_start(8);
    status_label.set_margin_top(3);
    status_label.set_margin_bottom(3);
    let status_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    status_bar.add_css_class("statusbar");
    status_bar.append(&status_label);

    let flatpak_store = crate::backend::flatpak::flatpak_available()
        .then(|| crate::backend::flatpak::FlatpakStore::new(geometry.flatpak_scope));
    let flatpak_scope = Rc::new(Cell::new(geometry.flatpak_scope));
    let appimage_store = crate::backend::appimage::AppImageStore::new();
    let workflows = crate::ui::workflows::Workflows::new(
        &packages_page,
        flatpak_store,
        session_dyn.clone(),
        flatpak_scope.clone(),
        appimage_store,
    );
    let detail_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let details_back = gtk::Button::with_label("Back to packages");
    details_back.set_halign(gtk::Align::Start);
    details_back.set_margin_start(12);
    details_back.set_margin_top(8);
    details_back.set_margin_bottom(8);
    {
        let stack = workflows.stack.clone();
        details_back.connect_clicked(move |_| stack.set_visible_child_name("packages"));
    }
    detail_page.append(&details_back);
    let pending_bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    pending_bar.add_css_class("pending-bar");
    let pending_label = gtk::Label::new(None);
    pending_label.set_xalign(0.0);
    pending_label.set_hexpand(true);
    pending_label.set_wrap(true);
    let clear = gtk::Button::with_label("Clear");
    let review = gtk::Button::with_label("Review changes");
    review.add_css_class("suggested-action");
    pending_bar.append(&pending_label);
    pending_bar.append(&clear);
    pending_bar.append(&review);
    pending_bar.set_visible(false);
    let root_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    header.set_title_widget(Some(&workflows.navigation));
    desktop_marks.append(&workflows.history);
    root_box.append(&workflows.stack);
    root_box.append(&pending_bar);
    root_box.append(&status_bar);

    #[cfg(feature = "adwaita")]
    let toast_overlay = adw::ToastOverlay::new();
    #[cfg(feature = "adwaita")]
    {
        toast_overlay.set_child(Some(&root_box));
        window.set_child(Some(&toast_overlay));
    }
    #[cfg(not(feature = "adwaita"))]
    let toasts = crate::ui::toast::ToastHost::new(&root_box);
    #[cfg(not(feature = "adwaita"))]
    window.set_child(Some(toasts.widget()));

    let state = Rc::new(WindowState {
        window: window.clone(),
        store,
        session,
        session_dyn,
        sidebar,
        pkg_list,
        detail_pane,
        header,
        root_box,
        filters_button,
        repositories_button,
        filter_row,
        right_paned,
        desktop_tools,
        btn_toggle_sidebar,
        detail_page,
        workflows,
        pending_bar,
        pending_label,
        narrow: std::cell::Cell::new(false),
        wide_header_min: std::cell::Cell::new(0),
        spinner,
        btn_update,
        btn_reload,
        btn_mark_upgrades,
        btn_unmark_all,
        btn_apply,
        apply_count_pill,
        menu_button,
        menu_stack,
        btn_toggle_detail_pane: btn_toggle_detail_pane.clone(),
        status_bar: status_bar.clone(),
        search_entry,
        btn_search_name_only,
        status_label,
        #[cfg(feature = "adwaita")]
        toast_overlay,
        #[cfg(not(feature = "adwaita"))]
        toasts,
        selected_pkg: RefCell::new(None),
        sync_at_launch: std::cell::Cell::new(geometry.sync_at_launch),
        search_name_only_default: std::cell::Cell::new(geometry.search_name_only_default),
        auto_close_on_success: std::cell::Cell::new(geometry.auto_close_on_success),
        color_scheme: Cell::new(geometry.color_scheme),
        theme: Cell::new(geometry.theme),
        desktop_accent: Cell::new(geometry.desktop_accent),
        flatpak_scope,
        action_busy: Cell::new(false),
        syncing: Cell::new(false),
        db_changes: crate::backend::db_watch::ChangeTracker::default(),
        review_open: Cell::new(false),
        review_dialog: RefCell::new(None),
        db_watch: RefCell::new(None),
    });

    {
        let weak = Rc::downgrade(&state);
        review.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                show_pending_changes(&state);
            }
        });
    }
    {
        let weak = Rc::downgrade(&state);
        clear.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.store.clear_all_marks();
                state.detail_pane.refresh_actions();
                update_status_bar(&state);
            }
        });
    }
    wire_workflows(&state);
    wire_flatpak_guard(&state);
    wire_up(&state);
    wire_keyboard_shortcuts(&state);

    for (i, section) in crate::ui::filter_sidebar::Section::ALL
        .into_iter()
        .enumerate()
    {
        state
            .sidebar
            .set_expanded(section, geometry.section_expanded[i]);
        state
            .sidebar
            .section_widget(section)
            .set_visible(i < 2 || geometry.section_visible[i]);
    }
    state
        .detail_pane
        .widget()
        .set_visible(geometry.detail_pane_visible);
    state.status_bar.set_visible(geometry.status_bar_visible);
    state
        .sidebar
        .set_show_stale_repositories(geometry.stale_repos_visible);
    crate::ui::apply_dialog::set_auto_close_on_success(geometry.auto_close_on_success);

    state
        .workflows
        .discover_button
        .set_visible(geometry.discovery_visible);
    populate_menu_popover(&state);

    state
        .btn_search_name_only
        .set_active(geometry.search_name_only_default);

    for section in crate::ui::filter_sidebar::Section::ALL {
        state.sidebar.section_widget(section).set_visible(true);
    }
    // Restore a saved narrow window in its narrow layout before measuring it.
    update_adaptive_layout(&state, geometry.width);
    crate::startup::trace("window widgets and callbacks constructed");
    if load_packages {
        if geometry.sync_at_launch {
            // Publish local data before authentication or network access begins.
            let pending = Rc::new(std::cell::Cell::new(true));
            let weak = Rc::downgrade(&state);
            let sync = Rc::new(move || {
                if pending.replace(false) {
                    let weak = weak.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(state) = weak.upgrade() {
                            trigger_update(&state, true, true);
                        }
                    });
                }
            });
            let after_load = sync.clone();
            state.store.connect_load_finished(move |_| after_load());
            state.store.connect_load_error(move |_| sync());
        }
        trigger_update(&state, false, true);
    }

    state
}

fn install_css(window: &gtk::ApplicationWindow) {
    let css = gtk::CssProvider::new();
    css.load_from_string(include_str!("../style.css"));
    gtk::style_context_add_provider_for_display(
        &gtk::prelude::WidgetExt::display(window),
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

const USED_SYMBOLIC_ICONS: &[&str] = &[
    "software-update-available-symbolic",
    "software-update-urgent-symbolic",
    "view-refresh-symbolic",
    "sidebar-show-symbolic",
    "sidebar-show-right-symbolic",
    "edit-find-symbolic",
    "open-menu-symbolic",
    "user-trash-symbolic",
    "object-select-symbolic",
    "list-remove-symbolic",
    "edit-delete-symbolic",
    "list-add-symbolic",
    "media-playback-pause-symbolic",
    "dialog-warning-symbolic",
    "view-list-symbolic",
    "starred-symbolic",
    "edit-clear-symbolic",
    "edit-clear-all-symbolic",
    "security-high-symbolic",
    "applications-utilities-symbolic",
    "applications-system-symbolic",
    "application-x-firmware-symbolic",
    "object-flip-horizontal-symbolic",
    "document-open-recent-symbolic",
    "network-server-symbolic",
    "hold-symbolic",
    "unhold-symbolic",
    "repo-lock-symbolic",
    "repo-unlock-symbolic",
    "mark-manual-symbolic",
    "mark-auto-symbolic",
    "download-only-symbolic",
    "reinstall-symbolic",
    "package-x-generic-symbolic",
];

fn ensure_icon_theme_fallback(window: &gtk::ApplicationWindow) {
    let icon_theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(window));

    let all_present = USED_SYMBOLIC_ICONS
        .iter()
        .all(|name| icon_theme.has_icon(name));
    if all_present {
        return;
    }

    if let Some(dir) = bundled_icons_dir() {
        icon_theme.add_search_path(dir);
    }
}

fn bundled_icons_dir() -> Option<std::path::PathBuf> {
    let self_exe = std::fs::read_link("/proc/self/exe").ok()?;
    let candidate = self_exe
        .parent()?
        .parent()?
        .parent()?
        .join("caerus")
        .join("data")
        .join("icons");
    candidate.join("hicolor").is_dir().then_some(candidate)
}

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

fn toggle_package_filters(state: &Rc<WindowState>) {
    state.workflows.stack.set_visible_child_name("packages");
    if !state.narrow.get() {
        state
            .btn_toggle_sidebar
            .set_active(!state.btn_toggle_sidebar.is_active());
    } else if let Some(popover) = state.filters_button.popover() {
        if popover.is_visible() {
            popover.popdown();
        } else {
            state.filters_button.popup();
        }
    }
}

fn populate_menu_popover(state: &Rc<WindowState>) {
    let stack = &state.menu_stack;
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);

    let popover = gtk::Popover::new();
    popover.set_child(Some(stack));
    state.menu_button.set_popover(Some(&popover));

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

#[cfg(feature = "adwaita")]
fn show_about_dialog(parent: &gtk::ApplicationWindow) {
    let about = adw::AboutWindow::builder()
        .transient_for(parent)
        .modal(true)
        .application_name("Caerus")
        .version(env!("CARGO_PKG_VERSION"))
        .comments(if cfg!(feature = "apk") {
            "A Synaptic-inspired package manager for Chimera and Alpine Linux, using APK."
        } else {
            "A Synaptic-inspired package manager for Void Linux, built directly on libxbps."
        })
        .website("https://github.com/mendescotta/Caerus")
        .application_icon(crate::APP_ID)
        .license_type(gtk::License::Gpl30)
        .build();
    about.present();
    gtk::prelude::GtkWindowExt::set_focus(&about, None::<&gtk::Widget>);
}

#[cfg(not(feature = "adwaita"))]
fn show_about_dialog(parent: &gtk::ApplicationWindow) {
    let (about, content) = crate::ui::dialog_util::modal_window(
        "About Caerus",
        Some(parent.upcast_ref::<gtk::Window>()),
        false,
        (520, -1),
        10,
    );
    content.set_halign(gtk::Align::Center);

    let logo = gtk::Image::from_icon_name(crate::APP_ID);
    logo.set_pixel_size(96);
    logo.set_margin_bottom(2);
    content.append(&logo);

    let name = gtk::Label::new(Some("Caerus"));
    name.add_css_class("title-1");
    content.append(&name);

    let version = gtk::Label::new(Some(&format!("Version {}", env!("CARGO_PKG_VERSION"))));
    version.add_css_class("dim-label");
    content.append(&version);

    let description = gtk::Label::new(Some(if cfg!(feature = "apk") {
        "A Synaptic-inspired package manager for Chimera and Alpine Linux, using APK."
    } else {
        "A Synaptic-inspired package manager for Void Linux, built directly on libxbps."
    }));
    description.set_wrap(true);
    description.set_justify(gtk::Justification::Center);
    description.set_max_width_chars(58);
    description.set_margin_top(4);
    content.append(&description);

    let website = gtk::LinkButton::with_label(
        "https://github.com/mendescotta/Caerus",
        "Caerus project website",
    );
    content.append(&website);

    let license = gtk::Label::new(Some(
        "Licensed under the GNU General Public License, version 3 or later.",
    ));
    license.add_css_class("dim-label");
    license.set_wrap(true);
    license.set_justify(gtk::Justification::Center);
    license.set_max_width_chars(58);
    content.append(&license);

    crate::ui::dialog_util::close_button(&content, &about, 4);
    about.present();
    gtk::prelude::GtkWindowExt::set_focus(&about, None::<&gtk::Widget>);
}

fn show_shortcuts_dialog(parent: &gtk::ApplicationWindow) {
    let (dlg, outer) = crate::ui::dialog_util::modal_window(
        "Keyboard Shortcuts",
        Some(parent.upcast_ref::<gtk::Window>()),
        false,
        (-1, -1),
        6,
    );

    let shortcuts: &[(&str, &str)] = &[
        (
            "Ctrl+F",
            "Search packages, or the open Flatpak or AppImages tab",
        ),
        ("Ctrl+Enter", "Review pending changes"),
        (
            "Escape",
            "Go back, clear the search, or close the current dialog",
        ),
        ("F5", "Reload package list"),
        ("F9", "Show package filters"),
        ("Delete", "Mark selected package(s) for removal"),
        (
            "Ctrl+A",
            "Select all visible packages (for right-click bulk actions)",
        ),
        ("Ctrl+,", "Open settings"),
        ("Ctrl+Q", "Quit"),
    ];
    for (key, desc) in shortcuts {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let key_label = gtk::Label::new(Some(key));
        key_label.set_width_chars(10);
        key_label.set_xalign(0.0);
        key_label.add_css_class("heading");
        let desc_label = gtk::Label::new(Some(desc));
        desc_label.set_xalign(0.0);
        desc_label.set_hexpand(true);
        row.append(&key_label);
        row.append(&desc_label);
        outer.append(&row);
    }

    let close_btn = gtk::Button::with_label("Close");
    close_btn.set_halign(gtk::Align::End);
    close_btn.set_margin_top(10);
    {
        let dlg2 = dlg.clone();
        close_btn.connect_clicked(move |_| dlg2.destroy());
    }
    outer.append(&close_btn);

    crate::ui::dialog_util::present_focused(&dlg, &close_btn);
}

fn search_has_focus(state: &WindowState) -> bool {
    gtk::prelude::GtkWindowExt::focus(&state.window)
        .is_some_and(|focus| focus == state.search_entry || focus.is_ancestor(&state.search_entry))
}

/// Ctrl+F: the open store tab's search, else the package search.
fn find(state: &WindowState) {
    if state.workflows.focus_store_search() {
        return;
    }
    state.workflows.stack.set_visible_child_name("packages");
    state.search_entry.grab_focus();
    let entry = state.search_entry.clone();
    glib::idle_add_local_once(move || {
        entry.grab_focus();
    });
}

/// Esc: undoes one thing; false when there was nothing to undo.
fn escape(state: &WindowState) -> bool {
    let stack = &state.workflows.stack;
    // Before the package search: one left over from the Packages tab
    // survives while a store tab has something of its own to undo.
    if state.workflows.store_escape() {
        return true;
    }
    if !state.search_entry.text().is_empty() {
        state.search_entry.set_text("");
    } else if stack.visible_child_name().as_deref() == Some("details") {
        stack.set_visible_child_name("packages");
    } else {
        return false;
    }
    true
}

fn wire_keyboard_shortcuts(state: &Rc<WindowState>) {
    let controller = gtk::EventControllerKey::new();
    let window = state.window.clone();
    let weak = Rc::downgrade(state);
    controller.connect_key_pressed(move |_, key, _keycode, modifiers| {
        let Some(state) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if state.action_busy.get() {
            return glib::Propagation::Stop;
        }
        let ctrl = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
        match key {
            gtk::gdk::Key::f if ctrl => {
                find(&state);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::q if ctrl => {
                state.window.close();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::a
                if ctrl
                    && !search_has_focus(&state)
                    && state.workflows.stack.visible_child_name().as_deref()
                        == Some("packages") =>
            {
                state.pkg_list.select_all();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Escape if escape(&state) => glib::Propagation::Stop,
            gtk::gdk::Key::Return if ctrl => {
                show_pending_changes(&state);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::F5 => {
                trigger_update(&state, false, false);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::F9 => {
                toggle_package_filters(&state);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::question if ctrl => {
                show_shortcuts_dialog(&state.window);
                glib::Propagation::Stop
            }
            gtk::gdk::Key::comma if ctrl => {
                state.menu_stack.set_visible_child_name("settings");
                state.menu_button.popup();
                glib::Propagation::Stop
            }
            gtk::gdk::Key::Delete
                if !search_has_focus(&state)
                    && state.workflows.stack.visible_child_name().as_deref()
                        == Some("packages") =>
            {
                let root = state.window.clone().upcast::<gtk::Window>();
                state.pkg_list.delete_selected(Some(root));
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    window.add_controller(controller);
}

fn wire_up(state: &Rc<WindowState>) {
    wire_store(state);
    wire_filters(state);
    wire_selection(state);
    wire_details(state);
    wire_actions(state);
    wire_session(state);
    wire_header_buttons(state);
    wire_search(state);
    wire_quit(state);
}

fn wire_store(state: &Rc<WindowState>) {
    {
        let store = state.store.clone();
        let state = Rc::downgrade(state);
        store.connect_load_started(move || {
            let Some(state) = state.upgrade() else { return };
            set_loading(&state, true);
            state
                .status_label
                .set_text("Loading package database\u{2026}");
        });
    }
    {
        let store = state.store.clone();
        let state = Rc::downgrade(state);
        store.connect_load_finished(move |n| {
            let Some(state) = state.upgrade() else { return };
            set_loading(&state, false);
            close_review_after_reload(&state);
            resume_db_check(&state);
            if crate::startup::enabled() {
                crate::startup::trace(format_args!(
                    "loading completed: {n} packages, {} visible",
                    state.pkg_list.visible_counts().0
                ));
                let seen_frame = std::cell::Cell::new(false);
                state.pkg_list.widget().add_tick_callback(move |_, _| {
                    if !seen_frame.replace(true) {
                        return glib::ControlFlow::Continue;
                    }
                    crate::startup::trace("package list frame ready");
                    glib::ControlFlow::Break
                });
            }
            refresh_selected_package(&state);
            update_status_bar(&state);
            refresh_workflow_packages(&state);
            let available = state.pkg_list.available_repositories();
            if cfg!(feature = "apk") {
                // `apk query` over every repository package: not on the GTK thread.
                let state = state.clone();
                crate::ui::dialog_util::run_async(
                    crate::ui::repo_manager::configured_repo_urls,
                    move |urls| {
                        state
                            .sidebar
                            .set_available_repositories(available, &urls.unwrap_or_default());
                    },
                );
            } else {
                state.sidebar.set_available_repositories(
                    available,
                    &crate::ui::repo_manager::configured_repo_urls(),
                );
            }
        });
    }
    {
        let store = state.store.clone();
        let state = Rc::downgrade(state);
        store.connect_load_warning({
            let state = state.clone();
            move |msg| {
                if let Some(state) = state.upgrade() {
                    show_toast(&state, msg);
                }
            }
        });
        store.connect_load_error(move |msg| {
            let Some(state) = state.upgrade() else { return };
            set_loading(&state, false);
            close_review_after_reload(&state);
            resume_db_check(&state);
            state.workflows.load_error(msg);
            state.pkg_list.set_error(msg);
            show_toast(&state, &format!("Error loading packages: {msg}"));
        });
    }
}

fn wire_filters(state: &Rc<WindowState>) {
    {
        let sidebar = state.sidebar.clone();
        let weak = Rc::downgrade(state);
        sidebar.connect_filter_changed(move |mode| {
            let Some(state) = weak.upgrade() else { return };
            crate::ui::filter_sidebar::set_filter_button_label(
                &state.filters_button,
                &crate::ui::filter_sidebar::filter_label(&mode),
            );
            state.filters_button.popdown();
            state.pkg_list.set_filter(mode);
            update_status_bar(&state);
        });
    }
    {
        let sidebar = state.sidebar.clone();
        let weak = Rc::downgrade(state);
        sidebar.connect_repository_changed(move |repo| {
            let Some(state) = weak.upgrade() else { return };
            crate::ui::filter_sidebar::set_filter_button_label(
                &state.repositories_button,
                repo.as_deref()
                    .map_or("All repositories", crate::backend::repo_names::display_repo),
            );
            state.repositories_button.popdown();
            state.pkg_list.set_repository_filter(repo);
            update_status_bar(&state);
        });
    }
}

fn wire_selection(state: &Rc<WindowState>) {
    {
        let pkg_list = state.pkg_list.clone();
        let weak = Rc::downgrade(state);
        pkg_list.connect_package_selected(move |pkg| {
            let Some(state) = weak.upgrade() else { return };
            *state.selected_pkg.borrow_mut() = pkg.clone();
            state.detail_pane.show_package(pkg.as_ref());
            if pkg.is_some() && state.narrow.get() && state.btn_toggle_detail_pane.is_active() {
                state.workflows.stack.set_visible_child_name("details");
            }
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_jump_to_package(move |pkgname| {
            let Some(state) = weak.upgrade() else { return };
            if state.pkg_list.select_package_by_name(&pkgname) {
                return;
            }
            state.search_entry.set_text("");
            state.pkg_list.set_search("");
            state.sidebar.reset_to_all();
            state.pkg_list.select_package_by_name(&pkgname);
        });
    }
    {
        let pkg_list = state.pkg_list.clone();
        let weak = Rc::downgrade(state);
        pkg_list.connect_marks_changed(move || {
            let Some(state) = weak.upgrade() else { return };
            update_status_bar(&state);

            let refreshed = {
                let mut selected = state.selected_pkg.borrow_mut();
                if let Some(pkg) = selected.as_mut() {
                    if let Some((pkg_state, mark)) = state.store.state_and_mark(&pkg.name) {
                        pkg.state = pkg_state;
                        pkg.mark = mark;
                    }
                }
                selected.clone()
            };
            if let Some(pkg) = refreshed {
                state.detail_pane.show_package(Some(&pkg));
            }
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_mark_changed(move || {
            let Some(state) = weak.upgrade() else { return };
            update_status_bar(&state);
        });
    }
}

fn wire_details(state: &Rc<WindowState>) {
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_hold_requested(move |pkgname, want_hold| {
            let Some(state) = weak.upgrade() else { return };
            on_hold_requested(&state, &pkgname, want_hold);
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_reinstall_requested(move |pkgname| {
            let Some(state) = weak.upgrade() else { return };
            on_reinstall_requested(&state, &pkgname);
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_reconfigure_requested(move |pkgname| {
            let Some(state) = weak.upgrade() else { return };
            run_maintenance_command(
                &state,
                &format!("RECONFIGURE {pkgname}"),
                "Reconfiguring Package",
            );
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_download_requested(move |pkgname| {
            let Some(state) = weak.upgrade() else { return };
            run_maintenance_command(
                &state,
                &format!("DOWNLOAD {pkgname}"),
                "Downloading Package",
            );
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_repolock_requested(move |pkgname, want_locked| {
            let Some(state) = weak.upgrade() else { return };
            let cmd = if want_locked {
                format!("REPOLOCK {pkgname}")
            } else {
                format!("REPOUNLOCK {pkgname}")
            };
            let title = if want_locked {
                "Repo-Locking Package"
            } else {
                "Releasing Repo-Lock"
            };
            run_maintenance_command(&state, &cmd, title);
        });
    }
    {
        let detail_pane = state.detail_pane.clone();
        let weak = Rc::downgrade(state);
        detail_pane.connect_automatic_requested(move |pkgname, want_automatic| {
            let Some(state) = weak.upgrade() else { return };
            let cmd = if want_automatic {
                format!("MARKAUTO {pkgname}")
            } else {
                format!("MARKMANUAL {pkgname}")
            };
            let title = if want_automatic {
                "Marking Automatic"
            } else {
                "Marking Manual"
            };
            run_maintenance_command(&state, &cmd, title);
        });
    }
}

fn wire_actions(state: &Rc<WindowState>) {
    let weak = Rc::downgrade(state);
    state.sidebar.connect_action(move |action| {
        let Some(state) = weak.upgrade() else { return };
        dispatch_action(&state, action);
    });
}

fn wire_session(state: &Rc<WindowState>) {
    let session = state.session.clone();
    let weak = Rc::downgrade(state);
    session.connect_disconnected(move |reason| {
        let Some(state) = weak.upgrade() else { return };
        match reason {
            crate::backend::transaction::DisconnectReason::Expected => {}
            crate::backend::transaction::DisconnectReason::Unexpected => {
                show_toast(
                    &state,
                    "Privileged helper disconnected — the next action will re-authenticate.",
                );
            }
            crate::backend::transaction::DisconnectReason::AuthFailed => {
                show_toast(
                    &state,
                    "Could not authenticate as root — is a polkit authentication agent \
                 running for this session? Most desktop environments start one \
                 automatically; a bare window manager setup may need one added to \
                 its startup (e.g. polkit-gnome, lxqt-policykit, polkit-mate).",
                );
            }
        }
    });
}

fn wire_header_buttons(state: &Rc<WindowState>) {
    {
        let btn_update = state.btn_update.clone();
        let weak = Rc::downgrade(state);
        btn_update.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            trigger_update(&state, true, false);
        });
    }
    {
        let btn_reload = state.btn_reload.clone();
        let weak = Rc::downgrade(state);
        btn_reload.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            trigger_update(&state, false, false);
        });
    }
    {
        let btn_mark_upgrades = state.btn_mark_upgrades.clone();
        let weak = Rc::downgrade(state);
        btn_mark_upgrades.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            if !state.store.allows_mark(PkgMark::Upgrade) {
                return;
            }
            let mut names = std::collections::HashSet::new();
            let list = state.store.list();
            let n = list.n_items();
            for i in 0..n {
                if let Some(obj) = crate::backend::package_store::package_obj_at(&list, i) {
                    let p = obj.pkg();
                    if p.state == PkgState::Upgradable && p.mark == PkgMark::None {
                        names.insert(p.name.clone());
                    }
                }
            }
            state.store.set_marks(&names, PkgMark::Upgrade);
            update_status_bar(&state);
        });
    }
    {
        let btn_unmark_all = state.btn_unmark_all.clone();
        let weak = Rc::downgrade(state);
        btn_unmark_all.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            state.store.clear_all_marks();
            update_status_bar(&state);
        });
    }
    {
        let btn_apply = state.btn_apply.clone();
        let weak = Rc::downgrade(state);
        btn_apply.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else { return };
            show_pending_changes(&state);
        });
    }
}

fn wire_search(state: &Rc<WindowState>) {
    {
        let search_entry = state.search_entry.clone();
        let weak = Rc::downgrade(state);
        search_entry.connect_search_changed(move |e| {
            let Some(state) = weak.upgrade() else { return };
            if !e.text().trim().is_empty() {
                state.workflows.stack.set_visible_child_name("packages");
            }
            state.pkg_list.set_search(&e.text());
            update_status_bar(&state);
        });
        crate::ui::dialog_util::clear_on_escape(&state.search_entry, || {});
    }
    {
        let btn_search_name_only = state.btn_search_name_only.clone();
        let weak = Rc::downgrade(state);
        btn_search_name_only.connect_toggled(move |btn| {
            let Some(state) = weak.upgrade() else { return };
            let name_only = btn.is_active();
            btn.set_tooltip_text(Some(if name_only {
                "Searching by name only (click for name + description)"
            } else {
                "Searching name + description (click for name only)"
            }));
            state.pkg_list.set_search_mode(name_only);
            update_status_bar(&state);
        });
    }
}

fn wire_quit(state: &Rc<WindowState>) {
    use crate::ui::filter_sidebar::Section;
    let window = state.window.clone();
    let weak = Rc::downgrade(state);
    let quit_anyway = Rc::new(Cell::new(false));
    window.connect_close_request(move |win| {
        let Some(state) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if state.action_busy.get() {
            return glib::Propagation::Stop;
        }
        if state.workflows.firmware_page.is_installing() {
            show_toast(&state, "Wait for the firmware update to finish.");
            return glib::Propagation::Stop;
        }
        if Unfinished::any() && !quit_anyway.get() {
            ask_to_quit(win, &quit_anyway);
            return glib::Propagation::Stop;
        }
        WindowGeometry {
            width: win.width(),
            height: win.height(),
            sync_at_launch: state.sync_at_launch.get(),
            search_name_only_default: state.search_name_only_default.get(),
            section_expanded: Section::ALL.map(|s| state.sidebar.is_expanded(s)),
            section_visible: Section::ALL.map(|s| state.sidebar.section_widget(s).get_visible()),
            detail_pane_visible: state.btn_toggle_detail_pane.is_active(),
            status_bar_visible: state.status_bar.get_visible(),
            stale_repos_visible: state.sidebar.show_stale_repositories(),
            auto_close_on_success: state.auto_close_on_success.get(),
            discovery_visible: state.workflows.discover_button.get_visible(),
            color_scheme: state.color_scheme.get(),
            theme: state.theme.get(),
            desktop_accent: state.desktop_accent.get(),
            flatpak_scope: state.flatpak_scope.get(),
        }
        .save();
        state.pkg_list.flush_column_layout();
        state.session.shutdown();
        glib::Propagation::Proceed
    });
}

/// Asks before quitting cuts off AppImage work. Not a plain refusal: a
/// download can take long, and has no Cancel of its own.
fn ask_to_quit(window: &gtk::ApplicationWindow, quit_anyway: &Rc<Cell<bool>>) {
    let ask = gtk::AlertDialog::builder()
        .modal(true)
        .message("Quit while an AppImage is being changed?")
        .detail("It has not finished downloading, installing or being removed.")
        .buttons(["Keep Working", "Quit Anyway"])
        .cancel_button(0)
        .default_button(0)
        .build();
    let weak = window.downgrade();
    let quit_anyway = quit_anyway.clone();
    ask.choose(Some(window), gio::Cancellable::NONE, move |choice| {
        if let (Some(window), Ok(1)) = (weak.upgrade(), choice) {
            quit_anyway.set(true);
            window.close();
        }
    });
}

const BLOCKED_MESSAGE: &str =
    "Wait for the current sync, reload or transaction to finish, then try again.";

/// Whether a transaction, reload or repository sync currently owns the
/// package state, so no new action may start.
fn actions_blocked(state: &WindowState) -> bool {
    state.action_busy.get() || state.store.is_loading() || state.syncing.get()
}

/// System-scope Flatpak actions share the privileged session with the
/// window's own actions, so they obey the same busy rules: refused while a
/// sync, reload or transaction runs, and blocking those while they run.
fn wire_flatpak_guard(state: &Rc<WindowState>) {
    let Some(page) = &state.workflows.flatpak_page else {
        return;
    };
    let for_begin = Rc::downgrade(state);
    let for_end = Rc::downgrade(state);
    page.guard_system_actions(
        move || {
            let Some(state) = for_begin.upgrade() else {
                return false;
            };
            if actions_blocked(&state) {
                show_toast(&state, BLOCKED_MESSAGE);
                return false;
            }
            set_action_busy(&state, true);
            true
        },
        move || {
            if let Some(state) = for_end.upgrade() {
                set_action_busy(&state, false);
            }
        },
    );
}

fn set_loading(state: &Rc<WindowState>, loading: bool) {
    state.workflows.set_loading(loading);
    state.pkg_list.set_loading(loading);
    if loading {
        state.spinner.start();
        state.btn_update.set_sensitive(false);
        state.btn_reload.set_sensitive(false);
        state.menu_button.set_sensitive(false);
        state.btn_apply.set_sensitive(false);
        state.btn_unmark_all.set_sensitive(false);
        state.btn_mark_upgrades.set_sensitive(false);
    } else {
        state.spinner.stop();
        let available = !actions_blocked(state);
        state.btn_update.set_sensitive(available);
        state.btn_reload.set_sensitive(available);
        state.menu_button.set_sensitive(available);
    }
}

fn set_action_busy(state: &Rc<WindowState>, busy: bool) {
    state.action_busy.set(busy);
    let available = !actions_blocked(state);
    state.btn_update.set_sensitive(available);
    state.btn_reload.set_sensitive(available);
    state.menu_button.set_sensitive(available);
    let has_marks = available && state.store.count_marked() > 0;
    state.btn_apply.set_sensitive(has_marks);
    state.btn_unmark_all.set_sensitive(has_marks);
    state.btn_mark_upgrades.set_sensitive(
        available
            && state.store.allows_mark(PkgMark::Upgrade)
            && !state.store.upgradable_names().is_empty(),
    );
    state.pkg_list.widget().set_sensitive(!busy);
    state.detail_pane.widget().set_sensitive(!busy);
    state.sidebar.widget().set_sensitive(!busy);
    // Every page, the narrow actions menu and the review bar can start or
    // change marks; keep them locked while a reviewed sequence is running.
    state.workflows.stack.set_sensitive(!busy);
    state.filter_row.set_sensitive(!busy);
    state.pending_bar.set_sensitive(!busy);
    if !busy {
        resume_db_check(state);
    }
}

/// A reload replaces every list item without a selection-changed signal, so
/// re-read the inspected package (or clear the pane if it is gone) instead of
/// leaving its pre-reload state and actions on screen.
fn refresh_selected_package(state: &Rc<WindowState>) {
    let Some(name) = state.selected_pkg.borrow().as_ref().map(|p| p.name.clone()) else {
        return;
    };
    let current = state.store.package(&name);
    state.detail_pane.show_package(current.as_ref());
    *state.selected_pkg.borrow_mut() = current;
}

/// Watches the installed-package database for changes made outside Caerus
/// (a terminal `xbps-install`/`apk add`) and reloads after a quiet period.
fn start_db_watch(state: &Rc<WindowState>, snapshot_started: std::time::SystemTime) {
    // Resolving the directory reads xbps.d files: do it off the GTK thread,
    // then create the monitor on the main context.
    let weak = Rc::downgrade(state);
    crate::ui::dialog_util::run_async(crate::backend::db_watch::db_dir, move |dir| {
        let (Some(state), Ok(dir)) = (weak.upgrade(), dir) else {
            return;
        };
        let dir_for_check = dir.clone();
        let weak = Rc::downgrade(&state);
        let watch = crate::backend::db_watch::watch(&dir, move || {
            let Some(state) = weak.upgrade() else { return };
            let txn = crate::backend::db_watch::txn_activity();
            if state
                .db_changes
                .on_event(crate::backend::db_watch::now_ms(), &txn)
            {
                arm_db_timer(&state, crate::backend::db_watch::QUIET_MS);
            }
        });
        let attached = watch.is_some();
        *state.db_watch.borrow_mut() = watch;
        if attached {
            // A write between the initial snapshot and now raised no event:
            // compare the database file's timestamp and, if it is newer,
            // take the normal external-change path once.
            let weak = Rc::downgrade(&state);
            crate::ui::dialog_util::run_async(
                move || {
                    crate::backend::db_watch::db_modified_since(&dir_for_check, snapshot_started)
                },
                move |changed| {
                    let (Some(state), Ok(true)) = (weak.upgrade(), changed) else {
                        return;
                    };
                    let txn = crate::backend::db_watch::txn_activity();
                    if state
                        .db_changes
                        .on_event(crate::backend::db_watch::now_ms(), &txn)
                    {
                        arm_db_timer(&state, crate::backend::db_watch::QUIET_MS);
                    }
                },
            );
        }
    });
}

fn arm_db_timer(state: &Rc<WindowState>, delay_ms: u64) {
    if !state.db_changes.arm_timer() {
        return;
    }
    let weak = Rc::downgrade(state);
    glib::timeout_add_local_once(std::time::Duration::from_millis(delay_ms), move || {
        let Some(state) = weak.upgrade() else { return };
        state.db_changes.timer_fired();
        check_external_db_change(&state);
    });
}

/// Re-checks a kept external change once whatever deferred it (a reload,
/// sync, preview, review dialog or a Caerus transaction) has ended.
fn resume_db_check(state: &Rc<WindowState>) {
    let weak = Rc::downgrade(state);
    glib::idle_add_local_once(move || {
        if let Some(state) = weak.upgrade() {
            check_external_db_change(&state);
        }
    });
}

fn check_external_db_change(state: &Rc<WindowState>) {
    use crate::backend::db_watch::{now_ms, txn_activity, Step};
    let blocked = state.review_open.get() || actions_blocked(state);
    match state.db_changes.step(now_ms(), &txn_activity(), blocked) {
        Step::Wait(ms) => arm_db_timer(state, ms),
        Step::Reload => {
            let for_toast = state.clone();
            state.store.load_async_with_result(move |result| {
                if result.is_ok() {
                    for_toast.db_changes.reload_succeeded();
                    show_toast(
                        &for_toast,
                        "Package database changed outside Caerus \u{2014} reloaded",
                    );
                } else if for_toast.db_changes.reload_failed(now_ms()) {
                    arm_db_timer(&for_toast, crate::backend::db_watch::QUIET_MS);
                }
            });
        }
        Step::Idle | Step::Defer | Step::Drop => {}
    }
}

fn do_reload(state: &Rc<WindowState>) {
    state.store.load_async();
}

fn trigger_update(state: &Rc<WindowState>, sync_first: bool, silent: bool) {
    if actions_blocked(state) {
        return;
    }
    set_loading(state, true);
    if sync_first {
        state.status_label.set_text(if silent {
            "Requesting authentication to sync repositories\u{2026}"
        } else {
            "Syncing repositories\u{2026}"
        });
        let commands = vec!["SYNC".to_string()];
        state.syncing.set(true);
        if silent {
            let state2 = state.clone();
            let commands_for_history = commands.clone();
            state.session.run_batch(commands, move |success| {
                crate::backend::history::record(&commands_for_history, success);
                state2.syncing.set(false);
                resume_db_check(&state2);
                state2.workflows.sync_finished(success);
                if success {
                    show_toast(&state2, "Repositories synced. Loading package list\u{2026}");
                } else {
                    show_toast(&state2, "Repository sync failed — loading local data.");
                }
                do_reload(&state2);
            });
        } else {
            let state2 = state.clone();
            apply_dialog::run_recorded(
                Some(state.window.upcast_ref()),
                &state.session_dyn,
                &commands,
                "Syncing Repositories",
                move |success| {
                    state2.syncing.set(false);
                    resume_db_check(&state2);
                    state2.workflows.sync_finished(success);
                    if !success {
                        show_toast(
                            &state2,
                            "Repository sync failed — loading local data anyway.",
                        );
                    }
                    do_reload(&state2);
                },
            );
        }
    } else {
        state
            .status_label
            .set_text("Loading package database\u{2026}");
        do_reload(state);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyKind {
    Install,
    Update,
    Remove,
    Purge,
}

struct ApplyStep {
    kind: ApplyKind,
    command: String,
    names: Vec<String>,
    install_count: usize,
}

impl ApplyStep {
    fn new(kind: ApplyKind, names: Vec<String>, install_count: usize) -> Self {
        let verb = match kind {
            ApplyKind::Install => "INSTALL",
            ApplyKind::Update => "UPDATE",
            ApplyKind::Remove => "REMOVE",
            ApplyKind::Purge => "PURGE",
        };
        Self {
            kind,
            command: format!("{verb} {}", names.join(" ")),
            names,
            install_count,
        }
    }

    fn preview_ops(&self) -> Vec<PreviewOp> {
        self.names
            .iter()
            .map(|name| match self.kind {
                // The helper uses xbps-install for both new and installed packages.
                ApplyKind::Install => PreviewOp::Install(name.clone()),
                ApplyKind::Update => PreviewOp::Update(name.clone()),
                ApplyKind::Remove => PreviewOp::Remove(name.clone()),
                ApplyKind::Purge => PreviewOp::Purge(name.clone()),
            })
            .collect()
    }
}

fn apply_steps(
    installs: Vec<String>,
    upgrades: Vec<String>,
    removes: Vec<String>,
    purges: Vec<String>,
) -> VecDeque<ApplyStep> {
    let mut steps = VecDeque::new();
    let install_count = installs.len();
    if cfg!(feature = "apk") {
        if !installs.is_empty() {
            let install_count = installs.len();
            steps.push_back(ApplyStep::new(ApplyKind::Install, installs, install_count));
        }
        if !upgrades.is_empty() {
            steps.push_back(ApplyStep::new(ApplyKind::Update, upgrades, 0));
        }
    } else {
        let install_names: Vec<String> = installs.into_iter().chain(upgrades).collect();
        if !install_names.is_empty() {
            steps.push_back(ApplyStep::new(
                ApplyKind::Install,
                install_names,
                install_count,
            ));
        }
    }
    if !removes.is_empty() {
        steps.push_back(ApplyStep::new(ApplyKind::Remove, removes, 0));
    }
    if !purges.is_empty() {
        steps.push_back(ApplyStep::new(ApplyKind::Purge, purges, 0));
    }
    steps
}

struct ApplyFlow {
    steps: VecDeque<ApplyStep>,
    completed: usize,
    failed: usize,
    stopped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyEvent {
    CommandSucceeded,
    CommandFailed,
    ConfirmationCancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyDecision {
    Continue,
    Stop,
}

impl ApplyFlow {
    fn next_step(&mut self) -> Option<ApplyStep> {
        if self.stopped {
            return None;
        }
        self.steps.pop_front()
    }

    fn record_event(&mut self, event: ApplyEvent) -> ApplyDecision {
        match event {
            ApplyEvent::CommandSucceeded => {
                self.completed += 1;
                ApplyDecision::Continue
            }
            ApplyEvent::CommandFailed => {
                self.failed += 1;
                self.stopped = true;
                ApplyDecision::Stop
            }
            ApplyEvent::ConfirmationCancelled => {
                self.stopped = true;
                ApplyDecision::Stop
            }
        }
    }
}

fn finish_apply(state: &Rc<WindowState>, flow: &Rc<RefCell<ApplyFlow>>, cancelled: bool) {
    let flow = flow.borrow();
    let message = if cancelled && flow.completed == 0 && flow.failed == 0 {
        "Apply cancelled. Marks are unchanged."
    } else if cancelled {
        "Apply stopped. Completed changes are saved; remaining marks need review."
    } else if flow.failed > 0 {
        "Some commands failed. Completed changes are saved; review remaining marks and logs."
    } else {
        "Changes applied."
    };
    set_action_busy(state, false);
    update_status_bar(state);
    show_toast(state, message);
}

/// Carry every displayed action to the helper's transaction confirmation.
fn reviewed_command(
    command: &str,
    preview: Option<
        &Result<
            crate::backend::transaction_preview::TransactionPreview,
            crate::backend::transaction_preview::TransactionError,
        >,
    >,
) -> String {
    use crate::backend::transaction_preview::TransAction;
    let entries = preview
        .and_then(|result| result.as_ref().ok())
        .map(|plan| {
            plan.items
                .iter()
                .map(|item| {
                    let action = match item.action {
                        TransAction::Install => "install",
                        TransAction::Update => "update",
                        TransAction::Reinstall => "reinstall",
                        TransAction::Remove => "remove",
                        TransAction::Configure => "configure",
                        TransAction::Hold => "hold",
                        TransAction::Download => "download",
                        #[cfg(feature = "xbps")]
                        TransAction::Unknown => "unknown",
                    };
                    format!("{}-{}:{action}", item.pkgname, item.pkgver)
                })
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    format!(
        "{command} @EXPECT {}",
        if entries.is_empty() {
            "empty"
        } else {
            &entries
        }
    )
}

fn run_next_apply_step(state: &Rc<WindowState>, flow: &Rc<RefCell<ApplyFlow>>) {
    let next_step = flow.borrow_mut().next_step();
    let Some(step) = next_step else {
        finish_apply(state, flow, false);
        return;
    };
    let ops = step.preview_ops();
    let state_for_preview = state.clone();
    let flow_for_preview = flow.clone();
    state.store.preview_transaction_async(ops, move |preview| {
        let state_for_confirm = state_for_preview.clone();
        let flow_for_confirm = flow_for_preview.clone();
        let command = reviewed_command(&step.command, preview.as_ref());
        let names_for_command = step.names.clone();
        let changes = preview.as_ref().and_then(|p| p.as_ref().ok()).map_or_else(
            String::new,
            crate::backend::transaction_preview::TransactionPreview::changes,
        );
        let (installs, upgrades, removes, purges): (&[String], &[String], &[String], &[String]) =
            match step.kind {
                ApplyKind::Install => (
                    &step.names[..step.install_count],
                    &step.names[step.install_count..],
                    &[],
                    &[],
                ),
                ApplyKind::Update => (&[], &step.names, &[], &[]),
                ApplyKind::Remove => (&[], &[], &step.names, &[]),
                ApplyKind::Purge => (&[], &[], &[], &step.names),
            };
        apply_confirm::confirm(
            Some(state_for_preview.window.upcast_ref()),
            installs,
            upgrades,
            removes,
            purges,
            preview,
            move |confirmed| {
                if !confirmed {
                    flow_for_confirm
                        .borrow_mut()
                        .record_event(ApplyEvent::ConfirmationCancelled);
                    finish_apply(&state_for_confirm, &flow_for_confirm, true);
                    return;
                }
                let state_after_command = state_for_confirm.clone();
                let flow_after_command = flow_for_confirm.clone();
                let names = names_for_command.clone();
                apply_dialog::run_recorded_until_closed(
                    Some(state_for_confirm.window.upcast_ref()),
                    &state_for_confirm.session_dyn,
                    std::slice::from_ref(&command),
                    "Applying Changes",
                    changes.clone(),
                    move |success| {
                        let decision = flow_after_command.borrow_mut().record_event(if success {
                            ApplyEvent::CommandSucceeded
                        } else {
                            ApplyEvent::CommandFailed
                        });
                        if success {
                            let names: std::collections::HashSet<_> =
                                names.iter().cloned().collect();
                            state_after_command.store.set_marks(&names, PkgMark::None);
                        }
                        let state_after_reload = state_after_command.clone();
                        let flow_after_reload = flow_after_command.clone();
                        state_after_command.store.load_async_with_result(
                            move |result| match result {
                                Ok(()) => match decision {
                                    ApplyDecision::Continue => {
                                        run_next_apply_step(
                                            &state_after_reload,
                                            &flow_after_reload,
                                        );
                                    }
                                    ApplyDecision::Stop => {
                                        finish_apply(
                                            &state_after_reload,
                                            &flow_after_reload,
                                            false,
                                        );
                                    }
                                },
                                Err(err) => {
                                    finish_apply(&state_after_reload, &flow_after_reload, true);
                                    show_toast(
                                        &state_after_reload,
                                        &format!("Could not reload package state: {err}"),
                                    );
                                }
                            },
                        );
                    },
                );
            },
        );
    });
}

fn on_apply_clicked(state: &Rc<WindowState>) {
    if actions_blocked(state) {
        return;
    }
    let installs = state.store.marked_names(PkgMark::Install);
    let upgrades = state.store.marked_names(PkgMark::Upgrade);
    let removes = state.store.marked_names(PkgMark::Remove);
    let purges = state.store.marked_names(PkgMark::Purge);

    let steps = apply_steps(installs, upgrades, removes, purges);
    if steps.is_empty() {
        return;
    }
    set_action_busy(state, true);
    let flow = Rc::new(RefCell::new(ApplyFlow {
        steps,
        completed: 0,
        failed: 0,
        stopped: false,
    }));
    run_next_apply_step(state, &flow);
}

fn on_reinstall_requested(state: &Rc<WindowState>, pkgname: &str) {
    if actions_blocked(state) {
        return;
    }
    set_action_busy(state, true);
    let state = state.clone();
    let name = pkgname.to_string();
    state.store.clone().preview_transaction_async(
        vec![PreviewOp::Reinstall(name.clone())],
        move |preview| {
            let changes = preview.as_ref().and_then(|p| p.as_ref().ok()).map_or_else(
                String::new,
                crate::backend::transaction_preview::TransactionPreview::changes,
            );
            let state_for_confirm = state.clone();
            let command = reviewed_command(&format!("REINSTALL {name}"), preview.as_ref());
            apply_confirm::confirm(
                Some(state.window.upcast_ref()),
                std::slice::from_ref(&name),
                &[],
                &[],
                &[],
                preview,
                move |confirmed| {
                    if !confirmed {
                        set_action_busy(&state_for_confirm, false);
                        update_status_bar(&state_for_confirm);
                        return;
                    }
                    let state_after_command = state_for_confirm.clone();
                    apply_dialog::run_recorded_until_closed(
                        Some(state_for_confirm.window.upcast_ref()),
                        &state_for_confirm.session_dyn,
                        std::slice::from_ref(&command),
                        "Reinstalling Package",
                        changes.clone(),
                        move |_success| {
                            let state_after_reload = state_after_command.clone();
                            state_after_command
                                .store
                                .load_async_with_result(move |result| {
                                    set_action_busy(&state_after_reload, false);
                                    update_status_bar(&state_after_reload);
                                    if let Err(err) = result {
                                        show_toast(
                                            &state_after_reload,
                                            &format!("Could not reload package state: {err}"),
                                        );
                                    }
                                });
                        },
                    );
                },
            );
        },
    );
}

fn on_hold_requested(state: &Rc<WindowState>, pkgname: &str, want_hold: bool) {
    let cmd = if want_hold {
        format!("HOLD {pkgname}")
    } else {
        format!("UNHOLD {pkgname}")
    };
    let title = if want_hold {
        "Holding Package"
    } else {
        "Releasing Hold"
    };
    run_maintenance_command(state, &cmd, title);
}

fn held_back_note(held: &[String]) -> String {
    const SHOWN: usize = 5;
    if held.is_empty() {
        return String::new();
    }
    let mut names = held
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if held.len() > SHOWN {
        names.push_str(&format!(", +{} more", held.len() - SHOWN));
    }
    format!(" {} held back: {names}.", held.len())
}

fn on_full_upgrade_clicked(state: &Rc<WindowState>) {
    if actions_blocked(state) {
        return;
    }
    set_action_busy(state, true);
    let state_after_sync = state.clone();
    apply_dialog::run_recorded_until_closed(
        Some(state.window.upcast_ref()),
        &state.session_dyn,
        &["SYNC".to_string()],
        "Syncing Repositories",
        String::new(),
        move |success| {
            state_after_sync.workflows.sync_finished(success);
            if !success {
                set_action_busy(&state_after_sync, false);
                show_toast(
                    &state_after_sync,
                    "Repository sync failed; upgrade was not started.",
                );
                return;
            }
            let state_after_reload = state_after_sync.clone();
            state_after_sync
                .store
                .load_async_with_result(move |result| {
                    if let Err(err) = result {
                        set_action_busy(&state_after_reload, false);
                        show_toast(
                            &state_after_reload,
                            &format!("Could not reload package state: {err}"),
                        );
                        return;
                    }
                    preview_full_upgrade(&state_after_reload);
                });
        },
    );
}

/// A subset from the Updates page. Selection maps onto package marks, so the
/// pending-changes review and the dependency-aware preview apply unchanged:
/// replace the upgrade selection while preserving other queued actions.
fn on_upgrade_selected(state: &Rc<WindowState>, names: &[String]) {
    if actions_blocked(state) || names.is_empty() || !state.store.allows_mark(PkgMark::Upgrade) {
        return;
    }
    let chosen = selected_upgrade_names(names, &state.store.state_and_mark_snapshot());
    // Nothing left to upgrade (e.g. every selected package is queued for
    // another action): keep the existing Upgrade marks rather than drop them.
    if chosen.is_empty() {
        return;
    }
    let stale: HashSet<String> = state
        .store
        .marked_names(PkgMark::Upgrade)
        .into_iter()
        .filter(|name| !chosen.contains(name))
        .collect();
    state.store.set_marks(&stale, PkgMark::None);
    state.store.set_marks(&chosen, PkgMark::Upgrade);
    state.detail_pane.refresh_actions();
    update_status_bar(state);
    show_pending_changes(state);
}

fn selected_upgrade_names(
    names: &[String],
    snapshot: &HashMap<String, (PkgState, PkgMark)>,
) -> HashSet<String> {
    names
        .iter()
        .filter(|name| {
            snapshot.get(*name).is_some_and(|(state, mark)| {
                *state == PkgState::Upgradable && matches!(mark, PkgMark::None | PkgMark::Upgrade)
            })
        })
        .cloned()
        .collect()
}

fn preview_full_upgrade(state: &Rc<WindowState>) {
    let upgrades = state.store.upgradable_names();
    let held_note = held_back_note(&state.store.held_back_names());
    state
        .status_label
        .set_text("Checking full upgrade transaction…");
    let state_for_preview = state.clone();
    #[cfg(feature = "apk")]
    let preview_ops = vec![PreviewOp::FullUpgrade];
    #[cfg(not(feature = "apk"))]
    let preview_ops = vec![PreviewOp::UpdateAll];
    state
        .store
        .preview_transaction_async(preview_ops, move |preview| {
            let state_for_confirm = state_for_preview.clone();
            let changes = preview.as_ref().and_then(|p| p.as_ref().ok()).map_or_else(
                String::new,
                crate::backend::transaction_preview::TransactionPreview::changes,
            );
            if matches!(&preview, Some(Ok(p)) if p.items.is_empty()) {
                set_action_busy(&state_for_preview, false);
                state_for_preview
                    .status_label
                    .set_text(&format!("Everything is already up to date.{held_note}"));
                return;
            }
            let command = reviewed_command("UPGRADE", preview.as_ref());
            apply_confirm::confirm(
                Some(state_for_preview.window.upcast_ref()),
                &[],
                &upgrades,
                &[],
                &[],
                preview,
                move |confirmed| {
                    if !confirmed {
                        set_action_busy(&state_for_confirm, false);
                        update_status_bar(&state_for_confirm);
                        return;
                    }
                    let state_after_upgrade = state_for_confirm.clone();
                    apply_dialog::run_recorded_until_closed(
                        Some(state_for_confirm.window.upcast_ref()),
                        &state_for_confirm.session_dyn,
                        std::slice::from_ref(&command),
                        "Full System Upgrade",
                        changes.clone(),
                        move |success| {
                            let state_after_reload = state_after_upgrade.clone();
                            state_after_upgrade
                                .store
                                .load_async_with_result(move |result| {
                                    set_action_busy(&state_after_reload, false);
                                    match result {
                                        Ok(()) if success => {
                                            show_toast(&state_after_reload, "Upgrade complete.");
                                        }
                                        Ok(()) => show_toast(
                                            &state_after_reload,
                                            "Upgrade failed or was incomplete; see log.",
                                        ),
                                        Err(err) => show_toast(
                                            &state_after_reload,
                                            &format!("Could not reload package state: {err}"),
                                        ),
                                    }
                                });
                        },
                    );
                },
            );
        });
}

fn on_remove_orphans_clicked(state: &Rc<WindowState>) {
    let mut orphans = Vec::new();
    let list = state.store.list();
    let n = list.n_items();
    for i in 0..n {
        if let Some(obj) = crate::backend::package_store::package_obj_at(&list, i) {
            if obj.pkg().is_orphan {
                let pkg = obj.pkg();
                let Some(version) = &pkg.version_installed else {
                    show_toast(state, "Reload packages to review orphan versions.");
                    return;
                };
                orphans.push(format!("{}-{version}", obj.name()));
            }
        }
    }
    if orphans.is_empty() {
        show_toast(state, "No orphaned packages to remove.");
        return;
    }
    orphans.sort();
    // Names travel on a whitespace-separated protocol line.
    if orphans.iter().any(|n| {
        n.is_empty() || n.starts_with('-') || n.chars().any(|c| c.is_whitespace() || c.is_control())
    }) {
        show_toast(
            state,
            "An orphaned package has an unusable name; nothing was removed.",
        );
        return;
    }

    let (dlg, outer) = crate::ui::dialog_util::modal_window(
        "Remove Orphaned Packages?",
        Some(state.window.upcast_ref()),
        true,
        (420, -1),
        10,
    );

    let n = orphans.len();
    let heading = gtk::Label::new(Some(&format!(
        "This removes {} package{} that nothing else depends on anymore:",
        n,
        if n == 1 { "" } else { "s" },
    )));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    outer.append(&heading);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_propagate_natural_height(true);
    scroll.set_max_content_height(360);
    scroll.set_vexpand(true);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    for name in &orphans {
        list.append(&crate::ui::dialog_util::text_list_row(name, false));
    }
    scroll.set_child(Some(&list));
    outer.append(&scroll);

    let (btn_box, cancel_btn) = crate::ui::dialog_util::cancel_button_row(4);
    let remove_btn = gtk::Button::with_label("Remove Orphans");
    remove_btn.add_css_class("destructive-action");
    btn_box.append(&remove_btn);
    outer.append(&btn_box);

    dlg.set_default_widget(Some(&cancel_btn));

    {
        let dlg = dlg.clone();
        cancel_btn.connect_clicked(move |_| dlg.destroy());
    }
    {
        let state = state.clone();
        let dlg = dlg.clone();
        let approved = orphans.clone();
        remove_btn.connect_clicked(move |_| {
            dlg.destroy();
            // Remove exactly the packages listed in the dialog. A bare
            // orphan sweep would remove whatever is orphaned by the time it
            // runs; xbps-remove refuses a listed package that has since
            // gained a dependent.
            run_maintenance_command(
                &state,
                &format!(
                    "REMOVE_ORPHANS @EXPECT {}",
                    approved
                        .iter()
                        .map(|pkg| format!("{pkg}:remove"))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                "Removing Orphaned Packages",
            );
        });
    }

    crate::ui::dialog_util::present_focused(&dlg, &cancel_btn);
}

fn on_reconfigure_all_clicked(state: &Rc<WindowState>) {
    let ask = crate::ui::dialog_util::Confirm {
        title: "Reconfigure All Packages?",
        body: &[crate::ui::dialog_util::Line::Text(
            "This force-reruns the post-install configuration script of every \
             installed package (xbps-reconfigure -fa). It's useful after an \
             interrupted transaction or a libc upgrade, but can take a while \
             on a large system.",
        )],
        action: "Reconfigure All",
        destructive: false,
    };
    let window = state.window.clone();
    let state = state.clone();
    crate::ui::dialog_util::confirm(Some(window.upcast_ref()), &ask, move |confirmed| {
        if confirmed {
            run_maintenance_command(&state, "RECONFIGURE_ALL", "Reconfiguring All Packages");
        }
    });
}

fn run_maintenance_command(state: &Rc<WindowState>, cmd: &str, title: &str) {
    // Every privileged one-off command passes here, from the sidebar, the
    // details pane and confirmation dialogs alike.
    if actions_blocked(state) {
        show_toast(state, BLOCKED_MESSAGE);
        return;
    }
    if cmd.starts_with("DOWNLOAD ") {
        if let Some(warning) = state.store.candidate_warning() {
            show_toast(state, &warning);
            return;
        }
    }
    let state2 = state.clone();
    apply_dialog::run_recorded(
        Some(state.window.upcast_ref()),
        &state.session_dyn,
        &[cmd.to_string()],
        title,
        move |success| {
            show_toast(
                &state2,
                if success {
                    "Done. Reloading\u{2026}"
                } else {
                    "Failed — see log. Reloading\u{2026}"
                },
            );
            do_reload(&state2);
        },
    );
}

fn show_toast(state: &Rc<WindowState>, msg: &str) {
    #[cfg(feature = "adwaita")]
    {
        state.toast_overlay.add_toast(adw::Toast::new(msg));
    }
    #[cfg(not(feature = "adwaita"))]
    {
        state.toasts.show(msg);
    }
}

fn update_status_bar(state: &Rc<WindowState>) {
    let list = state.store.list();
    let total = list.n_items();
    let mut installed = 0;
    let mut upgradable = 0;
    let mut held_back = 0;
    let mut marks = [0usize; 4];
    for index in 0..total {
        if let Some(object) = crate::backend::package_store::package_obj_at(&list, index) {
            let package = object.pkg();
            installed += u32::from(package.state != PkgState::NotInstalled);
            upgradable += u32::from(package.state == PkgState::Upgradable);
            held_back += usize::from(package.is_held_back());
            match package.mark {
                PkgMark::Install => marks[0] += 1,
                PkgMark::Upgrade => marks[1] += 1,
                PkgMark::Remove => marks[2] += 1,
                PkgMark::Purge => marks[3] += 1,
                PkgMark::None => {}
            }
        }
    }
    let marked = marks.iter().sum::<usize>() as u32;
    let page = state.workflows.stack.visible_child_name();
    let candidate_warning = state.store.candidate_warning();
    state
        .status_label
        .set_tooltip_text(candidate_warning.as_deref());
    if candidate_warning.is_some() {
        state
            .status_label
            .set_text("Repository inventory incomplete. Sync or reload to retry.");
    } else if page.as_deref() == Some("updates") {
        state.status_label.set_text(&format!(
            "{upgradable} updates available. {held_back} held back. {marked} marked."
        ));
    } else if page.as_deref() == Some("discover") {
        state.status_label.set_text(&format!(
            "Applications from enabled repositories. {marked} marked."
        ));
    } else if state.pkg_list.has_active_filters() {
        let (total, installed, not_installed) = state.pkg_list.visible_counts();
        state.status_label.set_text(&format!(
            "{total} shown — {installed} installed, {not_installed} not installed.  {marked} marked."
        ));
    } else {
        state.status_label.set_text(&format!(
            "{total} packages.  {installed} installed.  {upgradable} upgradable.  {marked} marked."
        ));
    }
    let [installs, upgrades, removes, purges] = marks;
    let summary = [
        (installs, "install"),
        (upgrades, "upgrade"),
        (removes + purges, "removal"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, noun)| format!("{count} {noun}{}", if count == 1 { "" } else { "s" }))
    .collect::<Vec<_>>()
    .join(" · ");
    state.pending_label.set_markup(&format!(
        "<b>{marked} pending change{}</b>\n<small>{summary}</small>",
        if marked == 1 { "" } else { "s" },
    ));
    state
        .pending_label
        .update_property(&[gtk::accessible::Property::Description(&summary)]);
    state.pending_bar.set_visible(marked > 0);
    if page.as_deref() == Some("discover") {
        state.workflows.discovery.refresh_marks();
    }
    update_apply_button(state, marked);
    update_mark_upgrades_button(state, upgradable);
}

fn update_apply_button(state: &Rc<WindowState>, marked: u32) {
    crate::ui::dialog_util::set_count(
        &state.apply_count_pill,
        (marked > 0).then_some(marked as usize),
    );
    state
        .btn_apply
        .set_sensitive(marked > 0 && !actions_blocked(state));
    state
        .btn_unmark_all
        .set_sensitive(marked > 0 && !actions_blocked(state));
}

fn update_mark_upgrades_button(state: &Rc<WindowState>, upgradable: u32) {
    state.btn_mark_upgrades.set_sensitive(
        upgradable > 0 && !actions_blocked(state) && state.store.allows_mark(PkgMark::Upgrade),
    );
}

fn dispatch_action(state: &Rc<WindowState>, action: crate::ui::filter_sidebar::SidebarAction) {
    use crate::ui::filter_sidebar::SidebarAction;
    if state.action_busy.get() {
        return;
    }
    match action {
        SidebarAction::FullUpgrade => on_full_upgrade_clicked(state),
        SidebarAction::RemoveOrphans => on_remove_orphans_clicked(state),
        SidebarAction::ForceRemove => {
            let names = state
                .pkg_list
                .selected()
                .into_iter()
                .map(|pkg| pkg.name)
                .collect();
            force_remove(state, names);
        }
        SidebarAction::CleanCache => {
            run_maintenance_command(state, "CLEANCACHE", "Cleaning Package Cache");
        }
        SidebarAction::VerifyDb => {
            run_maintenance_command(state, "VERIFY", "Verifying Package Database");
        }
        SidebarAction::Reconfigure => on_reconfigure_all_clicked(state),
        SidebarAction::PurgeKernels => {
            crate::ui::vkpurge_dialog::show(Some(state.window.upcast_ref()), &state.session_dyn);
        }
        SidebarAction::FindOwner => {
            crate::ui::file_owner_dialog::show(Some(state.window.upcast_ref()));
        }
        SidebarAction::Alternatives => {
            crate::ui::alternatives_dialog::show(
                Some(state.window.upcast_ref()),
                &state.session_dyn,
            );
        }
        SidebarAction::History => {
            crate::ui::history_dialog::show(Some(state.window.upcast_ref()));
        }
        SidebarAction::ConfigFiles => {
            crate::ui::config_files_dialog::show(
                Some(state.window.upcast_ref()),
                &state.session_dyn,
            );
        }
        SidebarAction::ManageRepos => {
            let state_for_reload = state.clone();
            crate::ui::repo_manager::show(
                Some(state.window.upcast_ref()),
                &state.session_dyn,
                move || do_reload(&state_for_reload),
            );
        }
    }
}

/// `xbps-remove -F` after an explicit warning; never queued with marks.
fn force_remove(state: &Rc<WindowState>, names: Vec<String>) {
    if actions_blocked(state) {
        show_toast(state, BLOCKED_MESSAGE);
        return;
    }
    let wanted: std::collections::HashSet<String> = names.into_iter().collect();
    let mut removable = Vec::new();
    let mut essential = Vec::new();
    let list = state.store.list();
    for index in 0..list.n_items() {
        if let Some(object) = crate::backend::package_store::package_obj_at(&list, index) {
            let pkg = object.pkg();
            if !wanted.contains(&pkg.name) || pkg.state == PkgState::NotInstalled {
                continue;
            }
            if pkg.essential {
                essential.push(pkg.name.clone());
            } else {
                removable.push(pkg.name.clone());
            }
        }
    }
    if !essential.is_empty() {
        show_toast(
            state,
            &format!(
                "Essential packages are never force-removed: {}",
                essential.join(", ")
            ),
        );
    }
    if removable.is_empty() {
        if essential.is_empty() {
            show_toast(
                state,
                "Select one or more installed packages in the list to force-remove them.",
            );
        }
        return;
    }
    removable.sort();
    let weak = Rc::downgrade(state);
    let command = format!("REMOVE_FORCE {}", removable.join(" "));
    crate::ui::remove_confirm::confirm_force_remove(
        Some(state.window.upcast_ref()),
        &state.store,
        removable,
        move |proceed| {
            if let Some(state) = weak.upgrade() {
                if proceed {
                    run_maintenance_command(&state, &command, "Force-Removing Packages");
                }
            }
        },
    );
}

fn refresh_workflow_packages(state: &Rc<WindowState>) {
    crate::startup::trace("secondary pages preparation started");
    let list = state.store.list();
    let mut packages: Vec<_> = (0..list.n_items())
        .filter_map(|i| {
            crate::backend::package_store::package_obj_at(&list, i)
                .map(|object| object.pkg().clone())
        })
        .collect();
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    state
        .workflows
        .refresh_packages(&packages, state.store.candidate_warning().as_deref());
    crate::startup::trace("secondary pages preparation completed");
}

fn open_package(state: &Rc<WindowState>, name: &str) {
    state.workflows.stack.set_visible_child_name("packages");
    state.search_entry.set_text("");
    state.pkg_list.set_search("");
    state.sidebar.reset_to_all();
    state.btn_toggle_detail_pane.set_active(true);
    if state.pkg_list.select_package_by_name(name) && state.narrow.get() {
        state.workflows.stack.set_visible_child_name("details");
    }
}

fn wire_workflows(state: &Rc<WindowState>) {
    wire_pages(state);
    wire_panels(state);
    wire_page_actions(state);
    wire_package_requests(state);
    wire_resize(state);
    name_controls(state);
}

fn wire_pages(state: &Rc<WindowState>) {
    {
        let weak = Rc::downgrade(state);
        state
            .workflows
            .stack
            .connect_visible_child_name_notify(move |_| {
                if let Some(state) = weak.upgrade() {
                    update_status_bar(&state);
                }
            });
    }

    {
        let weak = Rc::downgrade(state);
        state
            .workflows
            .discover_button
            .connect_visible_notify(move |button| {
                if let Some(state) = weak.upgrade() {
                    if !button.get_visible()
                        && state.workflows.stack.visible_child_name().as_deref() == Some("discover")
                    {
                        state.workflows.stack.set_visible_child_name("packages");
                    }
                }
            });
    }
}

fn wire_panels(state: &Rc<WindowState>) {
    {
        let weak = Rc::downgrade(state);
        state.btn_toggle_detail_pane.connect_toggled(move |button| {
            if let Some(state) = weak.upgrade() {
                state.detail_pane.widget().set_visible(button.is_active());
                if state.narrow.get() {
                    if button.is_active() && state.selected_pkg.borrow().is_some() {
                        state.workflows.stack.set_visible_child_name("details");
                    } else if state.workflows.stack.visible_child_name().as_deref()
                        == Some("details")
                    {
                        state.workflows.stack.set_visible_child_name("packages");
                    }
                }
            }
        });
    }

    {
        let weak = Rc::downgrade(state);
        state.btn_toggle_sidebar.connect_toggled(move |button| {
            if let Some(state) = weak.upgrade() {
                if !state.narrow.get() {
                    state.sidebar.widget().set_visible(button.is_active());
                }
            }
        });
    }
}

fn wire_page_actions(state: &Rc<WindowState>) {
    {
        let weak = Rc::downgrade(state);
        state.workflows.refresh.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                trigger_update(&state, true, false);
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state.workflows.connect_upgrade(move |request| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            match request {
                // Everything included: today's full system upgrade and review.
                UpgradeRequest::All => on_full_upgrade_clicked(&state),
                UpgradeRequest::Selected(names) => on_upgrade_selected(&state, &names),
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state.workflows.history.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                crate::ui::history_dialog::show(Some(state.window.upcast_ref()));
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state
            .workflows
            .discovery
            .connect_store(state.store.clone(), move || {
                if let Some(state) = weak.upgrade() {
                    state.detail_pane.refresh_actions();
                    update_status_bar(&state);
                }
            });
    }
}

fn wire_package_requests(state: &Rc<WindowState>) {
    {
        let weak = Rc::downgrade(state);
        state.pkg_list.connect_force_remove(move |names| {
            if let Some(state) = weak.upgrade() {
                force_remove(&state, names);
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state.workflows.connect_open_package(move |name| {
            if let Some(state) = weak.upgrade() {
                open_package(&state, name);
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        state.pkg_list.connect_reset_filters(move || {
            if let Some(state) = weak.upgrade() {
                state.search_entry.set_text("");
                state.pkg_list.set_search("");
                state.sidebar.reset_to_all();
                update_status_bar(&state);
            }
        });
    }
}

fn wire_resize(state: &Rc<WindowState>) {
    let weak = Rc::downgrade(state);
    state.window.connect_realize(move |window| {
        if let Some(surface) = window.surface() {
            let weak = weak.clone();
            surface.connect_width_notify(move |_| queue_adaptive_layout(weak.clone()));
        }
        queue_adaptive_layout(weak.clone());
    });
}

fn name_controls(state: &Rc<WindowState>) {
    // Explicit names cover controls that become icon-only in narrow windows.
    for (button, label) in [
        (&state.btn_update, "Refresh repositories"),
        (&state.btn_reload, "Reload cached package data"),
        (&state.btn_mark_upgrades, "Mark all updates"),
        (&state.btn_unmark_all, "Clear pending changes"),
        (&state.btn_apply, "Review pending changes"),
    ] {
        button.update_property(&[gtk::accessible::Property::Label(label)]);
    }
    state
        .btn_toggle_detail_pane
        .update_property(&[gtk::accessible::Property::Label("Show package details")]);
    state
        .btn_search_name_only
        .update_property(&[gtk::accessible::Property::Label(
            "Search package names only",
        )]);
    state
        .search_entry
        .update_property(&[gtk::accessible::Property::Label("Search packages")]);
}

// Respond to actual surface resizes instead of keeping the frame clock running
// while idle. Defer reparenting until GTK has finished its current allocation.
fn queue_adaptive_layout(weak: std::rc::Weak<WindowState>) {
    glib::idle_add_local_once(move || {
        if let Some(state) = weak.upgrade() {
            let width = state.window.surface().map_or(0, |surface| surface.width());
            if width > 0 {
                update_adaptive_layout(&state, width);
            }
        }
    });
}

const NARROW_BREAKPOINT: i32 = 1000;

fn update_adaptive_layout(state: &Rc<WindowState>, width: i32) {
    // The desktop header sets the window's minimum width, so the window can
    // never shrink below it; switch just above that wall (theme-dependent).
    if !state.narrow.get() {
        state
            .wide_header_min
            .set(state.header.measure(gtk::Orientation::Horizontal, -1).0);
    }
    // `width` is the surface width, which includes client-side shadows.
    let shadow = state
        .window
        .surface()
        .map_or(0, |surface| (surface.width() - state.window.width()).max(0));
    let narrow = width < NARROW_BREAKPOINT.max(state.wide_header_min.get() + shadow + 24);
    state
        .sidebar
        .place_filters(narrow, &state.filters_button, &state.repositories_button);
    state
        .sidebar
        .widget()
        .set_visible(!narrow && state.btn_toggle_sidebar.is_active());
    state.filter_row.set_visible(narrow);
    state.btn_toggle_sidebar.set_visible(!narrow);
    state.desktop_tools.set_visible(!narrow);
    state
        .search_entry
        .set_width_request(if narrow { 140 } else { 180 });
    state.pkg_list.set_narrow(narrow);
    state.workflows.discovery.set_narrow(narrow);
    if let Some(page) = &state.workflows.flatpak_page {
        page.set_narrow(narrow);
    }
    state.workflows.appimage_page.set_narrow(narrow);
    if state.narrow.replace(narrow) != narrow {
        let detail = state.detail_pane.widget();
        // The header holds navigation on desktop; narrow windows use a bottom bar.
        if narrow {
            state.header.set_title_widget(Some(&gtk::Label::new(None)));
            state.root_box.append(&state.workflows.navigation);
        } else {
            state.root_box.remove(&state.workflows.navigation);
            state
                .header
                .set_title_widget(Some(&state.workflows.navigation));
        }
        if narrow {
            state.right_paned.set_end_child(None::<&gtk::Widget>);
            state.detail_page.append(detail);
            state
                .workflows
                .stack
                .add_named(&state.detail_page, Some("details"));
        } else {
            if state.workflows.stack.visible_child_name().as_deref() == Some("details") {
                state.workflows.stack.set_visible_child_name("packages");
            }
            state.detail_page.remove(detail);
            state.workflows.stack.remove(&state.detail_page);
            state.right_paned.set_end_child(Some(detail));
            let sidebar = if state.sidebar.widget().is_visible() {
                crate::ui::filter_sidebar::FULL_WIDTH
            } else {
                0
            };
            set_right_paned_position(&state.right_paned, width - sidebar);
        }
    }
}

/// The Pending Changes dialog is gone: resume any reload it deferred. The
/// check runs from an idle callback because "Review transaction" destroys the
/// dialog first and only then marks the window busy for its preview.
fn review_closed(state: &Rc<WindowState>) {
    if state.review_open.replace(false) {
        *state.review_dialog.borrow_mut() = None;
        resume_db_check(state);
    }
}

/// A reload replaced the package list: an open Pending Changes dialog would
/// show stale marks, so close it and say why.
fn close_review_after_reload(state: &Rc<WindowState>) {
    let dialog = state
        .review_dialog
        .borrow()
        .as_ref()
        .and_then(glib::WeakRef::upgrade);
    if let Some(dialog) = dialog {
        dialog.destroy();
        show_toast(
            state,
            "Package list reloaded \u{2014} review pending changes again.",
        );
    }
}

fn show_pending_changes(state: &Rc<WindowState>) {
    use crate::ui::dialog_util::{modal_window, present_focused};
    // The dialog lists the marks as they are now and "Review transaction"
    // re-reads them, so nothing may replace the package list underneath it.
    if actions_blocked(state) {
        show_toast(state, BLOCKED_MESSAGE);
        return;
    }
    if state.review_open.get() {
        return;
    }
    state.review_open.set(true);
    let (dialog, content) = modal_window(
        "Pending Changes",
        Some(state.window.upcast_ref()),
        true,
        (600, 460),
        12,
    );
    *state.review_dialog.borrow_mut() = Some(dialog.downgrade());
    let note = gtk::Label::new(Some(if cfg!(feature = "apk") {
        "Review installs first, then upgrades, then removals. Remaining choices stay queued for the next review. The next screen includes dependency and version changes."
    } else {
        "Review installs and upgrades first, then removals. Removals with unused dependencies are reviewed last. Remaining choices stay queued. The next screen includes dependency and version changes."
    }));
    note.set_wrap(true);
    note.set_xalign(0.0);
    content.append(&note);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    for mark in [
        PkgMark::Install,
        PkgMark::Upgrade,
        PkgMark::Remove,
        PkgMark::Purge,
    ] {
        let mut names = state.store.marked_names(mark);
        names.sort();
        for name in names {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let label = gtk::Label::new(Some(&format!(
                "{name} · {}",
                match mark {
                    PkgMark::Install => "Install",
                    PkgMark::Upgrade => "Upgrade",
                    PkgMark::Remove => "Remove",
                    PkgMark::Purge => "Remove with unused dependencies",
                    PkgMark::None => "",
                }
            )));
            label.set_xalign(0.0);
            label.set_hexpand(true);
            label.set_wrap(true);
            let remove = gtk::Button::with_label("Unmark");
            remove.update_property(&[gtk::accessible::Property::Label(&format!("Unmark {name}"))]);
            row.append(&label);
            row.append(&remove);
            list.append(&row);
            let weak = Rc::downgrade(state);
            let row_weak = row.downgrade();
            remove.connect_clicked(move |_| {
                if let Some(state) = weak.upgrade() {
                    state.store.set_mark(&name, PkgMark::None);
                    update_status_bar(&state);
                    state.detail_pane.refresh_actions();
                    if let Some(row) = row_weak.upgrade() {
                        row.set_sensitive(false);
                        row.set_visible(false);
                    }
                }
            });
        }
    }
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_child(Some(&list));
    content.append(&scroll);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Keep editing");
    let review = gtk::Button::with_label("Review transaction");
    review.add_css_class("suggested-action");
    actions.append(&cancel);
    actions.append(&review);
    content.append(&actions);
    {
        // Weak: the buttons are children of the dialog, so a strong
        // reference would keep it (and `review_open`) alive forever.
        let dialog = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }
    {
        let weak = Rc::downgrade(state);
        let dialog = dialog.downgrade();
        review.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.destroy();
            }
            if let Some(state) = weak.upgrade() {
                on_apply_clicked(&state);
            }
        });
    }
    // Every way the dialog can go away (buttons, Escape, the window close
    // button, destroy) must release the reload deferral.
    {
        let weak = Rc::downgrade(state);
        dialog.connect_close_request(move |_| {
            if let Some(state) = weak.upgrade() {
                review_closed(&state);
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(state);
        dialog.connect_unmap(move |_| {
            if let Some(state) = weak.upgrade() {
                review_closed(&state);
            }
        });
        let weak = Rc::downgrade(state);
        dialog.connect_destroy(move |_| {
            if let Some(state) = weak.upgrade() {
                review_closed(&state);
            }
        });
    }
    present_focused(&dialog, &review);
}

#[cfg(all(test, feature = "xbps"))]
pub fn smoke_test_partial_inventory() {
    let candidate = Package {
        name: "candidate".into(),
        state: PkgState::Installed,
        version_installed: Some("1_1".into()),
        version_available: Some("2_1".into()),
        candidate_stale: true,
        ..Package::default()
    };
    let recovered = Package {
        state: PkgState::Upgradable,
        candidate_stale: false,
        ..candidate.clone()
    };
    let store = PackageStore::partial_inventory_fixture(vec![candidate], vec![recovered]);
    let app = gtk::Application::new(
        Some("org.voidlinux.caerus.PartialInventoryTest"),
        gio::ApplicationFlags::NON_UNIQUE,
    );
    app.register(gio::Cancellable::NONE).unwrap();
    let state = build_window_state(&app, WindowGeometry::default(), store.clone(), false);
    let load = || {
        state.btn_reload.emit_clicked();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while store.is_loading() && std::time::Instant::now() < deadline {
            drain_events();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!store.is_loading());
    };
    load();
    assert_eq!(
        store.candidate_warning().as_deref(),
        Some("Fixture repository unavailable.")
    );
    assert!(state.status_label.text().contains("inventory incomplete"));
    assert!(store.package("candidate").unwrap().candidate_stale);
    assert!(!state.btn_mark_upgrades.is_sensitive());
    assert!(state.btn_reload.is_sensitive());
    store.set_mark("candidate", PkgMark::Upgrade);
    assert_eq!(store.count_marked(), 0);
    store.set_mark("candidate", PkgMark::Remove);
    assert_eq!(store.count_marked(), 1);
    load();
    assert!(store.candidate_warning().is_none());
    assert!(!state.status_label.text().contains("inventory incomplete"));
    assert!(state.btn_mark_upgrades.is_sensitive());
    assert_eq!(store.count_marked(), 1);
    state.window.close();
}

/// See `pending_review_lifecycle`; runs inside the single-thread GTK smoke test.
#[cfg(all(test, feature = "xbps"))]
pub fn smoke_test_pending_review() {
    let package = Package {
        name: "candidate".into(),
        state: PkgState::Installed,
        version_installed: Some("1_1".into()),
        ..Package::default()
    };
    let store = PackageStore::repeating_fixture(vec![package]);
    let app = gtk::Application::new(
        Some("org.voidlinux.caerus.PendingReviewTest"),
        gio::ApplicationFlags::NON_UNIQUE,
    );
    app.register(gio::Cancellable::NONE).unwrap();
    let state = build_window_state(&app, WindowGeometry::default(), store.clone(), false);
    store.load_async();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while store.is_loading() && std::time::Instant::now() < deadline {
        drain_events();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!store.is_loading());
    store.set_mark("candidate", PkgMark::Remove);
    pending_review_lifecycle(&state, &store);
    state.window.close();
}

/// Pending Changes must release its reload deferral however it goes away, a
/// change kept meanwhile must reload afterwards, and the dialog cannot open
/// over a load in flight.
#[cfg(all(test, feature = "xbps"))]
fn pending_review_lifecycle(state: &Rc<WindowState>, store: &PackageStore) {
    let pump = || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            drain_events();
            if !store.is_loading() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drain_events();
    };
    let loads = Rc::new(Cell::new(0u32));
    {
        let loads = loads.clone();
        store.connect_load_started(move || loads.set(loads.get() + 1));
    }
    let txn = crate::backend::db_watch::txn_activity();
    let old_change = || {
        let long_ago = crate::backend::db_watch::now_ms().saturating_sub(60_000);
        assert!(state.db_changes.on_event(long_ago, &txn));
    };
    let by_button = |name: &'static str| {
        let dialog = state
            .review_dialog
            .borrow()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap();
        let mut stack = vec![dialog.upcast::<gtk::Widget>()];
        while let Some(widget) = stack.pop() {
            if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                if button.label().as_deref() == Some(name) {
                    button.emit_clicked();
                    return;
                }
            }
            let mut child = widget.first_child();
            while let Some(c) = child {
                child = c.next_sibling();
                stack.push(c);
            }
        }
        panic!("no {name} button");
    };
    let dialog = || {
        state
            .review_dialog
            .borrow()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap()
    };
    for name in ["close", "destroy", "Keep editing"] {
        let before = loads.get();
        old_change();
        show_pending_changes(state);
        assert!(state.review_open.get(), "{name}: dialog opens");
        // The kept change must not reload under the open dialog.
        check_external_db_change(state);
        pump();
        assert_eq!(loads.get(), before, "{name}: no reload while reviewing");
        match name {
            "close" => dialog().close(),
            "destroy" => dialog().destroy(),
            _ => by_button(name),
        }
        pump();
        assert!(!state.review_open.get(), "{name}: deferral released");
        assert_eq!(loads.get(), before + 1, "{name}: deferred reload runs");
    }
    // No dialog over a reload in flight.
    store.load_async();
    assert!(store.is_loading());
    show_pending_changes(state);
    assert!(!state.review_open.get());
    pump();
}

/// Runs what is ready on the main context, with a limit so a source that
/// keeps it busy fails a test instead of hanging it.
#[cfg(test)]
fn drain_events() {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while context.pending() {
        assert!(
            std::time::Instant::now() < deadline,
            "the main context never became idle"
        );
        context.iteration(false);
    }
}

/// Runs inside the existing single-thread GTK smoke test with an unprivileged
/// fixture store. Preview failures are exercised without starting privileged transactions.
#[cfg(test)]
pub fn smoke_test_compact_layout() {
    #[cfg(feature = "xbps")]
    fn button_named(widget: &gtk::Widget, name: &str) -> Option<gtk::Button> {
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            if button.label().as_deref() == Some(name) {
                return Some(button.clone());
            }
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(button) = button_named(&current, name) {
                return Some(button);
            }
            child = current.next_sibling();
        }
        None
    }
    use crate::backend::package::PackageObject;

    fn settle() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(160);
        while std::time::Instant::now() < deadline {
            drain_events();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// For changes that take several frames, whose length depends on the machine.
    fn settle_until(condition: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        settle();
        while !condition() && std::time::Instant::now() < deadline {
            settle();
        }
    }

    fn capture(window: &gtk::ApplicationWindow, name: &str) {
        let Some(directory) = std::env::var_os("CAERUS_SCREENSHOT_DIR") else {
            return;
        };
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory).expect("create requested screenshot directory");
        let snapshot = gtk::Snapshot::new();
        let paintable = gtk::WidgetPaintable::new(Some(window));
        window.queue_draw();
        settle();
        paintable.snapshot(
            &snapshot,
            f64::from(window.width()),
            f64::from(window.height()),
        );
        let node = snapshot
            .to_node()
            .expect("mapped fixture window has a render node");
        window
            .renderer()
            .expect("mapped window has a renderer")
            .render_texture(&node, None)
            .save_to_png(directory.join(format!("{name}.png")))
            .expect("write fixture screenshot");
    }

    let app = gtk::Application::new(
        Some("org.voidlinux.caerus.CompactTest"),
        gio::ApplicationFlags::NON_UNIQUE,
    );
    app.register(gio::Cancellable::NONE)
        .expect("register fixture application");
    let store = PackageStore::new();
    let packages = [
        (
            "firefox",
            "Mozilla Firefox web browser",
            PkgState::Installed,
        ),
        (
            "firefox-esr",
            "Firefox extended support release",
            PkgState::NotInstalled,
        ),
        (
            "firefox-esr-i18n",
            "Language packs for Firefox ESR",
            PkgState::NotInstalled,
        ),
        (
            "firefox-esr-i18n-de",
            "German language pack",
            PkgState::NotInstalled,
        ),
        (
            "firefox-esr-i18n-fr",
            "French language pack",
            PkgState::NotInstalled,
        ),
        (
            "firefox-i18n",
            "Language packs for Firefox",
            PkgState::NotInstalled,
        ),
        (
            "firefox-i18n-en-GB",
            "British English language pack",
            PkgState::NotInstalled,
        ),
        (
            "fd",
            "A simple, fast alternative to find",
            PkgState::NotInstalled,
        ),
        (
            "ripgrep",
            "Search tool that respects ignore files",
            PkgState::NotInstalled,
        ),
        ("nano", "Small, friendly text editor", PkgState::Installed),
    ]
    .into_iter()
    .map(|(name, description, state)| {
        PackageObject::new(Package {
            name: name.into(),
            short_desc: description.into(),
            state,
            version_available: Some("158.0_1".into()),
            version_installed: (state == PkgState::Installed).then(|| "158.0_1".into()),
            repository: Some("https://repo-default.voidlinux.org/current".into()),
            install_size: 311_741_645,
            download_size: 96_783_565,
            ..Package::default()
        })
    })
    .collect::<Vec<_>>();
    store.list().splice(0, 0, &packages);
    let state = build_window_state(
        &app,
        WindowGeometry {
            width: 1440,
            height: 940,
            ..WindowGeometry::default()
        },
        store.clone(),
        false,
    );
    state.sidebar.set_available_repositories(
        vec!["https://repo-default.voidlinux.org/current".into()],
        &Default::default(),
    );
    state.search_entry.set_text("firefox");
    state.pkg_list.set_search("firefox");
    store.set_mark("ripgrep", PkgMark::Install);
    store.set_mark("fd", PkgMark::Install);
    store.set_mark("nano", PkgMark::Remove);
    update_status_bar(&state);
    state.window.present();
    settle();
    assert!(!state.narrow.get());
    assert!(
        state.sidebar.widget().width() <= 260,
        "sidebar must leave room for content"
    );
    assert!(
        state.detail_pane.widget().get_visible(),
        "the detail pane follows its toggle, as in 0.7"
    );
    // Rapid selection changes queue metadata replies while rows are recycled.
    for _ in 0..100 {
        for name in ["firefox", "firefox-esr", "firefox-esr-i18n-de"] {
            assert!(state.pkg_list.select_package_by_name(name));
            drain_events();
        }
    }
    assert!(state.pkg_list.select_package_by_name("firefox"));
    settle();
    assert_eq!(
        state
            .selected_pkg
            .borrow()
            .as_ref()
            .map(|pkg| pkg.name.as_str()),
        Some("firefox")
    );
    assert!(state.pending_bar.is_visible());
    assert!(state.btn_apply.is_sensitive());
    assert_eq!(state.pkg_list.visible_counts().0, 7);
    assert_eq!(
        state.detail_pane.widget().parent(),
        Some(state.right_paned.clone().upcast())
    );
    state.search_entry.grab_focus();
    assert!(
        search_has_focus(&state),
        "search delegates keyboard focus to its text child"
    );
    state.pkg_list.assert_compact_layout();
    capture(&state.window, "compact-wide");

    // Esc and Ctrl+F belong to an open store tab before the package search.
    let tab = || state.workflows.stack.visible_child_name();
    #[cfg(feature = "appimage")]
    {
        let store_pages = state.workflows.appimage_page.open_app_for_test();
        state.workflows.stack.set_visible_child_name("appimage");
        settle();
        assert_eq!(store_pages.visible_child_name().as_deref(), Some("app"));
        assert!(escape(&state));
        assert_eq!(store_pages.visible_child_name().as_deref(), Some("explore"));
        assert_eq!(state.search_entry.text(), "firefox");
        assert_eq!(tab().as_deref(), Some("appimage"));

        find(&state);
        settle();
        assert_eq!(tab().as_deref(), Some("appimage"));
        assert!(
            gtk::prelude::GtkWindowExt::focus(&state.window)
                .and_then(|focus| focus.ancestor(gtk::SearchEntry::static_type()))
                .is_some_and(|entry| entry.is_ancestor(state.workflows.appimage_page.widget())),
            "Ctrl+F must focus the store tab's own search"
        );
    }
    state.workflows.stack.set_visible_child_name("packages");
    settle();
    find(&state);
    settle();
    assert!(search_has_focus(&state));
    assert!(escape(&state));
    assert_eq!(state.search_entry.text(), "");
    assert!(!escape(&state), "nothing is left to undo");
    // The focused entry keeps Esc from the window and clears itself.
    state.search_entry.set_text("firefox");
    state.pkg_list.set_search("firefox");
    state.search_entry.emit_by_name::<()>("stop-search", &[]);
    assert_eq!(state.search_entry.text(), "");
    assert_eq!(state.pkg_list.visible_counts().0, store.list().n_items());
    state.search_entry.emit_by_name::<()>("stop-search", &[]);
    assert_eq!(tab().as_deref(), Some("packages"));
    state.search_entry.set_text("firefox");
    state.pkg_list.set_search("firefox");

    // Desktop filters live in the restored sidebar and remain live after resizing.
    assert!(state.sidebar.widget().is_visible());
    assert_eq!(
        state
            .sidebar
            .section_widget(crate::ui::filter_sidebar::Section::Filters)
            .parent(),
        state
            .sidebar
            .section_widget(crate::ui::filter_sidebar::Section::Maintenance)
            .parent()
    );
    let filters = state.sidebar.preset_list_for_test();
    filters.select_row(filters.row_at_index(1).as_ref());
    assert_eq!(state.pkg_list.visible_counts().0, 1);
    assert_eq!(
        state
            .filters_button
            .child()
            .and_downcast::<gtk::Label>()
            .as_ref()
            .map(gtk::Label::text)
            .as_deref(),
        Some("Installed")
    );
    state.sidebar.reset_to_all();
    assert_eq!(
        state
            .filters_button
            .child()
            .and_downcast::<gtk::Label>()
            .as_ref()
            .map(gtk::Label::text)
            .as_deref(),
        Some("All packages")
    );
    assert_eq!(state.pkg_list.visible_counts().0, 7);

    // A long repository URL must not force a wider window.
    crate::ui::filter_sidebar::set_filter_button_label(
        &state.repositories_button,
        "https://a-repository-with-a-long-hostname.example.org/extra/packages/x86_64/current",
    );
    // Exercise real resize allocation as well as the resulting reparenting.
    // Cross the breakpoint before requesting the final narrow size: native
    // window managers first honor the current header's minimum width.
    state.window.set_default_size(900, 760);
    settle();
    assert!(
        state.window.measure(gtk::Orientation::Horizontal, -1).0 <= 640,
        "the narrow layout must permit a 640px window: header {}",
        state.header.measure(gtk::Orientation::Horizontal, -1).0,
    );
    state.window.set_default_size(640, 760);
    settle();
    assert!(state.narrow.get());
    assert!(state.filter_row.is_visible());
    assert!(!state.sidebar.widget().is_visible());
    // A running apply sequence locks every entry point, including the
    // narrow actions menu and the review bar.
    set_action_busy(&state, true);
    for (name, widget) in [
        ("pages", state.workflows.stack.upcast_ref::<gtk::Widget>()),
        ("narrow filters", state.filter_row.upcast_ref()),
        ("review bar", state.pending_bar.upcast_ref()),
        ("sidebar", state.sidebar.widget().upcast_ref()),
    ] {
        assert!(!widget.is_sensitive(), "{name} must be locked while busy");
    }
    let windows = gtk::Window::list_toplevels().len();
    dispatch_action(&state, crate::ui::filter_sidebar::SidebarAction::FindOwner);
    settle();
    assert_eq!(
        gtk::Window::list_toplevels().len(),
        windows,
        "actions must not open while busy"
    );
    set_action_busy(&state, false);
    // APK has no reinstall: its preview refuses one before any dialog.
    #[cfg(feature = "xbps")]
    {
        let marked_before = state.store.count_marked();
        on_reinstall_requested(&state, "caerus-nonexistent-preview-fixture");
        assert!(state.action_busy.get());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let dialog = loop {
            settle();
            if let Some(dialog) = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
                .find(|window| window.title().as_deref() == Some("Confirm Changes"))
            {
                break dialog;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "reinstall must open a preview confirmation"
            );
        };
        assert!(!button_named(dialog.upcast_ref(), "Preview required")
            .unwrap()
            .is_sensitive());
        button_named(dialog.upcast_ref(), "Cancel")
            .unwrap()
            .emit_clicked();
        assert!(!state.action_busy.get());
        assert_eq!(state.store.count_marked(), marked_before);
        assert!(state.workflows.stack.is_sensitive());
        assert!(state.pending_bar.is_sensitive());
    }
    assert!(
        state.window.width() <= 660,
        "content should fit narrow width: window {}, header {}, filters {}, navigation {}, table {}",
        state.window.width(), state.header.width(), state.filter_row.width(),
        state.workflows.navigation.width(), state.right_paned.width(),
    );
    crate::ui::filter_sidebar::set_filter_button_label(
        &state.repositories_button,
        "All repositories",
    );
    assert_eq!(
        state.detail_pane.widget().parent(),
        Some(state.detail_page.clone().upcast())
    );
    assert!(state.pkg_list.select_package_by_name("firefox-esr"));
    settle();
    assert_eq!(
        state.workflows.stack.visible_child_name().as_deref(),
        Some("details")
    );
    capture(&state.window, "compact-narrow-details");
    state.workflows.stack.set_visible_child_name("packages");
    settle();
    capture(&state.window, "compact-narrow");
    assert_eq!(
        store.count_marked(),
        3,
        "resizing and selection must preserve the queue"
    );

    state.window.set_default_size(1440, 940);
    // The first wide frame still has the divider placed from an estimate; the
    // next one corrects it against the real width.
    let details_restored = || {
        !state.narrow.get()
            && state.right_paned.position()
                == state.right_paned.width() - VERTICAL_PANEL_DETAIL_WIDTH
    };
    settle_until(details_restored);
    assert!(!state.narrow.get());
    assert_eq!(
        state.detail_pane.widget().parent(),
        Some(state.right_paned.clone().upcast())
    );
    assert_eq!(store.count_marked(), 3);
    assert!(
        state.detail_pane.widget().width() >= 260,
        "returning to wide layout must restore room for package details: inspector {}, paned {}, position {}",
        state.detail_pane.widget().width(), state.right_paned.width(), state.right_paned.position(),
    );
    // Widening behind another page must not size the hidden paned from its
    // stale narrow width. By way of 900x760 again: the wide header does not
    // fit in 640, and only the narrow layout lets the window get that small.
    state.window.set_default_size(900, 760);
    settle();
    state.window.set_default_size(640, 760);
    let narrowed = || state.narrow.get() && state.right_paned.width() <= 660;
    settle_until(narrowed);
    assert!(narrowed(), "the window must be narrow before it widens");
    state.workflows.stack.set_visible_child_name("updates");
    settle();
    state.window.set_default_size(1440, 940);
    settle_until(|| !state.narrow.get());
    assert!(!state.narrow.get(), "the window must widen behind Updates");
    settle();
    state.workflows.stack.set_visible_child_name("packages");
    settle_until(|| state.right_paned.width() > 1000 && details_restored());
    let details = state.detail_pane.widget().width();
    assert!(
        (260..=VERTICAL_PANEL_DETAIL_WIDTH).contains(&details),
        "widening on another page must keep the details width: inspector {}, paned {}, position {}",
        details,
        state.right_paned.width(),
        state.right_paned.position(),
    );
    assert!(state.pkg_list.select_package_by_name("firefox"));
    #[cfg(feature = "adwaita")]
    let previous_scheme = {
        let manager = adw::StyleManager::default();
        let previous = manager.color_scheme();
        manager.set_color_scheme(adw::ColorScheme::ForceDark);
        previous
    };
    #[cfg(not(feature = "adwaita"))]
    let previous_scheme = {
        let settings = gtk::Settings::default().expect("GTK settings available on test display");
        let previous = settings.is_gtk_application_prefer_dark_theme();
        settings.set_gtk_application_prefer_dark_theme(true);
        previous
    };
    settle();
    capture(&state.window, "compact-dark");
    #[cfg(feature = "adwaita")]
    adw::StyleManager::default().set_color_scheme(previous_scheme);
    #[cfg(not(feature = "adwaita"))]
    gtk::Settings::default()
        .unwrap()
        .set_gtk_application_prefer_dark_theme(previous_scheme);
    let unfinished = Unfinished::begin();
    state.window.close();
    settle();
    assert!(state.window.is_visible(), "closed during AppImage work");
    drop(unfinished);
    // Destroy directly: the test never writes the user's saved geometry.
    state.window.destroy();

    // A saved narrow size must fit immediately, before a desktop allocation.
    let saved_narrow = build_window_state(
        &app,
        WindowGeometry {
            width: 640,
            height: 760,
            ..WindowGeometry::default()
        },
        PackageStore::new(),
        false,
    );
    saved_narrow.window.present();
    settle();
    assert!(saved_narrow.narrow.get());
    assert!(
        saved_narrow.window.width() <= 660,
        "restored narrow windows must fit"
    );
    saved_narrow.window.destroy();

    // Opt in only on a machine with repository metadata: no sync or helper is used.
    if std::env::var_os("CAERUS_TEST_LOCAL_STARTUP").is_some() {
        let store = PackageStore::new();
        let completed = Rc::new(std::cell::Cell::new(None));
        let observed = completed.clone();
        store.connect_load_finished(move |count| observed.set(Some(count)));
        let state = build_window_state(
            &app,
            WindowGeometry {
                width: 1440,
                height: 940,
                ..WindowGeometry::default()
            },
            store.clone(),
            true,
        );
        state.window.present();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while completed.get().is_none() && std::time::Instant::now() < deadline {
            settle();
        }
        let count = completed
            .get()
            .expect("cached repository data should load without a refresh");
        assert!(
            count > 0,
            "local repository metadata is required for this opt-in test"
        );
        assert_eq!(state.pkg_list.visible_counts().0, count);
        assert!(!state.sync_at_launch.get());
        state.pkg_list.assert_cached_rows_survive_refresh();
        capture(&state.window, "cached-startup");
        if state.pkg_list.select_package_by_name("firefox") {
            settle();
            capture(&state.window, "compact-inventory");
        }
        completed.set(None);
        store.load_async();
        assert_eq!(
            state.pkg_list.visible_counts().0,
            count,
            "reload must retain existing packages"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while completed.get().is_none() && std::time::Instant::now() < deadline {
            settle();
        }
        assert_eq!(
            completed.get(),
            Some(count),
            "a local reload should not be needed to discover more packages"
        );
        state.workflows.discover_button.set_active(true);
        settle();
        capture(&state.window, "discover-sections");
        state.workflows.discovery.show_for_test("Graphics", "");
        settle();
        capture(&state.window, "discover-category");
        if state.workflows.discovery.show_for_test("", "gimp") {
            settle();
            capture(&state.window, "discover-app");
        }
        state.window.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_upgrades_preserve_other_marks_and_ignore_old_rows() {
        let snapshot = HashMap::from([
            ("new".into(), (PkgState::Upgradable, PkgMark::None)),
            ("already".into(), (PkgState::Upgradable, PkgMark::Upgrade)),
            ("remove".into(), (PkgState::Upgradable, PkgMark::Remove)),
            ("purge".into(), (PkgState::Upgradable, PkgMark::Purge)),
            ("install".into(), (PkgState::Upgradable, PkgMark::Install)),
            ("installed".into(), (PkgState::Installed, PkgMark::None)),
        ]);
        let names = [
            "new",
            "already",
            "remove",
            "purge",
            "install",
            "installed",
            "gone",
        ]
        .map(str::to_string);
        assert_eq!(
            selected_upgrade_names(&names, &snapshot),
            HashSet::from(["new".into(), "already".into()])
        );
    }

    fn three_step_flow() -> ApplyFlow {
        ApplyFlow {
            steps: apply_steps(
                vec!["install-me".into()],
                vec![],
                vec!["remove-me".into()],
                vec!["purge-me".into()],
            ),
            completed: 0,
            failed: 0,
            stopped: false,
        }
    }

    #[test]
    fn successful_apply_step_allows_next_group() {
        let mut flow = three_step_flow();
        assert_eq!(flow.next_step().unwrap().command, "INSTALL install-me");
        assert_eq!(
            flow.record_event(ApplyEvent::CommandSucceeded),
            ApplyDecision::Continue
        );
        assert_eq!(flow.next_step().unwrap().command, "REMOVE remove-me");
        assert_eq!(flow.completed, 1);
        assert_eq!(flow.failed, 0);
    }

    #[test]
    fn failed_apply_step_stops_before_remaining_groups() {
        let mut flow = three_step_flow();
        assert_eq!(flow.next_step().unwrap().command, "INSTALL install-me");
        assert_eq!(
            flow.record_event(ApplyEvent::CommandFailed),
            ApplyDecision::Stop
        );
        assert!(flow.next_step().is_none());
        assert_eq!(flow.steps.len(), 2);
        assert_eq!(flow.completed, 0);
        assert_eq!(flow.failed, 1);
    }

    #[test]
    fn cancelled_apply_stops_with_remaining_groups_untouched() {
        let mut flow = three_step_flow();
        assert_eq!(flow.next_step().unwrap().command, "INSTALL install-me");
        assert_eq!(
            flow.record_event(ApplyEvent::ConfirmationCancelled),
            ApplyDecision::Stop
        );
        assert!(flow.next_step().is_none());
        assert_eq!(flow.steps.len(), 2);
        assert_eq!(flow.completed, 0);
        assert_eq!(flow.failed, 0);
    }

    #[test]
    fn apply_groups_match_separate_helper_transactions() {
        let mut steps = apply_steps(
            vec!["new".into()],
            vec!["old".into()],
            vec!["remove-me".into()],
            vec!["purge-me".into()],
        );
        let install = steps.pop_front().unwrap();
        if cfg!(feature = "apk") {
            assert_eq!(install.command, "INSTALL new");
            assert_eq!(install.install_count, 1);
            assert!(
                matches!(install.preview_ops().as_slice(), [PreviewOp::Install(name)] if name == "new")
            );

            let update = steps.pop_front().unwrap();
            assert_eq!(update.command, "UPDATE old");
            assert!(matches!(
                update.preview_ops().as_slice(),
                [PreviewOp::Update(name)] if name == "old"
            ));
        } else {
            assert_eq!(install.command, "INSTALL new old");
            assert_eq!(install.install_count, 1);
            assert!(matches!(install.preview_ops().as_slice(),
                [PreviewOp::Install(a), PreviewOp::Install(b)] if a == "new" && b == "old"));
        }

        let remove = steps.pop_front().unwrap();
        assert_eq!(remove.command, "REMOVE remove-me");
        assert!(
            matches!(remove.preview_ops().as_slice(), [PreviewOp::Remove(name)] if name == "remove-me")
        );

        let purge = steps.pop_front().unwrap();
        assert_eq!(purge.command, "PURGE purge-me");
        assert!(
            matches!(purge.preview_ops().as_slice(), [PreviewOp::Purge(name)] if name == "purge-me")
        );
        assert!(steps.is_empty());
    }

    #[test]
    fn apply_omits_empty_groups() {
        let steps = apply_steps(vec![], vec![], vec!["remove-me".into()], vec![]);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps.front().unwrap().command, "REMOVE remove-me");
    }

    #[test]
    fn appearance_settings_parse_save_and_keep_old_files_loading() {
        let mut old = WindowGeometry::default();
        old.apply_contents("width=900\nheight=700\nsync_at_launch=1\n");
        assert_eq!(old.width, 900);
        assert!(old.sync_at_launch);
        assert_eq!(old.color_scheme, ColorScheme::System);
        assert_eq!(old.theme, BuiltinTheme::System);

        assert!(old.desktop_accent, "the accent option defaults on");
        let mut current = WindowGeometry::default();
        current.apply_contents("color_scheme=dark\ntheme=caerus\ndesktop_accent=0\nwidth=1000\n");
        assert!(!current.desktop_accent);
        assert_eq!(current.color_scheme, ColorScheme::Dark);
        assert_eq!(current.theme, BuiltinTheme::Caerus);
        assert_eq!(current.width, 1000);

        let mut bad = WindowGeometry::default();
        bad.apply_contents("color_scheme=purple\ntheme=\nunknown=1\n=\nnoequals\n");
        assert_eq!(bad.color_scheme, ColorScheme::System);
        assert_eq!(bad.theme, BuiltinTheme::System);

        let mut round = WindowGeometry::default();
        round.apply_contents(&current.contents());
        assert_eq!(round.color_scheme, ColorScheme::Dark);
        assert_eq!(round.theme, BuiltinTheme::Caerus);
        assert!(!round.desktop_accent);
        assert_eq!(round.width, 1000);
        assert!(current.contents().contains("color_scheme=dark\n"));
    }

    #[test]
    fn held_back_note_lists_and_truncates() {
        assert_eq!(held_back_note(&[]), "");
        assert_eq!(
            held_back_note(&["a".to_string(), "b".to_string()]),
            " 2 held back: a, b."
        );
        let many: Vec<String> = (0..7).map(|i| format!("p{i}")).collect();
        assert_eq!(
            held_back_note(&many),
            " 7 held back: p0, p1, p2, p3, p4, +2 more."
        );
    }
}
