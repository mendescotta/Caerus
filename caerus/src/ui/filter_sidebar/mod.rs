// SPDX-License-Identifier: GPL-3.0-or-later
//! The sidebar: filters, repositories, maintenance and tools. In a narrow
//! window the same lists move into buttons above the package list.

mod actions;
mod filters;
mod repositories;
mod row;

use crate::backend::custom_filters::ActiveFilter;
use actions::Actions;
pub(crate) use actions::SidebarAction;
pub(crate) use filters::filter_label;
use filters::FilterList;
use gtk::prelude::*;
use repositories::RepositoryList;
use std::rc::Rc;

pub(crate) const FULL_WIDTH: i32 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Filters,
    Repositories,
    Maintenance,
    Tools,
}

impl Section {
    pub(crate) const ALL: [Self; 4] = [
        Self::Filters,
        Self::Repositories,
        Self::Maintenance,
        Self::Tools,
    ];

    pub(crate) fn title(self) -> &'static str {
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

struct SectionWidgets {
    container: gtk::Box,
    revealer: gtk::Revealer,
    triangle: gtk::Label,
}

/// Keep long custom filter names and repository URLs from widening the window.
pub(crate) fn set_filter_button_label(button: &gtk::MenuButton, text: &str) {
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

fn build_section(title: &str, content: &impl IsA<gtk::Widget>) -> SectionWidgets {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    header.set_margin_top(8);
    header.set_margin_bottom(2);
    header.add_css_class("heading");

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

    container.append(&header);
    container.append(&revealer);

    SectionWidgets {
        container,
        revealer,
        triangle,
    }
}

#[derive(Clone)]
pub(crate) struct FilterSidebar {
    widget: gtk::Box,
    filters: Rc<FilterList>,
    repositories: Rc<RepositoryList>,
    actions: Actions,
    sections: Rc<[SectionWidgets; 4]>,
}

impl FilterSidebar {
    pub(crate) fn new() -> Self {
        let filters = FilterList::new();
        let filters_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        filters_content.append(&filters.list);
        filters_content.append(&filters.edit_list());
        let repositories = RepositoryList::new();
        let actions = Actions::default();
        let sections = [
            build_section(Section::Filters.title(), &filters_content),
            build_section(Section::Repositories.title(), &repositories.list),
            build_section(Section::Maintenance.title(), &actions.maintenance_list()),
            build_section(Section::Tools.title(), &actions.tools_list()),
        ];

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for section in &sections {
            content.append(&section.container);
        }
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&content));
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.set_width_request(FULL_WIDTH);
        widget.set_hexpand(false);
        widget.append(&scroll);
        Self {
            widget,
            filters,
            repositories,
            actions,
            sections: Rc::new(sections),
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// Maintenance and Tools as a menu, for narrow windows without the sidebar.
    pub(crate) fn actions_menu_button(&self) -> gtk::MenuButton {
        self.actions.menu_button()
    }

    /// Keep the same filter widgets and selection when moving between desktop
    /// sidebar and bounded narrow-window popovers.
    pub(crate) fn place_filters(
        &self,
        narrow: bool,
        filters: &gtk::MenuButton,
        repos: &gtk::MenuButton,
    ) {
        let Some(container) = self
            .section_widget(Section::Maintenance)
            .parent()
            .and_downcast::<gtk::Box>()
        else {
            return;
        };
        for (section, button) in [(Section::Filters, filters), (Section::Repositories, repos)] {
            let content = self.section_widget(section);
            let Some(scroll) = button
                .popover()
                .and_then(|p| p.child())
                .and_downcast::<gtk::ScrolledWindow>()
            else {
                continue;
            };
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
    pub(crate) fn filter_button(&self, section: Section, label: &str) -> gtk::MenuButton {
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
    pub(crate) fn preset_list_for_test(&self) -> &gtk::ListBox {
        &self.filters.list
    }

    pub(crate) fn connect_filter_changed(&self, f: impl Fn(ActiveFilter) + 'static) {
        self.filters.connect_changed(f);
    }

    pub(crate) fn connect_repository_changed(&self, f: impl Fn(Option<String>) + 'static) {
        self.repositories.connect_changed(f);
    }

    pub(crate) fn connect_action(&self, f: impl Fn(SidebarAction) + 'static) {
        self.actions.connect(f);
    }

    pub(crate) fn reset_to_all(&self) {
        self.filters.select_all();
        self.repositories.select_all();
    }

    pub(crate) fn section_widget(&self, section: Section) -> &gtk::Box {
        &self.sections[section.index()].container
    }

    pub(crate) fn is_expanded(&self, section: Section) -> bool {
        self.sections[section.index()].revealer.reveals_child()
    }

    pub(crate) fn set_expanded(&self, section: Section, expanded: bool) {
        let widgets = &self.sections[section.index()];
        widgets.revealer.set_reveal_child(expanded);
        widgets
            .triangle
            .set_text(if expanded { "\u{25be}" } else { "\u{25b8}" });
    }

    pub(crate) fn set_available_repositories(
        &self,
        repos: Vec<String>,
        configured: &std::collections::HashSet<String>,
    ) {
        self.repositories.set_available(repos, configured);
    }

    pub(crate) fn show_stale_repositories(&self) -> bool {
        self.repositories.shows_stale()
    }

    pub(crate) fn set_show_stale_repositories(&self, show: bool) {
        self.repositories.set_show_stale(show);
    }
}
