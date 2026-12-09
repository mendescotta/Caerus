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
    /// The untranslated `<name>`, for apps Flatpak lists without one.
    pub name: String,
    pub summary: String,
    /// Paragraphs separated by blank lines; list items start with "• ".
    pub description: String,
    /// Freedesktop categories, as listed.
    pub categories: Vec<String>,
    pub developer: String,
    pub license: String,
    /// The `<url>` links of the component, in the order listed, one per type.
    /// Raw metadata: validate with `ui::widgets::web_url` before linking.
    pub links: Vec<(LinkKind, String)>,
    /// The newest release's version and Unix time, when listed.
    pub release_version: String,
    pub release_time: u64,
    /// The largest cached icon on disk, when there is one.
    pub icon: Option<PathBuf>,
}

/// The AppStream `<url type=…>` kinds worth showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Homepage,
    Bugtracker,
    Donation,
    Help,
    Faq,
    Translate,
    VcsBrowser,
    Contact,
    Contribute,
}

impl LinkKind {
    pub fn from_type(t: &str) -> Option<Self> {
        Some(match t {
            "homepage" => Self::Homepage,
            "bugtracker" => Self::Bugtracker,
            "donation" => Self::Donation,
            "help" => Self::Help,
            "faq" => Self::Faq,
            "translate" => Self::Translate,
            "vcs-browser" => Self::VcsBrowser,
            "contact" => Self::Contact,
            "contribute" => Self::Contribute,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Homepage => "Website",
            Self::Bugtracker => "Report an issue",
            Self::Donation => "Donate",
            Self::Help => "Help",
            Self::Faq => "FAQ",
            Self::Translate => "Translate",
            Self::VcsBrowser => "Source code",
            Self::Contact => "Contact",
            Self::Contribute => "Contribute",
        }
    }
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
/// Upper bound on one remote's `appstream.xml`; the worker reads it whole.
const MAX_CATALOGUE_BYTES: u64 = 256 * 1024 * 1024;

pub fn load(dir: &Path) -> Result<Arc<Catalogue>, String> {
    static CACHE: Mutex<Vec<(PathBuf, SystemTime, Arc<Catalogue>)>> = Mutex::new(Vec::new());
    // `active` is a symlink to the deployed commit, and the deployed file's
    // mtime is always the epoch (OSTree checkouts): the resolved path is
    // what changes when Flatpak deploys new data.
    let path = std::fs::canonicalize(dir.join("appstream.xml"))
        .map_err(|e| format!("no AppStream data in {}: {e}", dir.display()))?;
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
    let size = std::fs::metadata(&path).map_or(0, |m| m.len());
    if size > MAX_CATALOGUE_BYTES {
        return Err(format!(
            "{} is {size} bytes, over the {MAX_CATALOGUE_BYTES} byte limit",
            path.display()
        ));
    }
    let xml =
        std::fs::read(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let (parsed, error) = parse_checked(&xml, dir);
    if let Some(error) = error {
        // Keep the last good catalogue of this remote rather than publish a
        // truncated one as if it were complete.
        let last_good = CACHE.lock().ok().and_then(|cache| {
            cache
                .iter()
                .find(|(cached, _, _)| {
                    cached.parent().and_then(Path::parent) == path.parent().and_then(Path::parent)
                })
                .map(|(_, _, catalogue)| catalogue.clone())
        });
        eprintln!(
            "caerus: AppStream data at {} is damaged: {error}",
            path.display()
        );
        return last_good.ok_or_else(|| format!("{} is damaged: {error}", path.display()));
    }
    let catalogue = Arc::new(parsed);
    if let Ok(mut cache) = CACHE.lock() {
        // One entry per remote: drop the commit this one replaced.
        cache.retain(|(cached, _, _)| {
            cached.parent().and_then(Path::parent) != path.parent().and_then(Path::parent)
        });
        cache.push((path, modified, catalogue.clone()));
    }
    Ok(catalogue)
}

/// Whether `dir`'s AppStream data is missing or older than `max_age`.
/// Age comes from the `.timestamp` file Flatpak touches beside `active` on
/// every AppStream update (else the `active` link itself): the deployed
/// `appstream.xml` always carries the epoch as its mtime.
pub fn is_stale(dir: &Path, max_age: std::time::Duration) -> bool {
    if !dir.join("appstream.xml").is_file() {
        return true;
    }
    let stamp = dir.parent().map(|arch| arch.join(".timestamp"));
    stamp
        .and_then(|stamp| std::fs::metadata(stamp).ok())
        .or_else(|| std::fs::symlink_metadata(dir).ok())
        .and_then(|m| m.modified().ok())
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
    Url(LinkKind),
    Category,
    Developer,
    Paragraph,
    ListItem,
    Icon,
}

#[derive(Default)]
struct Component {
    id: String,
    meta: AppMeta,
    /// The cached icon's file name and size.
    icon: Option<(String, u32)>,
    pending_icon_size: u32,
    paragraphs: Vec<String>,
}

/// Keeps the newest release seen: catalogs usually list releases newest
/// first, but not every metainfo file does.
fn note_release(c: &mut Component, tag: &BytesStart) {
    let time = attr(tag, "timestamp")
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    if c.meta.release_version.is_empty() || time > c.meta.release_time {
        c.meta.release_version = attr(tag, "version").unwrap_or_default();
        c.meta.release_time = time;
    }
}

fn attr(tag: &BytesStart, name: &str) -> Option<String> {
    tag.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == name)
        .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
        .map(std::borrow::Cow::into_owned)
}

/// Parses an `appstream.xml`. `dir` is where its cached icons live.
#[cfg(test)]
pub fn parse(xml: &[u8], dir: &Path) -> Catalogue {
    parse_checked(xml, dir).0
}

/// Like [`parse`], also reporting the XML error that cut the parse short.
pub fn parse_checked(xml: &[u8], dir: &Path) -> (Catalogue, Option<String>) {
    // quick-xml rejects the whole input over one invalid UTF-8 byte; a
    // stray byte in one component must not cost every other one.
    let xml = String::from_utf8_lossy(xml);
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);
    let mut catalogue = Catalogue::new();
    let mut buf = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut current: Option<Component> = None;
    let mut text_kind = Text::None;
    // The stack depth of the element `text_kind` is collecting for.
    let mut text_depth = 0;
    let mut text = String::new();
    // Text inside an element carrying xml:lang (a translation) is skipped.
    let mut translated_depth: Option<usize> = None;
    // A damaged file still yields every component before the damage.
    let mut error = None;
    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(e) => {
                error = Some(format!("{e} at byte {}", reader.error_position()));
                break;
            }
        };
        match event {
            Event::Start(tag) => {
                let name = tag.name().as_ref().to_owned();
                if translated_depth.is_none() && attr(&tag, "xml:lang").is_some() {
                    translated_depth = Some(stack.len());
                }
                let ancestor = |n: usize| {
                    stack
                        .len()
                        .checked_sub(n)
                        .and_then(|i| stack.get(i))
                        .map(String::as_str)
                };
                let (parent, grandparent, great) = (ancestor(1), ancestor(2), ancestor(3));
                if name == "component" {
                    current = Some(Component::default());
                } else if let (Some(c), None) = (current.as_mut(), translated_depth) {
                    let top = parent == Some("component");
                    // The app's own description, not a release's notes.
                    let in_description = grandparent == Some("component");
                    let kind = match (parent, name.as_str()) {
                        (Some("component"), "id") => Text::Id,
                        (Some("component"), "name") => Text::Name,
                        (Some("component"), "summary") => Text::Summary,
                        (Some("component"), "project_license") => Text::License,
                        (Some("component"), "developer_name") => Text::Developer,
                        (Some("developer"), "name") if in_description => Text::Developer,
                        (Some("categories"), "category") if in_description => Text::Category,
                        (Some("description"), "p") if in_description => Text::Paragraph,
                        (Some("ul" | "ol"), "li")
                            if grandparent == Some("description") && great == Some("component") =>
                        {
                            Text::ListItem
                        }
                        (_, "url") if top => attr(&tag, "type")
                            .as_deref()
                            .and_then(LinkKind::from_type)
                            .map_or(Text::None, Text::Url),
                        (_, "icon")
                            if top
                                && attr(&tag, "type").as_deref() == Some("cached")
                                && attr(&tag, "scale").is_none() =>
                        {
                            c.pending_icon_size = attr(&tag, "height")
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
                    if name == "release" {
                        note_release(c, &tag);
                    }
                }
                stack.push(name);
            }
            Event::Empty(tag) => {
                if let (Some(c), None) = (current.as_mut(), translated_depth) {
                    if tag.name().as_ref() == "release" {
                        note_release(c, &tag);
                    }
                }
            }
            Event::Text(t) if text_kind != Text::None && translated_depth.is_none() => {
                text.push_str(&t);
            }
            // quick-xml reports `&amp;` and `&#38;` as their own events.
            Event::GeneralRef(r) if text_kind != Text::None && translated_depth.is_none() => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    text.push(c);
                } else {
                    match r.as_ref() {
                        "amp" => text.push('&'),
                        "lt" => text.push('<'),
                        "gt" => text.push('>'),
                        "quot" => text.push('"'),
                        "apos" => text.push('\''),
                        // An entity XML doesn't define keeps its raw text.
                        other => {
                            text.push('&');
                            text.push_str(other);
                            text.push(';');
                        }
                    }
                }
            }
            Event::CData(t) if text_kind != Text::None && translated_depth.is_none() => {
                text.push_str(&t);
            }
            Event::End(tag) => {
                stack.pop();
                if translated_depth.is_some_and(|depth| depth == stack.len()) {
                    translated_depth = None;
                    continue;
                }
                let name = tag.name();
                if name.as_ref() == "component" {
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
                // A URL keeps its exact text so a stray edge tab or newline
                // gets it rejected by the link validator, not trimmed away.
                let value = if matches!(text_kind, Text::Url(_)) {
                    text.clone()
                } else {
                    collapse(&text)
                };
                match text_kind {
                    Text::Id => c.id = value,
                    Text::Name if c.meta.name.is_empty() => c.meta.name = value,
                    Text::Summary if c.meta.summary.is_empty() => c.meta.summary = value,
                    Text::License => c.meta.license = value,
                    Text::Url(kind) if !c.meta.links.iter().any(|(k, _)| *k == kind) => {
                        c.meta.links.push((kind, value));
                    }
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
            Event::Eof => {
                // quick-xml reports a plain EOF even inside open elements.
                if !stack.is_empty() {
                    error = Some(format!(
                        "the file ends inside {} open element(s)",
                        stack.len()
                    ));
                }
                break;
            }
            _ => {}
        }
        buf.clear();
    }
    (catalogue, error)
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
      <p>Made&nbsp;with care.</p>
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
      <release timestamp="1780000000" version="2.0"><description><p>Old</p></description></release>
      <release timestamp="1790000000" version="2.1"/>
    </releases>
  </component>
  <component type="desktop-application">
    <id>org.example.Bare</id>
    <name>Bare</name>
    <developer_name>Solo</developer_name>
  </component>
</components>"#;

    #[test]
    fn reads_every_known_url_type_and_ignores_others() {
        let xml = r#"<components><component type="desktop-application">
  <id>org.example.Links</id>
  <url type="homepage">https://example.org/</url>
  <url type="bugtracker">https://example.org/bugs</url>
  <url type="donation">https://example.org/donate</url>
  <url type="help">https://example.org/help</url>
  <url type="faq">https://example.org/faq</url>
  <url type="translate">https://example.org/tr</url>
  <url type="vcs-browser">https://example.org/src</url>
  <url type="contact">https://example.org/contact</url>
  <url type="contribute">https://example.org/contribute</url>
  <url type="unknown-kind">https://example.org/x</url>
  <url>https://example.org/untyped</url>
  <url type="homepage">https://example.org/second</url>
</component></components>"#;
        let dir = std::env::temp_dir().join("caerus-appstream-links-none");
        let meta = &parse(xml.as_bytes(), &dir)["org.example.Links"];
        let kinds: Vec<_> = meta.links.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            kinds,
            [
                LinkKind::Homepage,
                LinkKind::Bugtracker,
                LinkKind::Donation,
                LinkKind::Help,
                LinkKind::Faq,
                LinkKind::Translate,
                LinkKind::VcsBrowser,
                LinkKind::Contact,
                LinkKind::Contribute,
            ]
        );
        assert_eq!(meta.links[0].1, "https://example.org/", "first one wins");
        assert_eq!(meta.links[2].0.label(), "Donate");
        assert_eq!(meta.links[6].0.label(), "Source code");
    }

    #[test]
    fn url_text_is_kept_exact_so_edge_whitespace_is_rejected() {
        let xml = "<components><component><id>a.b</id>\
<url type=\"homepage\">https://example.org/&#x9;</url>\
<url type=\"help\">\nhttps://example.org/help</url></component></components>";
        let dir = std::env::temp_dir().join("caerus-appstream-edge-none");
        let meta = &parse(xml.as_bytes(), &dir)["a.b"];
        assert_eq!(meta.links.len(), 2);
        for (_, url) in &meta.links {
            assert_eq!(crate::ui::widgets::web_url(url), None, "{url:?}");
        }
    }

    #[test]
    fn reads_untranslated_details_of_each_component() {
        let dir = std::env::temp_dir().join(format!("caerus-appstream-{}", std::process::id()));
        let icons = dir.join("icons/128x128");
        std::fs::create_dir_all(&icons).unwrap();
        std::fs::write(icons.join("org.example.Paint.png"), b"png").unwrap();
        let catalogue = parse(SAMPLE.as_bytes(), &dir);
        let paint = &catalogue["org.example.Paint"];
        assert_eq!(paint.name, "Paint", "the untranslated name");
        assert_eq!(paint.summary, "Draw & paint pictures");
        assert_eq!(
            paint.description,
            "Paint is a simple painting program.\n• Layers\n• Brushes\n\nMade&nbsp;with care."
        );
        assert_eq!(paint.developer, "Example Team");
        assert_eq!(paint.license, "GPL-3.0-or-later");
        assert_eq!(
            paint.links,
            [
                (LinkKind::Bugtracker, "https://example.org/bugs".to_string()),
                (LinkKind::Homepage, "https://example.org/".to_string()),
            ]
        );
        assert_eq!(paint.categories, ["Graphics", "2DGraphics"]);
        assert_eq!(
            paint.release_version, "2.1",
            "the newest, not the first listed"
        );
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
        // A cut inside a tag is reported rather than treated as complete.
        let cut = &SAMPLE[..SAMPLE.find("<id>org.example.Bare").unwrap() + 2];
        let (_, error) = parse_checked(cut.as_bytes(), Path::new("/nonexistent"));
        assert!(error.is_some());
        // A clean EOF inside open elements is an error too.
        let (_, error) = parse_checked(
            b"<components><component><id>a</id></component><component><id>b",
            Path::new("/nonexistent"),
        );
        assert!(error.is_some());
    }

    #[test]
    fn an_invalid_utf8_byte_costs_only_its_own_text() {
        let mut xml = b"<components><component><id>a</id><name>X".to_vec();
        xml.push(0xff);
        xml.extend_from_slice(
            b"Y</name></component><component><id>b</id></component></components>",
        );
        let (catalogue, error) = parse_checked(&xml, Path::new("/nonexistent"));
        assert_eq!(error, None);
        assert_eq!(catalogue["a"].name, "X\u{fffd}Y");
        assert!(catalogue.contains_key("b"));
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

    #[test]
    fn staleness_follows_the_timestamp_not_the_epoch_dated_file() {
        let arch = std::env::temp_dir().join(format!("caerus-stale-{}", std::process::id()));
        let commit = arch.join("0123abcd");
        std::fs::create_dir_all(&commit).unwrap();
        let xml = commit.join("appstream.xml");
        std::fs::write(&xml, "<components/>").unwrap();
        // OSTree deploys files with the epoch as their mtime.
        std::fs::File::options()
            .write(true)
            .open(&xml)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        std::os::unix::fs::symlink("0123abcd", arch.join("active")).unwrap();
        std::fs::write(arch.join(".timestamp"), b"").unwrap();
        let week = std::time::Duration::from_secs(7 * 86400);
        let active = arch.join("active");
        assert!(!is_stale(&active, week), "just refreshed");
        std::fs::File::options()
            .write(true)
            .open(arch.join(".timestamp"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - 2 * week)
            .unwrap();
        assert!(is_stale(&active, week), "two weeks old");
        assert!(is_stale(&arch.join("missing"), week));
        std::fs::remove_dir_all(&arch).unwrap();
    }
}
