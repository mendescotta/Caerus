// `unsafe` is confined to `backend::xbps_ffi`, the libxbps bindings,
// which opts back in explicitly; nothing else in Caerus may use it.
#![deny(unsafe_code)]
mod backend;
mod renderer;
mod startup;
mod ui;

use gio::prelude::*;
use gtk::prelude::*;

pub const APP_ID: &str = "org.voidlinux.caerus";

fn main() -> glib::ExitCode {
    startup::trace("process started");
    renderer::configure_at_startup();
    #[cfg(feature = "adwaita")]
    {
        adw::init().expect("libadwaita init failed");
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::PreferLight);
    }

    let app = gtk::Application::new(Some(APP_ID), gio::ApplicationFlags::default());

    app.connect_startup(|_app| {
        ui::register_embedded_icons().expect("could not register embedded icons");
        gtk::Window::set_default_icon_name(APP_ID);
        #[cfg(feature = "appimage")]
        let _ = std::thread::Builder::new().spawn(backend::appimage::sweep_scratch);
    });

    app.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
            return;
        }
        let window = ui::window::build_window(app);
        window.present();
        startup::trace("window presented");
    });

    app.run()
}
