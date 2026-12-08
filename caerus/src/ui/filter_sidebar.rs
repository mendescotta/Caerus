use crate::backend::custom_filters::{ActiveFilter, CustomFilters, FilterKind};
use crate::backend::package::FilterMode;
use crate::backend::repo_names::{display_repo, RepoNames};
use crate::ui::custom_filters_dialog;
use crate::ui::dialog_util::{modal_window, present_focused};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

type FilterChangedCbs = RefCell<Vec<Box<dyn Fn(ActiveFilter)>>>;
type RepositoryChangedCbs = RefCell<Vec<Box<dyn Fn(Option<String>)>>>;
type ActionCbs = RefCell<Vec<Box<dyn Fn(SidebarAction)>>>;

const NUM_PRESET_ROWS: i32 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarAction {
    FullUpgrade,
    RemoveOrphans,
    ForceRemove,
    CleanCache,
    VerifyDb,
    Reconfigure,
    PurgeKernels,
    FindOwner,
    Alternatives,
    History,
    ManageRepos,
    ConfigFiles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Filters,
    Repositories,
    Maintenance,
    Tools,
}

impl Section {
    pub const ALL: [Self; 4] = [
        Self::Filters,
        Self::Repositories,
        Self::Maintenance,
        Self::Tools,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Filters => "FILTERS",
            Self::Repositories => "REPOSITORIES",
            Self::Maintenance => "MAINTENANCE",
            Self::Tools => "TOOLS",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Filters => 0,
            Self::Repositories => 1,
            Self::Maintenance => 2,
            Self::Tools => 3,
        }
    }
}

const MAINT_ACTIONS: &[(&str, &str, SidebarAction)] = &[
    (
        "software-update-available-symbolic",
        "Full System Upgrade\u{2026}",
        SidebarAction::FullUpgrade,
    ),
    (
        "user-trash-symbolic",
        "Remove Orphans\u{2026}",
        SidebarAction::RemoveOrphans,
    ),
    (
        "edit-delete-symbolic",
        "Force Remove Selected\u{2026}",
        SidebarAction::ForceRemove,
    ),
    (
        "edit-clear-all-symbolic",
        "Clean Package Cache",
        SidebarAction::CleanCache,
    ),
    (
        "security-high-symbolic",
        "Verify Package Database",
        SidebarAction::VerifyDb,
    ),
    (
        "applications-utilities-symbolic",
        "Reconfigure Packages\u{2026}",
        SidebarAction::Reconfigure,
    ),
    (
        "application-x-firmware-symbolic",
        "Purge Old Kernels\u{2026}",
        SidebarAction::PurgeKernels,
    ),
];

const TOOLS_ACTIONS: &[(&str, &str, &str, SidebarAction)] = &[
    (
        "edit-find-symbolic",
        "Find Owning Package\u{2026}",
        "Look up which installed package owns a given file path",
        SidebarAction::FindOwner,
    ),
    (
        "object-flip-horizontal-symbolic",
        "Alternatives\u{2026}",
        "Manage system alternative groups — switch which provider is active for a given command or service",
        SidebarAction::Alternatives,
    ),
    (
        "network-server-symbolic",
        "Manage Repositories\u{2026}",
        "Add, remove, or reorder package sources used for syncing and installing",
        SidebarAction::ManageRepos,
    ),
    (
        "document-open-recent-symbolic",
        "Transaction History\u{2026}",
        "Browse past install, remove, and upgrade transactions",
        SidebarAction::History,
    ),
    (
        "applications-system-symbolic",
        "Configuration Files\u{2026}",
        "Review configuration files the package manager left next to ones you modified",
        SidebarAction::ConfigFiles,
    ),
];

/// Why an action is unavailable on this backend, if it is.
fn unavailable_reason(action: SidebarAction) -> Option<&'static str> {
    if !cfg!(feature = "apk") {
        return None;
    }
    match action {
        SidebarAction::FullUpgrade
        | SidebarAction::FindOwner
        | SidebarAction::ManageRepos
        | SidebarAction::History
        | SidebarAction::ConfigFiles => None,
        SidebarAction::Alternatives => Some("System alternatives are not provided by APK"),
        _ => Some("This maintenance action is specific to XBPS"),
    }
}

