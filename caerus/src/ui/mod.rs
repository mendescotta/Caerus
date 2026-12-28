// SPDX-License-Identifier: GPL-3.0-or-later
pub(crate) mod alternatives_dialog;
#[cfg(feature = "appimage")]
pub(crate) mod appimage;
pub(crate) mod apply_confirm;
pub(crate) mod apply_dialog;
pub(crate) mod config_files_dialog;
pub(crate) mod custom_filters_dialog;
pub(crate) mod deps_confirm;
pub(crate) mod detail_pane;
pub(crate) mod dialog_util;
#[cfg(feature = "appimage")]
pub(crate) mod discover_appimage;
#[cfg(not(feature = "appimage"))]
#[path = "discover_appimage_stub.rs"]
pub(crate) mod discover_appimage;
#[cfg(feature = "flatpak")]
pub(crate) mod discover_flatpak;
#[cfg(not(feature = "flatpak"))]
#[path = "discover_flatpak_stub.rs"]
pub(crate) mod discover_flatpak;
#[cfg_attr(
    not(all(feature = "flatpak", feature = "appimage")),
    expect(
        dead_code,
        reason = "a source that is not built in uses none of its parts"
    )
)]
mod discover_items;
mod discover_system;
pub(crate) mod file_owner_dialog;
pub(crate) mod filter_sidebar;
#[cfg(feature = "firmware")]
pub(crate) mod firmware_page;
#[cfg(not(feature = "firmware"))]
#[path = "firmware_page_stub.rs"]
pub(crate) mod firmware_page;
#[cfg(feature = "flatpak")]
pub(crate) mod flatpak_remotes;
pub(crate) mod history_dialog;
pub(crate) mod package_list;
pub(crate) mod remove_confirm;
pub(crate) mod repo_manager;
pub(crate) mod restart_card;
mod store_parts;
pub(crate) mod toast;
pub(crate) mod updates_page;
pub(crate) mod vkpurge_dialog;
pub(crate) mod widgets;
pub(crate) mod window;

pub(crate) mod catalog;
pub(crate) mod discover;
pub(crate) mod workflows;

/// Makes the symbolic icons compiled into Caerus available to the default
/// display's icon theme, so they show whatever icon theme is active.
pub(crate) fn register_embedded_icons() -> Result<(), gtk::glib::Error> {
    gtk::gio::resources_register_include!("caerus-icons.gresource")?;
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::IconTheme::for_display(&display).add_resource_path("/org/voidlinux/caerus/icons");
    }
    Ok(())
}

/// Runs `test` on the one thread GTK was initialized on. GTK refuses to be
/// initialized from a second thread, and the test harness runs each test on
/// its own thread even with `--test-threads=1`, so every GTK test goes
/// through here. A panic in `test` fails the calling test.
#[cfg(test)]
pub(crate) fn run_on_gtk_thread(test: impl FnOnce() + Send + 'static) {
    use std::sync::mpsc;
    use std::sync::{Mutex, OnceLock};
    type Job = Box<dyn FnOnce() + Send>;
    type Outcome = std::thread::Result<()>;
    type Request = (Job, mpsc::Sender<Outcome>);
    static GTK_THREAD: OnceLock<Mutex<mpsc::Sender<Request>>> = OnceLock::new();
    let sender = GTK_THREAD.get_or_init(|| {
        let (sender, jobs) = mpsc::channel::<Request>();
        std::thread::spawn(move || {
            // An init failure fails every GTK test with its real reason.
            let init = gtk::init().map_err(|e| format!("GTK tests require a display: {e}"));
            // Resolve icons the way the application does.
            let init = init.and_then(|()| {
                register_embedded_icons().map_err(|e| format!("embedded icons: {e}"))
            });
            for (job, reply) in jobs {
                let outcome = match &init {
                    Ok(()) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)),
                    Err(e) => Err(Box::new(e.clone()) as Box<dyn std::any::Any + Send>),
                };
                let _ = reply.send(outcome);
            }
        });
        Mutex::new(sender)
    });
    let (reply, outcome) = mpsc::channel();
    sender
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .send((Box::new(test), reply))
        .expect("the GTK test thread is gone");
    if let Err(panic) = outcome.recv().expect("the GTK test thread is gone") {
        std::panic::resume_unwind(panic);
    }
}
