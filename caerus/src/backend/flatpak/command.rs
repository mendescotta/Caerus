// SPDX-License-Identifier: GPL-3.0-or-later
//! Running `flatpak`, and the commands shown to the user.
use super::FlatpakApp;
use std::process::Command;

pub fn flatpak_available() -> bool {
    glib::find_program_in_path("flatpak").is_some()
}

/// A `flatpak` invocation whose output Caerus can parse. Flatpak translates
/// its messages, and the parsers only know the English text, so the locale is
/// pinned. `G_MESSAGES_DEBUG` is dropped because GLib prints debug and info
/// messages to stdout, where they would be read as catalogue rows, remote
/// names or progress lines (Caerus started with `G_MESSAGES_DEBUG=all`
/// otherwise lists none of the remotes).
pub fn command() -> Command {
    let mut command = Command::new("flatpak");
    command.env("LC_ALL", "C").env_remove("G_MESSAGES_DEBUG");
    command
}

pub(super) fn query(args: &[&str]) -> Result<String, String> {
    let output = command()
        .args(args)
        .output()
        .map_err(|error| format!("Could not run flatpak: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "flatpak {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("Invalid Flatpak output: {error}"))
}

/// The full ref `app/<id>/<arch>/<branch>` when both are known, so a foreign
/// architecture or two installed arches are never confused. Otherwise
/// `<id>//<branch>`, a partial ref Flatpak resolves for the current arch.
fn app_ref(app: &FlatpakApp) -> String {
    if !app.arch.is_empty() && !app.branch.is_empty() {
        format!("app/{}/{}/{}", app.id, app.arch, app.branch)
    } else if app.branch.is_empty() {
        app.id.clone()
    } else {
        format!("{}//{}", app.id, app.branch)
    }
}

pub fn install_command(app: &FlatpakApp) -> String {
    format!("FLATPAK_INSTALL {} {}", app.remote, app_ref(app))
}

pub fn update_command(app: &FlatpakApp) -> String {
    format!("FLATPAK_UPDATE {}", app_ref(app))
}

pub fn remove_command(app: &FlatpakApp) -> String {
    format!("FLATPAK_REMOVE {}", app_ref(app))
}