struct SectionWidgets {
    container: gtk::Box,
    revealer: gtk::Revealer,
    triangle: gtk::Label,
    header: gtk::Box,
    rail_separator: gtk::Separator,
}

struct Inner {
    widget: gtk::Box,
    preset_lb: gtk::ListBox,
    edit_filters_lb: gtk::ListBox,
    custom_filters: Rc<RefCell<CustomFilters>>,
    repo_lb: gtk::ListBox,
    repo_names: RefCell<Vec<String>>,
    all_repos: RefCell<Vec<(String, bool)>>,
    show_stale: std::cell::Cell<bool>,
    display_names: RefCell<RepoNames>,
    maint_lb: gtk::ListBox,
    tools_lb: gtk::ListBox,
    on_filter_changed: FilterChangedCbs,
    on_repository_changed: RepositoryChangedCbs,
    on_action: ActionCbs,
    sections: [SectionWidgets; 4],
    expanded_snapshot: RefCell<[bool; 4]>,
    minimal: std::cell::Cell<bool>,
}

/// Keep long custom filter names and repository URLs from widening the window.
pub fn set_filter_button_label(button: &gtk::MenuButton, text: &str) {
    let label = button
        .child()
        .and_downcast::<gtk::Label>()
        .unwrap_or_else(|| {
            let label = gtk::Label::new(None);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(20);
            button.set_child(Some(&label));
            button.set_always_show_arrow(true);
            label
        });
    label.set_text(text);
    button.update_property(&[gtk::accessible::Property::Label(text)]);
    button.set_tooltip_text(Some(text));
}

pub fn filter_label(filter: &ActiveFilter) -> String {
    match filter {
        ActiveFilter::Custom { name, .. } => name.clone(),
        ActiveFilter::Preset(mode) => match mode {
            FilterMode::All => "All packages",
            FilterMode::Installed => "Installed",
            FilterMode::NotInstalled => "Not installed",
            FilterMode::Upgradable => "Upgradable",
            FilterMode::OnHold => "On hold",
            FilterMode::Marked => "Pending changes",
            FilterMode::Orphaned => "Orphaned",
            FilterMode::RepoLocked => "Repository locked",
            FilterMode::Unmaintained => "Unmaintained",
        }
        .to_string(),
    }
}

fn repo_display_text(inner: &Inner, url: &str) -> String {
    inner
        .display_names
        .borrow()
        .get(url)
        .map_or_else(|| display_repo(url).to_string(), str::to_string)
}

#[derive(Clone)]
pub struct FilterSidebar {
    inner: Rc<Inner>,
}

fn build_section(title: &str, content: &impl IsA<gtk::Widget>) -> SectionWidgets {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    header.set_margin_top(8);
    header.set_margin_bottom(2);
    header.add_css_class("section-header");

    let triangle = gtk::Label::new(Some("\u{25be}"));
    triangle.set_width_chars(2);
    header.append(&triangle);

    let title_label = gtk::Label::new(Some(title));
    title_label.set_xalign(0.0);
    title_label.set_hexpand(true);
    header.append(&title_label);

    let revealer = gtk::Revealer::new();
    revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
    revealer.set_reveal_child(true);
    revealer.set_child(Some(content));

    {
        let gesture = gtk::GestureClick::new();
        let revealer = revealer.clone();
        let triangle = triangle.clone();
        gesture.connect_released(move |_, _, _, _| {
            let expand = !revealer.reveals_child();
            revealer.set_reveal_child(expand);
            triangle.set_text(if expand { "\u{25be}" } else { "\u{25b8}" });
        });
        header.add_controller(gesture);
    }

    let rail_separator = gtk::Separator::new(gtk::Orientation::Horizontal);
    rail_separator.set_visible(false);
    rail_separator.set_margin_top(4);
    rail_separator.set_margin_bottom(4);

    container.append(&header);
    container.append(&rail_separator);
    container.append(&revealer);

    SectionWidgets {
        container,
        revealer,
        triangle,
        header,
        rail_separator,
    }
}

