//! Flathub-style sections that group apps by their freedesktop main
//! category, shared by the Flatpak store and the AppImageHub view.

/// A Flathub-style section for an app's freedesktop categories, or `None`
/// for one that fits none of them.
pub fn section(categories: &[String]) -> Option<&'static str> {
    SECTIONS.iter().find_map(|(name, members, _)| {
        categories
            .iter()
            .any(|c| members.contains(&c.as_str()))
            .then_some(*name)
    })
}

/// Sections in display order: name, the freedesktop main categories it
/// covers and its symbolic icon.
pub const SECTIONS: &[(&str, &[&str], &str)] = &[
    ("Productivity", &["Office"], "x-office-document-symbolic"),
    (
        "Graphics & Photography",
        &["Graphics"],
        "image-x-generic-symbolic",
    ),
    (
        "Audio & Video",
        &["AudioVideo", "Audio", "Video"],
        "audio-x-generic-symbolic",
    ),
    ("Games", &["Game"], "applications-games-symbolic"),
    (
        "Developer Tools",
        &["Development"],
        "applications-engineering-symbolic",
    ),
    ("Networking", &["Network"], "network-workgroup-symbolic"),
    (
        "Education",
        &["Education"],
        "accessories-dictionary-symbolic",
    ),
    ("Science", &["Science"], "applications-science-symbolic"),
    ("System", &["System"], "computer-symbolic"),
    ("Utilities", &["Utility"], "applications-utilities-symbolic"),
];
