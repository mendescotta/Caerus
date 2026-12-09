//! Small shared building blocks for the task pages: the page header, the
//! icon + title empty state and the status pill. Spacing lives in CSS
//! (`.page-head`, `.empty-state`, `.pkg-status`) so a theme can change it.

use gtk::prelude::*;

/// `url` if it is safe to turn into a clickable link: http or https with a
/// non-empty host, a valid port, valid escapes and no whitespace or control
/// bytes. Anything else (other schemes such as `file:` or `javascript:`, no
/// host, unparsable) is `None` and should be shown as plain text. Use it for
/// every URL that comes from package or AppStream metadata.
pub fn web_url(url: &str) -> Option<&str> {
    if url.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }
    let uri = gtk::glib::Uri::parse(url, gtk::glib::UriFlags::NONE).ok()?;
    let scheme = uri.scheme();
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let host = uri.host()?;
    if host.is_empty() {
        return None;
    }
    if host.contains(':') && host.parse::<std::net::Ipv6Addr>().is_err() {
        return None;
    }
    let port = uri.port();
    (port == -1 || (1..=65535).contains(&port)).then_some(url)
}

/// Text of a rejected URL made safe to show in a label: control characters
/// (including NUL, which GTK would truncate at or panic on) become visible
/// `\u{..}` escapes.
pub fn display_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(any(feature = "flatpak", feature = "firmware", feature = "appimage"))]
/// A wrapping, selectable, non-clickable label for text that is not a link.
pub fn plain_url_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(&display_escape(text)));
    label.set_selectable(true);
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_max_width_chars(48);
    label
}

/// A link button for a validated URL, or a selectable plain label for one
/// that fails `web_url`.
#[cfg(any(feature = "flatpak", feature = "firmware", feature = "appimage"))]
pub fn link_or_text(url: &str, label: &str) -> gtk::Widget {
    if let Some(url) = web_url(url) {
        gtk::LinkButton::with_label(url, label).upcast()
    } else {
        let text = plain_url_label(&format!("{label}: {url}"));
        text.add_css_class("dim-label");
        text.upcast()
    }
}

/// Page heading with a subtitle line underneath.
#[derive(Clone)]
pub struct PageHeader {
    root: gtk::Box,
    subtitle: gtk::Label,
}

impl PageHeader {
    pub fn new(title: &str, subtitle: &str) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 2);
        root.add_css_class("page-head");
        let heading = gtk::Label::new(Some(title));
        heading.set_xalign(0.0);
        heading.add_css_class("title-2");
        heading.add_css_class("page-heading");
        heading.update_property(&[gtk::accessible::Property::Label(title)]);
        root.append(&heading);
        let subtitle_label = gtk::Label::new(Some(subtitle));
        subtitle_label.set_xalign(0.0);
        subtitle_label.set_wrap(true);
        subtitle_label.add_css_class("dim-label");
        subtitle_label.add_css_class("page-subtitle");
        subtitle_label.set_visible(!subtitle.is_empty());
        root.append(&subtitle_label);
        Self {
            root,
            subtitle: subtitle_label,
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn set_subtitle(&self, text: &str) {
        self.subtitle.set_text(text);
        self.subtitle.set_visible(!text.is_empty());
        self.subtitle
            .update_property(&[gtk::accessible::Property::Description(text)]);
    }

    #[cfg(test)]
    pub fn subtitle_text(&self) -> String {
        self.subtitle.text().to_string()
    }
}

/// A large icon, a title and an optional subtitle, centered in the page.
#[derive(Clone)]
pub struct EmptyState {
    root: gtk::Box,
    icon: gtk::Image,
    title: gtk::Label,
    subtitle: gtk::Label,
}