fn make_action_row(icon: &str, label: &str) -> gtk::ListBoxRow {
    make_row(icon, label)
}

fn make_row(icon: &str, label: &str) -> gtk::ListBoxRow {
    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row_box.set_margin_start(8);
    row_box.set_margin_end(8);
    row_box.set_margin_top(5);
    row_box.set_margin_bottom(5);
    row_box.append(&gtk::Image::from_icon_name(icon));
    let l = gtk::Label::new(Some(label));
    l.set_xalign(0.0);
    l.set_hexpand(true);
    l.set_max_width_chars(24);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    row_box.append(&l);

    let row = gtk::ListBoxRow::new();
    row.update_property(&[gtk::accessible::Property::Label(label)]);
    row.set_child(Some(&row_box));
    row.set_tooltip_text(Some(label));
    row
}

fn make_custom_filter_row(name: &str, kind: FilterKind) -> gtk::ListBoxRow {
    let icon = match kind {
        FilterKind::Exclude => "list-remove-symbolic",
        FilterKind::IncludeOnly => "object-select-symbolic",
    };
    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row_box.set_margin_start(8);
    row_box.set_margin_end(8);
    row_box.set_margin_top(5);
    row_box.set_margin_bottom(5);
    row_box.append(&gtk::Image::from_icon_name(icon));
    let l = gtk::Label::new(Some(name));
    l.set_xalign(0.0);
    l.set_hexpand(true);
    l.set_max_width_chars(24);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    row_box.append(&l);

    let row = gtk::ListBoxRow::new();
    row.update_property(&[gtk::accessible::Property::Label(name)]);
    row.set_child(Some(&row_box));
    row.set_tooltip_text(Some(name));
    row
}

fn make_text_row(label: &str) -> gtk::ListBoxRow {
    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row_box.set_margin_start(8);
    row_box.set_margin_end(8);
    row_box.set_margin_top(5);
    row_box.set_margin_bottom(5);
    row_box.append(&gtk::Image::from_icon_name("network-server-symbolic"));
    let l = gtk::Label::new(Some(label));
    l.set_xalign(0.0);
    l.set_hexpand(true);
    l.set_max_width_chars(24);
    l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    row_box.append(&l);

    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&row_box));
    row.set_tooltip_text(Some(label));
    row
}

fn build_repo_row(inner: &Rc<Inner>, url: String, stale: bool) -> gtk::ListBoxRow {
    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row_box.set_margin_start(8);
    row_box.set_margin_end(8);
    row_box.set_margin_top(5);
    row_box.set_margin_bottom(5);
    row_box.append(&gtk::Image::from_icon_name("network-server-symbolic"));

    let l = gtk::Label::new(Some(&repo_display_text(inner, &url)));
    l.set_xalign(0.0);
    l.set_hexpand(true);
    l.set_max_width_chars(24);
    l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    if stale {
        l.add_css_class("dim-label");
    }
    row_box.append(&l);

    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&row_box));
    if stale {
        row.set_tooltip_text(Some(&format!(
            "{url}\nNot currently configured — packages were installed from it in the past"
        )));
    } else {
        row.set_tooltip_text(Some(&url));
    }

    let gesture = gtk::GestureClick::new();
    gesture.set_button(gtk::gdk::BUTTON_SECONDARY);
    let inner = inner.clone();
    let label = l.clone();
    gesture.connect_pressed(move |g, _n_press, _x, _y| {
        let Some(widget) = g.widget() else { return };
        let root = widget.root().and_downcast::<gtk::Window>();
        show_rename_dialog(root, &inner, url.clone(), &label);
    });
    row_box.add_controller(gesture);

    row
}

