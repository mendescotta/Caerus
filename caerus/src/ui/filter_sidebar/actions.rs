// SPDX-License-Identifier: GPL-3.0-or-later
//! Maintenance and tools: what they offer, as sidebar lists or as a menu.
use super::row::{named_row, sidebar_list};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidebarAction {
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

struct Entry {
    icon: &'static str,
    label: &'static str,
    tooltip: &'static str,
    action: SidebarAction,
}

const MAINTENANCE: &[Entry] = &[
    Entry {
        icon: "software-update-available-symbolic",
        label: "Full System Upgrade\u{2026}",
        tooltip: "Full System Upgrade\u{2026}",
        action: SidebarAction::FullUpgrade,
    },
    Entry {
        icon: "user-trash-symbolic",
        label: "Remove Orphans\u{2026}",
        tooltip: "Remove Orphans\u{2026}",
        action: SidebarAction::RemoveOrphans,
    },
    Entry {
        icon: "edit-delete-symbolic",
        label: "Force Remove Selected\u{2026}",
        tooltip: "Force Remove Selected\u{2026}",
        action: SidebarAction::ForceRemove,
    },
    Entry {
        icon: "edit-clear-all-symbolic",
        label: "Clean Package Cache",
        tooltip: "Clean Package Cache",
        action: SidebarAction::CleanCache,
    },
    Entry {
        icon: "security-high-symbolic",
        label: "Verify Package Database",
        tooltip: "Verify Package Database",
        action: SidebarAction::VerifyDb,
    },
    Entry {
        icon: "applications-utilities-symbolic",
        label: "Reconfigure Packages\u{2026}",
        tooltip: "Reconfigure Packages\u{2026}",
        action: SidebarAction::Reconfigure,
    },
    Entry {
        icon: "application-x-firmware-symbolic",
        label: "Purge Old Kernels\u{2026}",
        tooltip: "Purge Old Kernels\u{2026}",
        action: SidebarAction::PurgeKernels,
    },
];

const TOOLS: &[Entry] = &[
Entry { icon: "edit-find-symbolic", label: "Find Owning Package\u{2026}", tooltip: "Look up which installed package owns a given file path", action: SidebarAction::FindOwner },
Entry { icon: "object-flip-horizontal-symbolic", label: "Alternatives\u{2026}", tooltip: "Manage system alternative groups — switch which provider is active for a given command or service", action: SidebarAction::Alternatives },
Entry { icon: "network-server-symbolic", label: "Manage Repositories\u{2026}", tooltip: "Add, remove, or reorder package sources used for syncing and installing", action: SidebarAction::ManageRepos },
Entry { icon: "document-open-recent-symbolic", label: "Transaction History\u{2026}", tooltip: "Browse past install, remove, and upgrade transactions", action: SidebarAction::History },
Entry { icon: "applications-system-symbolic", label: "Configuration Files\u{2026}", tooltip: "Review configuration files the package manager left next to ones you modified", action: SidebarAction::ConfigFiles },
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

type Listeners = Rc<RefCell<Vec<Box<dyn Fn(SidebarAction)>>>>;

/// Runs what the window connected to the actions.
#[derive(Clone, Default)]
pub(super) struct Actions {
    listeners: Listeners,
}

impl Actions {
    pub(super) fn connect(&self, f: impl Fn(SidebarAction) + 'static) {
        self.listeners.borrow_mut().push(Box::new(f));
    }

    fn run(&self, action: SidebarAction) {
        for listener in self.listeners.borrow().iter() {
            listener(action);
        }
    }

    pub(super) fn maintenance_list(&self) -> gtk::ListBox {
        self.list(MAINTENANCE)
    }

    pub(super) fn tools_list(&self) -> gtk::ListBox {
        self.list(TOOLS)
    }

    fn list(&self, entries: &'static [Entry]) -> gtk::ListBox {
        let list = sidebar_list(gtk::SelectionMode::None);
        for entry in entries {
            let row = named_row(entry.icon, entry.label);
            row.set_tooltip_text(Some(entry.tooltip));
            disable_if_unavailable(&row, entry.action);
            list.append(&row);
        }
        let actions = self.clone();
        list.connect_row_activated(move |_, row| {
            if let Some(entry) = entries.get(row.index().max(0) as usize) {
                actions.run(entry.action);
            }
        });
        list
    }

    /// Everything as a menu, for narrow windows without the sidebar.
    pub(super) fn menu_button(&self) -> gtk::MenuButton {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let popover = gtk::Popover::new();
        for entry in MAINTENANCE {
            list.append(&self.menu_item(entry, &popover));
        }
        list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        for entry in TOOLS {
            list.append(&self.menu_item(entry, &popover));
        }
        popover.set_child(Some(&list));
        let button = gtk::MenuButton::new();
        button.set_icon_name("applications-utilities-symbolic");
        button.set_tooltip_text(Some("Maintenance and tools"));
        button.update_property(&[gtk::accessible::Property::Label("Maintenance and tools")]);
        button.set_popover(Some(&popover));
        button
    }

    fn menu_item(&self, entry: &Entry, popover: &gtk::Popover) -> gtk::Button {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.append(&gtk::Image::from_icon_name(entry.icon));
        let text = gtk::Label::new(Some(entry.label));
        text.set_xalign(0.0);
        content.append(&text);
        let button = gtk::Button::new();
        button.set_child(Some(&content));
        button.set_has_frame(false);
        let action = entry.action;
        disable_if_unavailable(&button, action);
        let actions = self.clone();
        let popover = popover.downgrade();
        button.connect_clicked(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
            actions.run(action);
        });
        button
    }
}

fn disable_if_unavailable(widget: &impl IsA<gtk::Widget>, action: SidebarAction) {
    if let Some(reason) = unavailable_reason(action) {
        widget.set_sensitive(false);
        widget.set_tooltip_text(Some(reason));
    }
}
