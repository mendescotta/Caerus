// SPDX-License-Identifier: GPL-3.0-or-later

use crate::ui::theme::{BuiltinTheme, ColorScheme};

pub(super) struct WindowGeometry {
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) sync_at_launch: bool,
    pub(super) search_name_only_default: bool,
    pub(super) section_expanded: [bool; 4],
    pub(super) section_visible: [bool; 4],
    pub(super) detail_pane_visible: bool,
    pub(super) status_bar_visible: bool,
    pub(super) stale_repos_visible: bool,
    pub(super) auto_close_on_success: bool,
    pub(super) discovery_visible: bool,
    pub(super) color_scheme: ColorScheme,
    pub(super) theme: BuiltinTheme,
    pub(super) desktop_accent: bool,
    pub(super) flatpak_scope: crate::backend::flatpak_session::FlatpakScope,
}

const SECTION_KEYS: [&str; 4] = ["filters", "repositories", "maintenance", "tools"];

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            width: 1240,
            height: 820,
            sync_at_launch: false,
            search_name_only_default: false,
            section_expanded: [true; 4],
            section_visible: [true; 4],
            detail_pane_visible: true,
            status_bar_visible: true,
            stale_repos_visible: true,
            auto_close_on_success: false,
            discovery_visible: true,
            color_scheme: ColorScheme::System,
            theme: BuiltinTheme::System,
            desktop_accent: true,
            flatpak_scope: crate::backend::flatpak_session::FlatpakScope::User,
        }
    }
}

fn state_file_path() -> Option<std::path::PathBuf> {
    crate::backend::user_dirs::config_file("window-state.conf")
}

impl WindowGeometry {
    pub(super) fn load() -> Self {
        let mut geometry = Self::default();
        let Some(path) = state_file_path() else {
            return geometry;
        };
        let Ok(contents) = std::fs::read_to_string(&path) else {
            return geometry;
        };
        geometry.apply_contents(&contents);
        geometry
    }

    /// Parse `key=value` lines over the current values. Unknown keys and
    /// unparsable values are skipped, so old and new files both load.
    fn apply_contents(&mut self, contents: &str) {
        let geometry = self;
        for line in contents.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "color_scheme" => {
                    if let Some(scheme) = ColorScheme::parse(value) {
                        geometry.color_scheme = scheme;
                    }
                    continue;
                }
                "theme" => {
                    if let Some(theme) = BuiltinTheme::parse(value) {
                        geometry.theme = theme;
                    }
                    continue;
                }
                "desktop_accent" => {
                    if let Ok(b) = value.parse::<i32>() {
                        geometry.desktop_accent = b != 0;
                    }
                    continue;
                }
                "flatpak_scope" => {
                    if let Some(scope) = crate::backend::flatpak_session::FlatpakScope::parse(value)
                    {
                        geometry.flatpak_scope = scope;
                    }
                    continue;
                }
                "discovery_visible"
                | "sync_at_launch"
                | "search_name_only_default"
                | "auto_close_on_success" => {
                    if let Ok(b) = value.parse::<i32>().map(|b| b != 0) {
                        match key {
                            "discovery_visible" => geometry.discovery_visible = b,
                            "sync_at_launch" => geometry.sync_at_launch = b,
                            "search_name_only_default" => geometry.search_name_only_default = b,
                            "auto_close_on_success" => geometry.auto_close_on_success = b,
                            _ => unreachable!(),
                        }
                    }
                    continue;
                }
                "width" | "height" => {
                    if let Ok(n) = value.parse::<i32>() {
                        if n > 0 {
                            match key {
                                "width" => geometry.width = n,
                                "height" => geometry.height = n,
                                _ => unreachable!(),
                            }
                        }
                    }
                    continue;
                }
                _ => {}
            }
            if let Ok(b) = value.parse::<i32>().map(|b| b != 0) {
                if let Some(name) = key.strip_prefix("expanded_") {
                    if let Some(i) = SECTION_KEYS.iter().position(|k| *k == name) {
                        geometry.section_expanded[i] = b;
                        continue;
                    }
                }
                if let Some(name) = key.strip_prefix("visible_") {
                    if let Some(i) = SECTION_KEYS.iter().position(|k| *k == name) {
                        geometry.section_visible[i] = b;
                        continue;
                    }
                    match name {
                        "detail_pane" => geometry.detail_pane_visible = b,
                        "status_bar" => geometry.status_bar_visible = b,
                        "stale_repos" => geometry.stale_repos_visible = b,
                        _ => {}
                    }
                }
            }
        }
    }

    fn contents(&self) -> String {
        let mut contents = format!(
            "width={}\nheight={}\nsync_at_launch={}\nsearch_name_only_default={}\nauto_close_on_success={}\n",
            self.width,
            self.height,
            i32::from(self.sync_at_launch),
            i32::from(self.search_name_only_default),
            i32::from(self.auto_close_on_success)
        );
        contents.push_str(&format!(
            "discovery_visible={}\n",
            i32::from(self.discovery_visible)
        ));
        for (i, key) in SECTION_KEYS.iter().enumerate() {
            contents.push_str(&format!(
                "expanded_{key}={}\nvisible_{key}={}\n",
                i32::from(self.section_expanded[i]),
                i32::from(self.section_visible[i])
            ));
        }
        contents.push_str(&format!(
            "visible_detail_pane={}\nvisible_status_bar={}\nvisible_stale_repos={}\n",
            i32::from(self.detail_pane_visible),
            i32::from(self.status_bar_visible),
            i32::from(self.stale_repos_visible)
        ));
        contents.push_str(&format!(
            "color_scheme={}\ntheme={}\ndesktop_accent={}\n",
            self.color_scheme.key(),
            self.theme.key(),
            i32::from(self.desktop_accent)
        ));
        contents.push_str(&format!("flatpak_scope={}\n", self.flatpak_scope.key()));
        contents
    }

    pub(super) fn save(&self) {
        crate::backend::user_dirs::save_setting(state_file_path(), &self.contents());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_settings_parse_save_and_keep_old_files_loading() {
        let mut old = WindowGeometry::default();
        old.apply_contents("width=900\nheight=700\nsync_at_launch=1\n");
        assert_eq!(old.width, 900);
        assert!(old.sync_at_launch);
        assert_eq!(old.color_scheme, ColorScheme::System);
        assert_eq!(old.theme, BuiltinTheme::System);

        assert!(old.desktop_accent, "the accent option defaults on");
        let mut current = WindowGeometry::default();
        current.apply_contents("color_scheme=dark\ntheme=caerus\ndesktop_accent=0\nwidth=1000\n");
        assert!(!current.desktop_accent);
        assert_eq!(current.color_scheme, ColorScheme::Dark);
        assert_eq!(current.theme, BuiltinTheme::Caerus);
        assert_eq!(current.width, 1000);

        let mut bad = WindowGeometry::default();
        bad.apply_contents("color_scheme=purple\ntheme=\nunknown=1\n=\nnoequals\n");
        assert_eq!(bad.color_scheme, ColorScheme::System);
        assert_eq!(bad.theme, BuiltinTheme::System);

        let mut round = WindowGeometry::default();
        round.apply_contents(&current.contents());
        assert_eq!(round.color_scheme, ColorScheme::Dark);
        assert_eq!(round.theme, BuiltinTheme::Caerus);
        assert!(!round.desktop_accent);
        assert_eq!(round.width, 1000);
        assert!(current.contents().contains("color_scheme=dark\n"));
    }
}