fn show_rename_dialog(
    parent: Option<gtk::Window>,
    inner: &Rc<Inner>,
    url: String,
    label: &gtk::Label,
) {
    let (dlg, outer) = modal_window("Rename Repository", parent.as_ref(), false, (380, -1), 10);

    let url_label = gtk::Label::new(Some(&url));
    url_label.set_xalign(0.0);
    url_label.set_wrap(true);
    url_label.set_selectable(true);
    url_label.add_css_class("dim-label");
    outer.append(&url_label);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some(display_repo(&url)));
    if let Some(current) = inner.display_names.borrow().get(&url) {
        entry.set_text(current);
    }
    entry.set_activates_default(true);
    outer.append(&entry);

    let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_box.set_halign(gtk::Align::End);
    btn_box.set_margin_top(4);
    let reset_btn = gtk::Button::with_label("Reset to Default");
    let cancel_btn = gtk::Button::with_label("Cancel");
    let save_btn = gtk::Button::with_label("Save");
    save_btn.add_css_class("suggested-action");
    btn_box.append(&reset_btn);
    btn_box.append(&cancel_btn);
    btn_box.append(&save_btn);
    outer.append(&btn_box);

    dlg.set_default_widget(Some(&save_btn));

    {
        let inner = inner.clone();
        let url = url.clone();
        let label = label.clone();
        let dlg = dlg.clone();
        reset_btn.connect_clicked(move |_| {
            inner.display_names.borrow_mut().set(&url, "");
            label.set_text(display_repo(&url));
            dlg.destroy();
        });
    }
    {
        let dlg = dlg.clone();
        cancel_btn.connect_clicked(move |_| dlg.destroy());
    }
    {
        let inner = inner.clone();
        let label = label.clone();
        let entry = entry.clone();
        let dlg = dlg.clone();
        save_btn.connect_clicked(move |_| {
            inner.display_names.borrow_mut().set(&url, &entry.text());
            label.set_text(&repo_display_text(&inner, &url));
            dlg.destroy();
        });
    }

    present_focused(&dlg, &entry);
}

fn refresh_custom_rows(inner: &Rc<Inner>) {
    let previously_selected = inner
        .preset_lb
        .selected_row()
        .map(|r| r.index())
        .filter(|&i| i >= NUM_PRESET_ROWS)
        .and_then(|i| {
            inner
                .custom_filters
                .borrow()
                .list()
                .get((i - NUM_PRESET_ROWS) as usize)
                .map(|f| f.name.clone())
        });

    while let Some(row) = inner.preset_lb.row_at_index(NUM_PRESET_ROWS) {
        inner.preset_lb.remove(&row);
    }
    for f in inner.custom_filters.borrow().list() {
        inner
            .preset_lb
            .append(&make_custom_filter_row(&f.name, f.kind));
    }
    inner.preset_lb.invalidate_headers();

    let restore_index = previously_selected
        .as_ref()
        .and_then(|name| {
            inner
                .custom_filters
                .borrow()
                .list()
                .iter()
                .position(|f| &f.name == name)
        })
        .map_or(0, |pos| pos as i32 + NUM_PRESET_ROWS);

    if let Some(row) = inner.preset_lb.row_at_index(restore_index) {
        inner.preset_lb.select_row(Some(&row));
    }

    set_rows_minimal(&inner.preset_lb, inner.minimal.get());
}

pub(crate) const RAIL_WIDTH: i32 = 56;
pub(crate) const FULL_WIDTH: i32 = 240;

impl FilterSidebar {
    pub fn new() -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.set_width_request(FULL_WIDTH);
        widget.set_hexpand(false);

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_vexpand(true);

        let inner_box = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let preset_lb = gtk::ListBox::new();
        preset_lb.set_selection_mode(gtk::SelectionMode::Single);
        preset_lb.add_css_class("navigation-sidebar");

