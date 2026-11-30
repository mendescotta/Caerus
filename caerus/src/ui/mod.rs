pub mod alternatives_dialog;
// allow(dead_code): not wired into workflows.rs until Task 7; remove once it is.
#[cfg(feature = "appimage")]
#[allow(dead_code)]
pub mod appimage_page;
pub mod apply_confirm;
pub mod apply_dialog;
pub mod custom_filters_dialog;
pub mod deps_confirm;
pub mod detail_pane;
pub mod dialog_util;
pub mod file_owner_dialog;
pub mod filter_sidebar;
#[cfg(feature = "flatpak")]
pub mod flatpak_page;
#[cfg(not(feature = "flatpak"))]
#[path = "flatpak_page_stub.rs"]
pub mod flatpak_page;
#[cfg(feature = "flatpak")]
pub mod flatpak_remotes;
pub mod history_dialog;
pub mod package_list;
pub mod remove_confirm;
pub mod repo_manager;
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
