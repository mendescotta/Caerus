#[cfg(feature = "apk")]
pub mod apk_key;
#[cfg(feature = "apk")]
#[allow(dead_code)] // the helper-side writing helpers are not used here
#[path = "../../../shared/apk_repo.rs"]
pub mod apk_repo_line;
#[cfg(any(feature = "flatpak", feature = "appimage"))]
pub mod app_sections;
pub mod custom_filters;
pub mod db_watch;
pub mod history;
pub mod package;
pub mod pending_configs;
#[cfg(all(feature = "apk", feature = "xbps"))]
compile_error!("features `apk` and `xbps` are mutually exclusive; select one package backend");

#[cfg(feature = "xbps")]
#[path = "package_store.rs"]
pub mod package_store;
#[cfg(feature = "apk")]
#[path = "package_store_apk.rs"]
pub mod package_store;
pub mod repo_names;
pub mod table_columns;
pub mod transaction;
pub mod transaction_preview;
pub mod user_dirs;
/// The only module allowed `unsafe`: Caerus's libxbps FFI.
#[cfg(feature = "xbps")]
#[allow(unsafe_code)]
mod xbps_ffi;

#[path = "../../../shared/confnew.rs"]
pub mod confnew;
#[cfg(feature = "flatpak")]
#[path = "../../../shared/flatpak_args.rs"]
pub mod flatpak_args;
#[path = "../../../shared/proc_ids.rs"]
pub mod proc_ids;
#[path = "../../../shared/progress.rs"]
pub mod progress;

pub mod session;

#[cfg(feature = "flatpak")]
pub mod flatpak;
#[cfg(not(feature = "flatpak"))]
#[path = "flatpak_stub.rs"]
pub mod flatpak;

#[cfg(feature = "flatpak")]
pub mod flatpak_appstream;
#[cfg(feature = "flatpak")]
pub mod flatpak_progress;

#[cfg(feature = "flatpak")]
pub mod flatpak_session;
#[cfg(not(feature = "flatpak"))]
#[path = "flatpak_session_stub.rs"]
pub mod flatpak_session;

#[cfg(feature = "appimage")]
pub mod appimage;
#[cfg(not(feature = "appimage"))]
#[path = "appimage_stub.rs"]
pub mod appimage;
#[cfg(feature = "appimage")]
pub mod appimage_desktop;
#[cfg(feature = "appimage")]
pub mod appimage_elf;
#[cfg(feature = "appimage")]
pub mod appimage_foreign;
#[cfg(feature = "appimage")]
pub mod appimage_hub;
#[cfg(feature = "appimage")]
pub mod appimage_launch;
#[cfg(feature = "appimage")]
pub mod appimage_update;
#[cfg(feature = "appimage")]
pub mod appimage_update_source;

#[cfg(feature = "firmware")]
pub mod firmware;
#[cfg(feature = "firmware")]
pub mod firmware_cli;
#[cfg(feature = "firmware")]
pub mod firmware_dbus;
