// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal freedesktop `.desktop` key=value parsing and writing, scoped to
//! exactly the keys this feature needs.

use crate::backend::appimage_launch::{encode_args, encode_env, LaunchOptions, ARGS_KEY, ENV_KEY};

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct DesktopEntry {
    pub name: Option<String>,
    pub icon: Option<String>,
    pub comment: Option<String>,
    pub categories: Option<String>,
    pub exec: Option<String>,
}

/// Reads only the `[Desktop Entry]` section's `Name=`, `Icon=`, `Comment=`,
/// `Categories=`, `Exec=` keys; every other section and key is ignored.
pub fn parse_desktop_entry(contents: &str) -> DesktopEntry {
    let mut entry = DesktopEntry::default();
    let mut in_desktop_entry = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_desktop_entry = section == "Desktop Entry";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let value = Some(value.trim().to_string());
        match key.trim() {
            "Name" => entry.name = value,
            "Icon" => entry.icon = value,
            "Comment" => entry.comment = value,
            "Categories" => entry.categories = value,
            "Exec" => entry.exec = value,
            _ => {}
        }
    }
    entry
}

/// `arg` as one quoted argument of a desktop entry's `Exec=` value. The
/// Desktop Entry spec requires `"`, `` ` ``, `$` and `\` to be
/// backslash-escaped inside the quotes, `%` to be written `%%` (it starts a
/// field code), and then, because `Exec` is a string value, every
/// backslash to be escaped once more.
pub fn exec_argument(arg: &str) -> String {
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    for ch in arg.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted.replace('\\', "\\\\")
}

pub struct DesktopEntryFields<'a> {
    pub name: &'a str,
    pub comment: Option<&'a str>,
    pub icon: Option<&'a str>,
    pub categories: Option<&'a str>,
    pub exec: &'a str,
    pub appimage_path: &'a str,
    pub update_source: &'a str,
    pub version: &'a str,
    pub revision: &'a str,
    pub launch: &'a LaunchOptions,
}

/// `value` the way a launcher keeps it: on one line, and without the spaces
/// around it that reading the launcher drops.
pub fn stored_value(value: &str) -> String {
    value
        .replace(['\n', '\r'], " ")
        .trim_matches([' ', '\t'])
        .to_string()
}

/// Always writes `Type=Application`, `Terminal=false`, the present input
/// fields, and the `X-Caerus-*` vendor keys. `update_source`/`version`/
/// `revision` are written as empty strings when unset, never omitted, so a freshly
/// integrated app and one with no update source round-trip to the same
/// shape when re-read.
///
/// Most values come from the AppImage or its release, so each goes through
/// `stored_value`: it must not be able to add lines of its own.
pub fn write_desktop_entry(fields: &DesktopEntryFields) -> String {
    let mut out = String::from("[Desktop Entry]\nType=Application\nTerminal=false\n");
    let mut line = |key: &str, value: &str| {
        out.push_str(&format!("{key}={}\n", stored_value(value)));
    };
    line("Name", fields.name);
    for (key, value) in [
        ("Comment", fields.comment),
        ("Icon", fields.icon),
        ("Categories", fields.categories),
    ] {
        if let Some(value) = value {
            line(key, value);
        }
    }
    line("Exec", fields.exec);
    line("X-Caerus-AppImagePath", fields.appimage_path);
    line("X-Caerus-UpdateSource", fields.update_source);
    line("X-Caerus-Version", fields.version);
    line("X-Caerus-AssetRevision", fields.revision);
    // Unlike the keys above, launch options are written only when set, so
    // entries without any look the way older versions wrote them.
    if !crate::backend::appimage_launch::args_blank(&fields.launch.args) {
        line(ARGS_KEY, &encode_args(fields.launch));
    }
    if !fields.launch.env.is_empty() {
        line(ENV_KEY, &encode_env(fields.launch));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_cannot_add_lines_to_the_entry() {
        let launch = LaunchOptions::default();
        let written = write_desktop_entry(&DesktopEntryFields {
            name: "App",
            comment: None,
            icon: None,
            categories: None,
            exec: "\"/a/app.AppImage\"",
            appimage_path: "/a/app.AppImage",
            update_source: "embedded:zsync|x\nExec=evil\r\n[Desktop Action a]",
            version: "1\nExec=evil",
            revision: "",
            launch: &launch,
        });
        assert_eq!(
            written.lines().filter(|l| l.starts_with("Exec=")).count(),
            1
        );
        assert_eq!(written.lines().filter(|l| l.starts_with('[')).count(), 1);
    }

    #[test]
    fn parses_known_keys_ignores_other_sections_and_unknown_keys() {
        let entry = parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName=My App\nIcon=myapp\nUnknownKey=x\n\n[Desktop Action Foo]\nName=Should not leak\n"
        );
        assert_eq!(entry.name, Some("My App".to_string()));
        assert_eq!(entry.icon, Some("myapp".to_string()));
        assert_eq!(entry.comment, None);
    }

    #[test]
    fn exec_arguments_are_quoted_per_the_desktop_entry_spec() {
        assert_eq!(
            exec_argument("/home/u/Applications/app.AppImage"),
            "\"/home/u/Applications/app.AppImage\""
        );
        assert_eq!(
            exec_argument("/home/a \"b\"/$x`y`/100%/c\\d"),
            r#""/home/a \\"b\\"/\\$x\\`y\\`/100%%/c\\\\d""#
        );
    }

    #[test]
    fn writes_vendor_keys_even_when_empty() {
        let out = write_desktop_entry(&DesktopEntryFields {
            name: "My App",
            comment: None,
            icon: Some("myapp"),
            categories: None,
            exec: "/home/u/Applications/MyApp.AppImage",
            appimage_path: "/home/u/Applications/MyApp.AppImage",
            update_source: "",
            version: "",
            revision: "",
            launch: &LaunchOptions::default(),
        });
        assert!(out.contains("X-Caerus-AppImagePath=/home/u/Applications/MyApp.AppImage\n"));
        assert!(out.contains("X-Caerus-UpdateSource=\n"));
        assert!(out.contains("Type=Application\n"));
        assert!(!out.contains("Comment="));
    }
}
