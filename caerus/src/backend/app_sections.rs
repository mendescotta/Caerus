//! Flathub-style sections that group apps by their freedesktop main
//! category, shared by the Flatpak store and the AppImageHub view.

/// A Flathub-style section for an app's freedesktop categories, or `None`
/// for one that fits none of them.
pub fn section(categories: &[String]) -> Option<&'static str> {
    SECTIONS.iter().find_map(|(name, members, _, _)| {
        categories
            .iter()
            .any(|c| members.contains(&c.as_str()))
            .then_some(*name)
    })
}

/// Sections in display order: name, the freedesktop main categories it
/// covers, its symbolic icon and its accent class.
pub const SECTIONS: &[(&str, &[&str], &str, &str)] = &[
    (
        "Productivity",
        &["Office"],
        "x-office-document-symbolic",
        "accent-orange",
    ),
    (
        "Graphics & Photography",
        &["Graphics"],
        "image-x-generic-symbolic",
        "accent-pink",
    ),
    (
        "Audio & Video",
        &["AudioVideo", "Audio", "Video"],
        "audio-x-generic-symbolic",
        "accent-red",
    ),
    (
        "Games",
        &["Game"],
        "applications-games-symbolic",
        "accent-purple",
    ),
    (
        "Developer Tools",
        &["Development"],
        "applications-engineering-symbolic",
        "accent-blue",
    ),
    (
        "Networking",
        &["Network"],
        "network-workgroup-symbolic",
        "accent-green",
    ),
    (
        "Education",
        &["Education"],
        "accessories-dictionary-symbolic",
        "accent-yellow",
    ),
    (
        "Science",
        &["Science"],
        "applications-science-symbolic",
        "accent-teal",
    ),
    ("System", &["System"], "computer-symbolic", "accent-slate"),
    (
        "Utilities",
        &["Utility"],
        "applications-utilities-symbolic",
        "accent-teal",
    ),
];
