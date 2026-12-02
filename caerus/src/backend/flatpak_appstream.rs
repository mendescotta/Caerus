//! App details from a Flatpak remote's AppStream data: what an app is, who
//! makes it, its categories and its icon. Flatpak keeps this per remote, at
//! `<installation>/appstream/<remote>/<arch>/active/`: `appstream.xml` and
//! the cached icons beside it (`icons/128x128/<icon>`). Only the
//! untranslated text is read.

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// What AppStream says about one app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppMeta {
    pub summary: String,
    /// Paragraphs separated by blank lines; list items start with "• ".
    pub description: String,
    /// Freedesktop categories, as listed.
    pub categories: Vec<String>,
    pub developer: String,
    pub license: String,
    pub homepage: String,
    /// The newest release's version and Unix time, when listed.
    pub release_version: String,
    pub release_time: u64,
    /// The largest cached icon on disk, when there is one.
    pub icon: Option<PathBuf>,
}

/// Details by app ID, for one remote.
pub type Catalogue = HashMap<String, Arc<AppMeta>>;

/// Where the active AppStream data of `remote` lives.
pub fn appstream_dir(installation: &Path, remote: &str, arch: &str) -> PathBuf {
    installation
        .join("appstream")
        .join(remote)
        .join(arch)
        .join("active")
}

/// Reads `dir/appstream.xml`, reusing the last parse while the file is
/// unchanged (a catalogue reload after every install would otherwise
/// re-parse tens of megabytes).
pub fn load(dir: &Path) -> Result<Arc<Catalogue>, String> {
    static CACHE: Mutex<Vec<(PathBuf, SystemTime, Arc<Catalogue>)>> = Mutex::new(Vec::new());
    let path = dir.join("appstream.xml");
    let modified = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .map_err(|e| format!("no AppStream data at {}: {e}", path.display()))?;
    if let Ok(cache) = CACHE.lock() {
        if let Some((_, _, catalogue)) = cache
            .iter()
            .find(|(cached, time, _)| *cached == path && *time == modified)
        {
            return Ok(catalogue.clone());
        }
    }
    let xml =
        std::fs::read(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let catalogue = Arc::new(parse(&xml, dir));
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|(cached, _, _)| *cached != path);
        cache.push((path, modified, catalogue.clone()));
    }
    Ok(catalogue)
}

/// Whether `dir`'s AppStream data is missing or older than `max_age`.
pub fn is_stale(dir: &Path, max_age: std::time::Duration) -> bool {
    std::fs::metadata(dir.join("appstream.xml"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_none_or(|age| age > max_age)
}

#[derive(Clone, Copy, PartialEq)]
enum Text {
    None,
    Id,
    Name,
    Summary,
    License,
    Homepage,
    Category,
    Developer,
    Paragraph,
    ListItem,
    Icon,
}

#[derive(Default)]
struct Component {
    id: String,
    name: String,
    meta: AppMeta,
    /// The cached icon's file name and size.
    icon: Option<(String, u32)>,
    pending_icon_size: u32,
    paragraphs: Vec<String>,
    seen_release: bool,
}

fn attr(tag: &BytesStart, name: &[u8]) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == name)
        .and_then(|a| a.unescape_value().ok())
        .map(std::borrow::Cow::into_owned)
}