        preset_lb.append(&make_row("view-list-symbolic", "All"));
        preset_lb.append(&make_row("object-select-symbolic", "Installed"));
        preset_lb.append(&make_row("list-remove-symbolic", "Not Installed"));
        preset_lb.append(&make_row("software-update-urgent-symbolic", "Upgradable"));
        preset_lb.append(&make_row("media-playback-pause-symbolic", "On Hold"));
        preset_lb.append(&make_row("starred-symbolic", "Marked"));
        preset_lb.append(&make_row("edit-clear-symbolic", "Orphaned"));
        preset_lb.append(&make_row("repo-lock-symbolic", "Repo-Locked"));
        preset_lb.append(&make_row("dialog-question-symbolic", "Unmaintained"));
        if cfg!(feature = "apk") {
            for index in [4, 6, 7, 8] {
                if let Some(row) = preset_lb.row_at_index(index) {
                    row.set_sensitive(false);
                    row.set_tooltip_text(Some("This package state is unavailable with APK"));
                    row.update_property(&[gtk::accessible::Property::Description(
                        "This package state is unavailable with APK",
                    )]);
                }
            }
        }

        preset_lb.set_header_func(move |row, _before| {
            if row.index() == NUM_PRESET_ROWS {
                row.set_header(Some(&gtk::Separator::new(gtk::Orientation::Horizontal)));
            } else {
                row.set_header(None::<&gtk::Widget>);
            }
        });

        let custom_filters = Rc::new(RefCell::new(CustomFilters::load()));
        for f in custom_filters.borrow().list() {
            preset_lb.append(&make_custom_filter_row(&f.name, f.kind));
        }

        let edit_filters_lb = gtk::ListBox::new();
        edit_filters_lb.set_selection_mode(gtk::SelectionMode::None);
        edit_filters_lb.add_css_class("navigation-sidebar");
        edit_filters_lb.append(&make_action_row(
            "applications-system-symbolic",
            "Edit Custom Filters\u{2026}",
        ));

        let filters_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        filters_content.append(&preset_lb);
        filters_content.append(&edit_filters_lb);

        let filters_section = build_section(Section::Filters.title(), &filters_content);
        inner_box.append(&filters_section.container);

        let repo_lb = gtk::ListBox::new();
        repo_lb.set_selection_mode(gtk::SelectionMode::Single);
        repo_lb.add_css_class("navigation-sidebar");
        repo_lb.append(&make_text_row("All Repositories"));

        let repos_section = build_section(Section::Repositories.title(), &repo_lb);
        inner_box.append(&repos_section.container);

        let maint_lb = gtk::ListBox::new();
        maint_lb.set_selection_mode(gtk::SelectionMode::None);
        maint_lb.add_css_class("navigation-sidebar");
        for &(icon, label, action) in MAINT_ACTIONS {
            let row = make_action_row(icon, label);
            if let Some(reason) = unavailable_reason(action) {
                row.set_sensitive(false);
                row.set_tooltip_text(Some(reason));
            }
            maint_lb.append(&row);
        }

        let maint_section = build_section(Section::Maintenance.title(), &maint_lb);
        inner_box.append(&maint_section.container);

        let tools_lb = gtk::ListBox::new();
        tools_lb.set_selection_mode(gtk::SelectionMode::None);
        tools_lb.add_css_class("navigation-sidebar");
        for &(icon, label, tooltip, action) in TOOLS_ACTIONS {
            let row = make_action_row(icon, label);
            row.set_tooltip_text(Some(tooltip));
            if let Some(reason) = unavailable_reason(action) {
                row.set_sensitive(false);
                row.set_tooltip_text(Some(reason));
            }
            tools_lb.append(&row);
        }

        let tools_section = build_section(Section::Tools.title(), &tools_lb);
        inner_box.append(&tools_section.container);

        scroll.set_child(Some(&inner_box));
        widget.append(&scroll);

        let inner = Rc::new(Inner {
            widget,
            preset_lb: preset_lb.clone(),
            edit_filters_lb: edit_filters_lb.clone(),
            custom_filters,
            repo_lb: repo_lb.clone(),
            repo_names: RefCell::new(Vec::new()),
            all_repos: RefCell::new(Vec::new()),
            show_stale: std::cell::Cell::new(true),
            display_names: RefCell::new(RepoNames::load()),
            maint_lb: maint_lb.clone(),
            tools_lb: tools_lb.clone(),
            on_filter_changed: RefCell::new(Vec::new()),
            on_repository_changed: RefCell::new(Vec::new()),
            on_action: RefCell::new(Vec::new()),
            sections: [filters_section, repos_section, maint_section, tools_section],
            expanded_snapshot: RefCell::new([true; 4]),
            minimal: std::cell::Cell::new(false),
        });