impl EmptyState {
    pub fn new(icon_name: &str, title: &str, subtitle: &str) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.add_css_class("empty-state");
        root.set_valign(gtk::Align::Center);
        root.set_halign(gtk::Align::Center);
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(64);
        icon.add_css_class("empty-state-icon");
        root.append(&icon);
        let title_label = gtk::Label::new(Some(title));
        title_label.add_css_class("title-3");
        title_label.set_wrap(true);
        title_label.set_justify(gtk::Justification::Center);
        root.append(&title_label);
        let subtitle_label = gtk::Label::new(Some(subtitle));
        subtitle_label.add_css_class("dim-label");
        subtitle_label.set_wrap(true);
        subtitle_label.set_justify(gtk::Justification::Center);
        subtitle_label.set_max_width_chars(60);
        subtitle_label.set_visible(!subtitle.is_empty());
        root.append(&subtitle_label);
        Self {
            root,
            icon,
            title: title_label,
            subtitle: subtitle_label,
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn set(&self, icon_name: &str, title: &str, subtitle: &str) {
        self.icon.set_icon_name(Some(icon_name));
        self.title.set_text(title);
        self.subtitle.set_text(subtitle);
        self.subtitle.set_visible(!subtitle.is_empty());
        let description = if subtitle.is_empty() {
            title.to_string()
        } else {
            format!("{title}. {subtitle}")
        };
        self.root
            .update_property(&[gtk::accessible::Property::Description(&description)]);
    }

    /// Append an action (for example a retry button) under the text.
    pub fn add_action(&self, button: &impl IsA<gtk::Widget>) {
        self.root.append(button);
    }

    #[cfg(test)]
    pub fn title_text(&self) -> String {
        self.title.text().to_string()
    }

    #[cfg(test)]
    pub fn subtitle_text(&self) -> String {
        self.subtitle.text().to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PillKind {
    Done,
    Failed,
    Held,
    Neutral,
    Warn,
    Accent,
}

impl PillKind {
    const ALL: [Self; 6] = [
        Self::Done,
        Self::Failed,
        Self::Held,
        Self::Neutral,
        Self::Warn,
        Self::Accent,
    ];

    const fn class(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Held => "held",
            Self::Neutral => "neutral",
            Self::Warn => "warn",
            Self::Accent => "accent",
        }
    }
}

/// One status pill style (`.pkg-status` plus a variant) for rows, dialogs and
/// history, instead of per-place coloured text.
pub fn status_pill(text: &str, kind: PillKind) -> gtk::Label {
    let pill = gtk::Label::new(None);
    pill.add_css_class("chip");
    pill.add_css_class("pkg-status");
    pill.set_valign(gtk::Align::Center);
    set_pill(&pill, text, kind);
    pill
}

pub fn set_pill(pill: &gtk::Label, text: &str, kind: PillKind) {
    // Rows update their pill text on every progress event but usually keep
    // the same kind (e.g. repeated "Accent" stages); skip the CSS churn
    // unless the kind actually changed.
    if !pill.has_css_class(kind.class()) {
        for other in PillKind::ALL {
            pill.remove_css_class(other.class());
        }
        pill.add_css_class(kind.class());
    }
    pill.set_text(text);
}

#[cfg(test)]
mod url_tests {
    use super::{display_escape, web_url};

    #[test]
    fn accepts_http_and_https() {
        for u in [
            "https://example.org",
            "http://example.org/",
            "HTTPS://Example.org/a?b=c#d",
            "https://example.org:8080/x",
            "https://user@example.org/",
            "http://127.0.0.1:3000",
            "http://[::1]:80/",
            "https://example.org/%41?q=%20",
        ] {
            assert_eq!(web_url(u), Some(u), "{u}");
        }
    }

    #[test]
    fn rejects_everything_else() {
        for u in [
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
            "ftp://example.org/",
            "example.org",
            "https://",
            "https:///path",
            "http://:80/",
            "http://user@/x",
            "http://[]/",
            "https://exa mple.org",
            " https://example.org",
            "https://example.org/\n",
            "https://example.org/\x07",
            "https://example.org/\x7f",
            "https://example.org/a b",
            "https://example.org:abc/",
            "https://example.org:0/",
            "https://example.org:70000/",
            "https://[not-ip]/",
            "https://[1.2.3.4]/",
            "https://example.org/%zz",
        ] {
            assert_eq!(web_url(u), None, "{u:?}");
        }
    }

    #[test]
    fn display_escape_keeps_text_after_nul() {
        let shown = display_escape("https://a/\0tail\n");
        assert_eq!(shown, "https://a/\\u{0}tail\\u{a}");
        assert!(!shown.contains('\0'));
    }
}
