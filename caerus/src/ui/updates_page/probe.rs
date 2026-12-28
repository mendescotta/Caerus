// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tests see of the page, and how they use it.
use super::{UpdatesPage, UpgradeRequest};
use crate::backend::package::{Package, PkgState};
use gio::prelude::*;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct Probe {
    pub subtitle: String,
    pub card_sub: String,
    pub upgrade_label: String,
    pub upgrade_sensitive: bool,
    pub visible_state: String,
    pub empty_title: String,
    pub empty_subtitle: String,
    pub available_chip: String,
    pub held_chip: String,
    pub included: Vec<String>,
    pub action_bar_visible: bool,
}

#[cfg(test)]
fn labels(widget: &gtk::Widget, out: &mut Vec<String>) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        if widget.is_mapped() {
            out.push(label.text().to_string());
        }
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        labels(&current, out);
        child = current.next_sibling();
    }
}

#[cfg(test)]
pub(crate) fn smoke_test_rows() {
    let pkg = |name: &str, state, size| Package {
        name: name.into(),
        state,
        short_desc: format!("{name} description"),
        version_installed: Some("1.0_1".into()),
        version_available: Some("2.0_1".into()),
        download_size: size,
        ..Package::default()
    };
    let page = UpdatesPage::new(Rc::new(RefCell::new(None)));
    let window = gtk::Window::new();
    window.set_default_size(900, 600);
    window.set_child(Some(page.widget()));
    window.present();
    page.set_packages(&[
        pkg("firefox", PkgState::Upgradable, 78 * 1_048_576),
        pkg("mesa", PkgState::Upgradable, 0),
        pkg("zfs", PkgState::OnHold, 0),
    ]);
    let context = glib::MainContext::default();
    for _ in 0..40 {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut texts = Vec::new();
    labels(page.widget().upcast_ref(), &mut texts);
    assert!(texts.iter().any(|t| t == "firefox"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "mesa"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "1.0_1 → 2.0_1"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "78.0 MiB"), "{texts:?}");
    assert!(
        !texts.iter().any(|t| t == "zfs"),
        "held rows stay on their own chip"
    );
    page.select_chip_for_test(true);
    for _ in 0..40 {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut held = Vec::new();
    labels(page.widget().upcast_ref(), &mut held);
    assert!(held.iter().any(|t| t == "zfs"), "{held:?}");
    assert!(held.iter().any(|t| t == "Held"), "{held:?}");
    window.destroy();
}

impl UpdatesPage {
    #[cfg(test)]
    pub(crate) fn upgrade_button(&self) -> gtk::Button {
        self.inner.upgrade.clone()
    }

    #[cfg(test)]
    pub(crate) fn probe(&self) -> Probe {
        let (included, _) = self.included();
        Probe {
            subtitle: self.inner.header.subtitle_text(),
            card_sub: self.inner.card_sub.text().to_string(),
            upgrade_label: self
                .inner
                .upgrade
                .label()
                .map(|l| l.to_string())
                .unwrap_or_default(),
            upgrade_sensitive: self.inner.upgrade.is_sensitive(),
            visible_state: self
                .inner
                .state
                .visible_child_name()
                .map(|n| n.to_string())
                .unwrap_or_default(),
            empty_title: self.inner.empty.title_text(),
            empty_subtitle: self.inner.empty.subtitle_text(),
            available_chip: self
                .inner
                .chip_available
                .label()
                .map(|l| l.to_string())
                .unwrap_or_default(),
            held_chip: self
                .inner
                .chip_held
                .label()
                .map(|l| l.to_string())
                .unwrap_or_default(),
            included,
            action_bar_visible: self.inner.action_bar.is_visible(),
        }
    }

    #[cfg(test)]
    pub(crate) fn exclude(&self, name: &str) {
        self.inner.excluded.borrow_mut().insert(name.to_string());
        self.render();
    }

    #[cfg(test)]
    pub(crate) fn request_for_test(&self) -> UpgradeRequest {
        self.upgrade_request()
    }

    #[cfg(test)]
    pub(crate) fn select_chip_for_test(&self, held: bool) {
        if held {
            self.inner.chip_held.set_active(true);
        } else {
            self.inner.chip_available.set_active(true);
        }
    }

    #[cfg(test)]
    pub(crate) fn activate_row(&self, name: &str) {
        if let Some(callback) = self.inner.open.borrow().as_ref() {
            callback(name);
        }
    }

    #[cfg(test)]
    pub(crate) fn upgrade_one_for_test(&self, name: &str) {
        self.request(UpgradeRequest::Selected(vec![name.to_string()]));
    }
}
