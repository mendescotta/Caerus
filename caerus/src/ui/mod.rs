pub mod accent;
pub mod alternatives_dialog;
#[cfg(feature = "appimage")]
pub mod appimage_hub_view;
#[cfg(feature = "appimage")]
pub mod appimage_page;
#[cfg(not(feature = "appimage"))]
#[path = "appimage_page_stub.rs"]
pub mod appimage_page;
pub mod apply_confirm;
pub mod apply_dialog;
pub mod config_files_dialog;
pub mod custom_filters_dialog;
pub mod deps_confirm;
pub mod detail_pane;
pub mod dialog_util;
// Its other half waits for the Flatpak and AppImage sources.
#[cfg_attr(not(test), allow(dead_code))]
mod discover_items;
mod discover_system;
pub mod file_owner_dialog;
pub mod filter_sidebar;
#[cfg(feature = "firmware")]
pub mod firmware_page;
#[cfg(not(feature = "firmware"))]
#[path = "firmware_page_stub.rs"]
pub mod firmware_page;
#[cfg(feature = "flatpak")]
pub mod flatpak_page;
#[cfg(not(feature = "flatpak"))]
#[path = "flatpak_page_stub.rs"]
pub mod flatpak_page;
#[cfg(feature = "flatpak")]
pub mod flatpak_remotes;
#[cfg(feature = "flatpak")]
pub mod flatpak_store;
pub mod history_dialog;
pub mod package_list;
pub mod remove_confirm;
pub mod repo_manager;
pub mod restart_card;
mod store_parts;
pub mod theme;
#[cfg(not(feature = "adwaita"))]
pub mod toast;
pub mod updates_page;
pub mod vkpurge_dialog;
pub mod widgets;
pub mod window;

pub mod catalog;
pub mod discover;
pub mod workflows;

/// Makes the symbolic icons compiled into Caerus available to the default
/// display's icon theme, so they show whatever icon theme is active.
pub fn register_embedded_icons() -> Result<(), gtk::glib::Error> {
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
            #[cfg(feature = "adwaita")]
            let init =
                init.and_then(|()| adw::init().map_err(|e| format!("libadwaita init failed: {e}")));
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
