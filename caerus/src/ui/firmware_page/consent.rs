// SPDX-License-Identifier: GPL-3.0-or-later
//! The dialog that asks before firmware is written.
use super::{wrapped_label, Inner};
use crate::backend::firmware::{consent_complete, install_affects_fde, Approved};
use crate::ui::dialog_util::{cancel_button_row, modal_window, present_focused};
use gtk::prelude::*;
use std::rc::Rc;

impl Inner {
    pub(super) fn confirm_install(
        self: &Rc<Self>,
        parent: Option<&gtk::Window>,
        approved: Approved,
    ) {
        let Approved {
            device,
            release,
            affected,
            composite_fde,
        } = &approved;
        let composite_fde = *composite_fde;
        let (dialog, outer) = modal_window("Update firmware", parent, false, (460, -1), 12);
        let heading = wrapped_label(&format!(
            "Update {} to version {}?",
            device.name, release.version
        ));
        heading.add_css_class("title-4");
        outer.append(&heading);
        let threshold = self.state.borrow().props.battery_threshold;
        outer.append(&wrapped_label(&consent_text(&approved, threshold)));
        let (buttons, cancel) = cancel_button_row(8);
        let confirm = gtk::Button::with_label("Install update");
        confirm.add_css_class("suggested-action");
        // fwupdmgr's own recovery-key warning is skipped by --assume-yes, so
        // it is asked here instead and the button waits for the answer.
        let acknowledged =
            gtk::CheckButton::with_label("I have my disk encryption recovery key available");
        if install_affects_fde(device, affected, composite_fde) {
            let warning = wrapped_label(
                "This update affects disk encryption. After the restart the encrypted \
                 volume may ask for its recovery key; without it the data on the volume \
                 can become unreadable.",
            );
            warning.add_css_class("warning");
            outer.append(&warning);
            outer.append(&acknowledged);
        }
        confirm.set_sensitive(consent_complete(
            device,
            affected,
            composite_fde,
            acknowledged.is_active(),
        ));
        {
            let confirm = confirm.clone();
            let (device, affected) = (device.clone(), affected.clone());
            acknowledged.connect_toggled(move |check| {
                confirm.set_sensitive(consent_complete(
                    &device,
                    &affected,
                    composite_fde,
                    check.is_active(),
                ));
            });
        }
        buttons.append(&confirm);
        outer.append(&buttons);
        {
            let dialog = dialog.downgrade();
            cancel.connect_clicked(move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.destroy();
                }
            });
        }
        let weak = Rc::downgrade(self);
        let approved = approved.clone();
        let dialog_weak = dialog.downgrade();
        confirm.connect_clicked(move |_| {
            if let Some(dialog) = dialog_weak.upgrade() {
                dialog.destroy();
            }
            if let Some(this) = weak.upgrade() {
                this.start_install(&approved);
            }
        });
        present_focused(&dialog, &cancel);
    }
}

fn consent_text(approved: &Approved, battery_threshold: Option<u32>) -> String {
    let Approved {
        device,
        release,
        affected,
        ..
    } = approved;
    let mut text = format!(
        "Exactly version {} will be installed, replacing {}. While the update runs the \
         device may restart or be unusable, and the computer may need to restart to \
         finish it. Do not turn off, unplug or suspend the computer until it is done. \
         fwupd asks you to authorize the update.",
        release.version,
        if device.version.is_empty() {
            "the current version"
        } else {
            &device.version
        }
    );
    if !affected.is_empty() {
        text.push_str("\n\nThis update package also updates these other parts of the same device:");
        for other in affected {
            text.push_str(&format!(
                "\n\u{2022} {}: {} to {}{}",
                other.name,
                if other.from_version.is_empty() {
                    "current version"
                } else {
                    &other.from_version
                },
                other.to_version,
                if other.affects_fde {
                    " (affects disk encryption)"
                } else {
                    ""
                }
            ));
        }
    }
    if !device.composite_id.is_empty() {
        text.push_str(
            "\n\nThe components listed above come from the repository metadata. fwupd may \
             also update other parts of the same device, so this list may be incomplete.",
        );
    }
    match battery_threshold {
        Some(threshold) if threshold <= 100 => text.push_str(&format!(
            "\n\nOn battery, the charge must be at least {threshold}%; otherwise connect AC power."
        )),
        _ => text.push_str("\n\nConnect AC power first if this is a laptop."),
    }
    text
}
