// SPDX-License-Identifier: GPL-3.0-or-later
//! The graphical package manager.
#![forbid(unsafe_code)]
#![expect(
    clippy::as_conversions,
    clippy::needless_pass_by_value,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "older than these rules; new code follows them"
)]
#![cfg_attr(
    test,
    expect(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "a failed test may panic"
    )
)]

pub mod backend;
mod renderer;
mod startup;
mod ui;

use gio::prelude::*;
use gtk::prelude::*;

pub const APP_ID: &str = "org.voidlinux.caerus";

pub fn run() -> glib::ExitCode {
    startup::trace("process started");
    renderer::configure_at_startup();

    let app = gtk::Application::new(Some(APP_ID), gio::ApplicationFlags::default());

    app.connect_startup(|_app| {
        if let Err(error) = ui::register_embedded_icons() {
            eprintln!("caerus: could not load its own icons: {error}");
        }
        gtk::Window::set_default_icon_name(APP_ID);
        #[cfg(feature = "appimage")]
        // Left-over scratch folders are only untidy.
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
