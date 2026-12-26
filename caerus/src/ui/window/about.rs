// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;

#[cfg(feature = "adwaita")]
pub(super) fn show_about_dialog(parent: &gtk::ApplicationWindow) {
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
pub(super) fn show_about_dialog(parent: &gtk::ApplicationWindow) {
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