/// Parses an `appstream.xml`. `dir` is where its cached icons live.
pub fn parse(xml: &[u8], dir: &Path) -> Catalogue {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut catalogue = Catalogue::new();
    let mut buf = Vec::new();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut current: Option<Component> = None;
    let mut text_kind = Text::None;
    // The stack depth of the element `text_kind` is collecting for.
    let mut text_depth = 0;
    let mut text = String::new();
    // Text inside an element carrying xml:lang (a translation) is skipped.
    let mut translated_depth: Option<usize> = None;
    // A damaged file still yields every component before the damage.
    while let Ok(event) = reader.read_event_into(&mut buf) {
        match event {
            Event::Start(tag) => {
                let name = tag.name().as_ref().to_vec();
                if translated_depth.is_none() && attr(&tag, b"xml:lang").is_some() {
                    translated_depth = Some(stack.len());
                }
                let ancestor = |n: usize| {
                    stack
                        .len()
                        .checked_sub(n)
                        .and_then(|i| stack.get(i))
                        .map(Vec::as_slice)
                };
                let (parent, grandparent, great) = (ancestor(1), ancestor(2), ancestor(3));
                if name == b"component" {
                    current = Some(Component::default());
                } else if let (Some(c), None) = (current.as_mut(), translated_depth) {
                    let top = parent == Some(b"component");
                    // The app's own description, not a release's notes.
                    let in_description = grandparent == Some(b"component");
                    let kind = match (parent, name.as_slice()) {
                        (Some(b"component"), b"id") => Text::Id,
                        (Some(b"component"), b"name") => Text::Name,
                        (Some(b"component"), b"summary") => Text::Summary,
                        (Some(b"component"), b"project_license") => Text::License,
                        (Some(b"component"), b"developer_name") => Text::Developer,
                        (Some(b"developer"), b"name") if in_description => Text::Developer,
                        (Some(b"categories"), b"category") if in_description => Text::Category,
                        (Some(b"description"), b"p") if in_description => Text::Paragraph,
                        (Some(b"ul" | b"ol"), b"li")
                            if grandparent == Some(b"description")
                                && great == Some(b"component") =>
                        {
                            Text::ListItem
                        }
                        (_, b"url")
                            if top && attr(&tag, b"type").as_deref() == Some("homepage") =>
                        {
                            Text::Homepage
                        }
                        (_, b"icon")
                            if top
                                && attr(&tag, b"type").as_deref() == Some("cached")
                                && attr(&tag, b"scale").is_none() =>
                        {
                            c.pending_icon_size = attr(&tag, b"height")
                                .and_then(|h| h.parse().ok())
                                .unwrap_or(0);
                            Text::Icon
                        }
                        _ => Text::None,
                    };
                    // Markup nested inside a text element (<em> in a <p>)
                    // keeps adding to it.
                    if kind != Text::None {
                        text_kind = kind;
                        text_depth = stack.len();
                        text.clear();
                    }
                    if name == b"release" && !c.seen_release {
                        // Releases are listed newest first.
                        c.seen_release = true;
                        c.meta.release_version = attr(&tag, b"version").unwrap_or_default();
                        c.meta.release_time = attr(&tag, b"timestamp")
                            .and_then(|t| t.parse().ok())
                            .unwrap_or(0);
                    }
                }
                stack.push(name);
            }
            Event::Empty(tag) => {
                if let (Some(c), None) = (current.as_mut(), translated_depth) {
                    if tag.name().as_ref() == b"release" && !c.seen_release {
                        c.seen_release = true;
                        c.meta.release_version = attr(&tag, b"version").unwrap_or_default();
                        c.meta.release_time = attr(&tag, b"timestamp")
                            .and_then(|t| t.parse().ok())
                            .unwrap_or(0);
                    }
                }
            }
            Event::Text(t) if text_kind != Text::None && translated_depth.is_none() => {
                if let Ok(t) = t.unescape() {
                    text.push_str(&t);
                }
            }
            Event::CData(t) if text_kind != Text::None && translated_depth.is_none() => {
                text.push_str(&String::from_utf8_lossy(&t));
            }
            Event::End(tag) => {
                stack.pop();
                if translated_depth.is_some_and(|depth| depth == stack.len()) {
                    translated_depth = None;
                    continue;
                }
                let name = tag.name();
                if name.as_ref() == b"component" {
                    if let Some(c) = current.take() {
                        finish(c, dir, &mut catalogue);
                    }
                    text_kind = Text::None;
                    continue;
                }
                let Some(c) = current.as_mut() else { continue };
                // Only the text element's own end tag, not nested markup.
                if text_kind == Text::None
                    || translated_depth.is_some()
                    || stack.len() != text_depth
                {
                    continue;
                }
                let value = collapse(&text);
                match text_kind {
                    Text::Id => c.id = value,
                    Text::Name if c.name.is_empty() => c.name = value,
                    Text::Summary if c.meta.summary.is_empty() => c.meta.summary = value,
                    Text::License => c.meta.license = value,
                    Text::Homepage => c.meta.homepage = value,
                    Text::Developer if c.meta.developer.is_empty() => c.meta.developer = value,
                    Text::Category if !value.is_empty() => c.meta.categories.push(value),
                    Text::Paragraph if !value.is_empty() => c.paragraphs.push(value),
                    Text::ListItem if !value.is_empty() => {
                        c.paragraphs.push(format!("• {value}"));
                    }
                    Text::Icon if !value.is_empty() => {
                        let size = c.pending_icon_size;
                        if c.icon.as_ref().is_none_or(|(_, best)| size > *best) {
                            c.icon = Some((value, size));
                        }
                    }
                    _ => {}
                }
                text_kind = Text::None;
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    catalogue
}

fn finish(mut c: Component, dir: &Path, catalogue: &mut Catalogue) {
    let id = c.id.trim_end_matches(".desktop").to_string();
    if id.is_empty() {
        return;
    }
    // A bullet list reads as one block; a paragraph stands apart.
    let mut description = String::new();
    for paragraph in &c.paragraphs {
        if !description.is_empty() {
            description.push_str(if paragraph.starts_with("• ") {
                "\n"
            } else {
                "\n\n"
            });
        }
        description.push_str(paragraph);
    }
    c.meta.description = description;
    c.meta.icon = c.icon.and_then(|(file, size)| {
        // Only a plain file name: the value comes from a downloaded file.
        if file.contains('/') || file.starts_with('.') {
            return None;
        }
        [size, 128, 64]
            .iter()
            .map(|s| dir.join("icons").join(format!("{s}x{s}")).join(&file))
            .find(|path| path.is_file())
    });
    catalogue.insert(id, Arc::new(c.meta));
}

/// Joins wrapped text onto one line.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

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

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<components version="0.8" origin="flatpak">
  <component type="desktop-application">
    <id>org.example.Paint.desktop</id>
    <name>Paint</name>
    <name xml:lang="de">Malen</name>
    <summary>Draw &amp; paint
      pictures</summary>
    <summary xml:lang="de">Bilder malen</summary>
    <project_license>GPL-3.0-or-later</project_license>
    <description>
      <p>Paint is a <em>simple</em>
         painting program.</p>
      <ul><li>Layers</li><li>Brushes</li></ul>
      <p>Made with care.</p>
    </description>
    <description xml:lang="de"><p>Ein Malprogramm.</p></description>
    <developer><name>Example Team</name></developer>
    <icon height="64" type="cached" width="64">org.example.Paint.png</icon>
    <icon height="128" type="cached" width="128">org.example.Paint.png</icon>
    <icon height="128" scale="2" type="cached" width="128">org.example.Paint.png</icon>
    <icon height="128" type="cached" width="128">../escape.png</icon>
    <url type="bugtracker">https://example.org/bugs</url>
    <url type="homepage">https://example.org/</url>
    <categories><category>Graphics</category><category>2DGraphics</category></categories>
    <releases>
      <release timestamp="1790000000" version="2.1"/>
      <release timestamp="1780000000" version="2.0"><description><p>Old</p></description></release>
    </releases>
  </component>
  <component type="desktop-application">
    <id>org.example.Bare</id>
    <name>Bare</name>
    <developer_name>Solo</developer_name>
  </component>
</components>"#;

    #[test]
    fn reads_untranslated_details_of_each_component() {
        let dir = std::env::temp_dir().join(format!("caerus-appstream-{}", std::process::id()));
        let icons = dir.join("icons/128x128");
        std::fs::create_dir_all(&icons).unwrap();
        std::fs::write(icons.join("org.example.Paint.png"), b"png").unwrap();
        let catalogue = parse(SAMPLE.as_bytes(), &dir);
        let paint = &catalogue["org.example.Paint"];
        assert_eq!(paint.summary, "Draw & paint pictures");
        assert_eq!(
            paint.description,
            "Paint is a simple painting program.\n• Layers\n• Brushes\n\nMade with care."
        );
        assert_eq!(paint.developer, "Example Team");
        assert_eq!(paint.license, "GPL-3.0-or-later");
        assert_eq!(paint.homepage, "https://example.org/");
        assert_eq!(paint.categories, ["Graphics", "2DGraphics"]);
        assert_eq!(paint.release_version, "2.1");
        assert_eq!(paint.release_time, 1_790_000_000);
        assert_eq!(
            paint.icon.as_deref(),
            Some(icons.join("org.example.Paint.png").as_path())
        );
        let bare = &catalogue["org.example.Bare"];
        assert_eq!(bare.developer, "Solo");
        assert_eq!(bare.icon, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn damaged_files_keep_what_parsed_before_the_damage() {
        let cut = &SAMPLE[..SAMPLE.find("<id>org.example.Bare").unwrap() + 4];
        let catalogue = parse(cut.as_bytes(), Path::new("/nonexistent"));
        assert!(catalogue.contains_key("org.example.Paint"));
    }

    /// Reads this machine's real Flathub AppStream data, if it has any.
    #[test]
    #[ignore = "reads the user's Flatpak AppStream cache; run with --ignored"]
    fn parses_real_flathub_data() {
        let Some(data) = crate::backend::user_dirs::xdg_home("XDG_DATA_HOME", ".local/share")
        else {
            return;
        };
        let dir = appstream_dir(&data.join("flatpak"), "flathub", std::env::consts::ARCH);
        if !dir.join("appstream.xml").is_file() {
            return;
        }
        let started = std::time::Instant::now();
        let catalogue = load(&dir).unwrap();
        let elapsed = started.elapsed();
        let with_icon = catalogue.values().filter(|m| m.icon.is_some()).count();
        let with_summary = catalogue.values().filter(|m| !m.summary.is_empty()).count();
        let sectioned = catalogue
            .values()
            .filter(|m| section(&m.categories).is_some())
            .count();
        eprintln!(
            "{} apps, {with_icon} with icons, {with_summary} with summaries, \
             {sectioned} in a section, parsed in {elapsed:?}",
            catalogue.len()
        );
        assert!(catalogue.len() > 1000);
        // Runtimes and add-ons are listed too, without icons.
        assert!(
            with_icon * 10 > catalogue.len() * 7,
            "most apps have a cached icon"
        );
        assert!(
            Arc::ptr_eq(&catalogue, &load(&dir).unwrap()),
            "unchanged file is cached"
        );
    }

    #[test]
    fn sections_follow_the_main_category() {
        let cats = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(section(&cats(&["Game", "ArcadeGame"])), Some("Games"));
        assert_eq!(section(&cats(&["Audio", "Player"])), Some("Audio & Video"));
        assert_eq!(section(&cats(&["Chat"])), None);
    }
}