        {
            let actions: Vec<SidebarAction> = MAINT_ACTIONS.iter().map(|&(_, _, a)| a).collect();
            let inner_weak = Rc::downgrade(&inner);
            maint_lb.connect_row_activated(move |_, row| {
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                if let Some(&action) = actions.get(row.index().max(0) as usize) {
                    for cb in inner.on_action.borrow().iter() {
                        cb(action);
                    }
                }
            });
        }
        {
            let actions: Vec<SidebarAction> = TOOLS_ACTIONS.iter().map(|&(_, _, _, a)| a).collect();
            let inner_weak = Rc::downgrade(&inner);
            tools_lb.connect_row_activated(move |_, row| {
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                if let Some(&action) = actions.get(row.index().max(0) as usize) {
                    for cb in inner.on_action.borrow().iter() {
                        cb(action);
                    }
                }
            });
        }
        {
            let inner_weak = Rc::downgrade(&inner);
            edit_filters_lb.connect_row_activated(move |lb, _| {
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                let root = lb.root().and_downcast::<gtk::Window>();
                let inner_for_refresh = inner.clone();
                custom_filters_dialog::show(root, inner.custom_filters.clone(), move || {
                    refresh_custom_rows(&inner_for_refresh);
                });
            });
        }

        {
            let inner_weak = Rc::downgrade(&inner);
            preset_lb.connect_row_selected(move |_, row| {
                let Some(row) = row else { return };
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                let idx = row.index();
                let filter = if idx < NUM_PRESET_ROWS {
                    ActiveFilter::Preset(FilterMode::from_row_index(idx))
                } else {
                    let custom_idx = (idx - NUM_PRESET_ROWS) as usize;
                    match inner.custom_filters.borrow().list().get(custom_idx) {
                        Some(f) => ActiveFilter::Custom {
                            name: f.name.clone(),
                            patterns: f.patterns.clone(),
                            kind: f.kind,
                        },
                        None => ActiveFilter::Preset(FilterMode::All),
                    }
                };
                for cb in inner.on_filter_changed.borrow().iter() {
                    cb(filter.clone());
                }
            });
        }

        if let Some(row0) = preset_lb.row_at_index(0) {
            preset_lb.select_row(Some(&row0));
        }

        {
            let inner_weak = Rc::downgrade(&inner);
            repo_lb.connect_row_selected(move |_, row| {
                let Some(row) = row else { return };
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                let idx = row.index();
                let repo = if idx <= 0 {
                    None
                } else {
                    inner.repo_names.borrow().get((idx - 1) as usize).cloned()
                };
                for cb in inner.on_repository_changed.borrow().iter() {
                    cb(repo.clone());
                }
            });
        }
        if let Some(row0) = repo_lb.row_at_index(0) {
            repo_lb.select_row(Some(&row0));
        }

        Self { inner }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.inner.widget
    }

    /// Maintenance and Tools as a menu, for narrow windows without the sidebar.
    pub fn actions_menu_button(&self) -> gtk::MenuButton {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let popover = gtk::Popover::new();
        let entries = MAINT_ACTIONS
            .iter()
            .map(|&(icon, label, action)| (icon, label, action))
            .chain(
                TOOLS_ACTIONS
                    .iter()
                    .map(|&(icon, label, _, action)| (icon, label, action)),
            );
        for (index, (icon, label, action)) in entries.enumerate() {
            if index == MAINT_ACTIONS.len() {
                list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            content.append(&gtk::Image::from_icon_name(icon));
            let text = gtk::Label::new(Some(label));
            text.set_xalign(0.0);
            content.append(&text);
            let button = gtk::Button::new();
            button.set_child(Some(&content));
            button.set_has_frame(false);
            if let Some(reason) = unavailable_reason(action) {
                button.set_sensitive(false);
                button.set_tooltip_text(Some(reason));
            }
            let weak = Rc::downgrade(&self.inner);
            let popover_weak = popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(popover) = popover_weak.upgrade() {
                    popover.popdown();
                }
                if let Some(inner) = weak.upgrade() {
                    for cb in inner.on_action.borrow().iter() {
                        cb(action);
                    }
                }
            });
            list.append(&button);
        }
        popover.set_child(Some(&list));
        let button = gtk::MenuButton::new();
        button.set_icon_name("applications-utilities-symbolic");
        button.set_tooltip_text(Some("Maintenance and tools"));
        button.update_property(&[gtk::accessible::Property::Label("Maintenance and tools")]);
        button.set_popover(Some(&popover));
        button
    }

    /// Keep the same filter widgets and selection when moving between desktop
    /// sidebar and bounded narrow-window popovers.
    pub fn place_filters(&self, narrow: bool, filters: &gtk::MenuButton, repos: &gtk::MenuButton) {
        let container = self
            .section_widget(Section::Maintenance)
            .parent()
            .and_downcast::<gtk::Box>()
            .expect("sidebar sections share a box");
        for (section, button) in [(Section::Filters, filters), (Section::Repositories, repos)] {
            let content = self.section_widget(section);
            let scroll = button
                .popover()
                .and_then(|p| p.child())
                .and_downcast::<gtk::ScrolledWindow>()
                .expect("filter popovers contain a scroll window");
            if narrow && content.parent().as_ref() == Some(container.upcast_ref()) {
                container.remove(content);
                scroll.set_child(Some(content));
            } else if !narrow && scroll.child().is_some() {
                scroll.set_child(None::<&gtk::Widget>);
                if section == Section::Filters {
                    container.prepend(content);
                } else {
                    container
                        .insert_child_after(content, Some(self.section_widget(Section::Filters)));
                }
            }
        }
    }

    /// Reuse the full filter models and custom editor in a bounded dropdown.
    pub fn filter_button(&self, section: Section, label: &str) -> gtk::MenuButton {
        self.set_minimal(false);
        let content = self.section_widget(section);
        if let Some(parent) = content.parent().and_downcast::<gtk::Box>() {
            parent.remove(content);
        }
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_min_content_width(260);
        scroll.set_max_content_height(440);
        scroll.set_propagate_natural_height(true);
        scroll.set_child(Some(content));
        let popover = gtk::Popover::new();
        popover.set_child(Some(&scroll));
        let button = gtk::MenuButton::new();
        set_filter_button_label(&button, label);
        button.set_popover(Some(&popover));
        button
    }

    #[cfg(test)]
    pub fn preset_list_for_test(&self) -> &gtk::ListBox {
        &self.inner.preset_lb
    }

    pub fn connect_filter_changed(&self, f: impl Fn(ActiveFilter) + 'static) {
        self.inner.on_filter_changed.borrow_mut().push(Box::new(f));
    }

    pub fn connect_repository_changed(&self, f: impl Fn(Option<String>) + 'static) {
        self.inner
            .on_repository_changed
            .borrow_mut()
            .push(Box::new(f));
    }

    pub fn reset_to_all(&self) {
        if let Some(row) = self.inner.preset_lb.row_at_index(0) {
            self.inner.preset_lb.select_row(Some(&row));
        }
        if let Some(row) = self.inner.repo_lb.row_at_index(0) {
            self.inner.repo_lb.select_row(Some(&row));
        }
    }

    pub fn connect_action(&self, f: impl Fn(SidebarAction) + 'static) {
        self.inner.on_action.borrow_mut().push(Box::new(f));
    }

    pub fn section_widget(&self, section: Section) -> &gtk::Box {
        &self.inner.sections[section.index()].container
    }

    pub fn is_expanded(&self, section: Section) -> bool {
        if self.inner.minimal.get() {
            self.inner.expanded_snapshot.borrow()[section.index()]
        } else {
            self.inner.sections[section.index()]
                .revealer
                .reveals_child()
        }
    }

    pub fn set_expanded(&self, section: Section, expanded: bool) {
        let widgets = &self.inner.sections[section.index()];
        widgets.revealer.set_reveal_child(expanded);
        widgets
            .triangle
            .set_text(if expanded { "\u{25be}" } else { "\u{25b8}" });
    }

    pub fn set_minimal(&self, minimal: bool) {
        if self.inner.minimal.get() == minimal {
            return;
        }
        self.inner.minimal.set(minimal);

        self.inner
            .widget
            .set_width_request(if minimal { RAIL_WIDTH } else { FULL_WIDTH });

        if minimal {
            *self.inner.expanded_snapshot.borrow_mut() =
                std::array::from_fn(|i| self.inner.sections[i].revealer.reveals_child());
        }

        for section in &self.inner.sections {
            section.header.set_visible(!minimal);
            section.rail_separator.set_visible(minimal);
            if minimal {
                section.revealer.set_reveal_child(true);
            }
        }

        if !minimal {
            let snapshot = *self.inner.expanded_snapshot.borrow();
            for (i, expanded) in snapshot.into_iter().enumerate() {
                self.set_expanded(Section::ALL[i], expanded);
            }
        }

        set_rows_minimal(&self.inner.preset_lb, minimal);
        set_rows_minimal(&self.inner.edit_filters_lb, minimal);
        set_rows_minimal(&self.inner.repo_lb, minimal);
        set_rows_minimal(&self.inner.maint_lb, minimal);
        set_rows_minimal(&self.inner.tools_lb, minimal);
    }

    pub fn set_available_repositories(
        &self,
        mut repos: Vec<String>,
        configured: &std::collections::HashSet<String>,
    ) {
        repos.sort();
        repos.dedup();
        *self.inner.all_repos.borrow_mut() = repos
            .into_iter()
            .map(|url| {
                let stale = !configured.contains(&url);
                (url, stale)
            })
            .collect();
        rebuild_repo_rows(&self.inner);
    }

    pub fn show_stale_repositories(&self) -> bool {
        self.inner.show_stale.get()
    }

    pub fn set_show_stale_repositories(&self, show: bool) {
        if self.inner.show_stale.replace(show) != show {
            rebuild_repo_rows(&self.inner);
        }
    }
}

fn set_rows_minimal(listbox: &gtk::ListBox, minimal: bool) {
    let mut child = listbox.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() else {
            continue;
        };
        let Some(row_box) = row.child() else { continue };
        if let Some(label) = row_box.last_child() {
            label.set_visible(!minimal);
        }
        row_box.set_halign(if minimal {
            gtk::Align::Center
        } else {
            gtk::Align::Fill
        });
    }
}

fn rebuild_repo_rows(inner: &Rc<Inner>) {
    let previously_selected = inner
        .repo_lb
        .selected_row()
        .map(|r| r.index())
        .filter(|&i| i > 0)
        .and_then(|i| inner.repo_names.borrow().get((i - 1) as usize).cloned());

    while let Some(child) = inner.repo_lb.first_child() {
        inner.repo_lb.remove(&child);
    }
    inner.repo_lb.append(&make_text_row("All Repositories"));

    let show_stale = inner.show_stale.get();
    let displayed: Vec<(String, bool)> = inner
        .all_repos
        .borrow()
        .iter()
        .filter(|(_, stale)| show_stale || !stale)
        .cloned()
        .collect();
    for (url, stale) in &displayed {
        inner
            .repo_lb
            .append(&build_repo_row(inner, url.clone(), *stale));
    }
    *inner.repo_names.borrow_mut() = displayed.into_iter().map(|(url, _)| url).collect();

    let restore_index = previously_selected
        .as_ref()
        .and_then(|name| inner.repo_names.borrow().iter().position(|r| r == name))
        .map_or(0, |pos| pos as i32 + 1);

    if let Some(row) = inner.repo_lb.row_at_index(restore_index) {
        inner.repo_lb.select_row(Some(&row));
    }

    set_rows_minimal(&inner.repo_lb, inner.minimal.get());
}
