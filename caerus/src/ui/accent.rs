//! Desktop accent colour for the optional built-in Caerus theme.
//!
//! Everything here is GTK-free so it can be unit-tested: colour parsing, the
//! user GTK 4 CSS reader (`@define-color accent_bg_color ...`, following simple
//! `@import`s), source priority and the contrast guard. `theme.rs` feeds the
//! result into an extra CSS provider. The idea (keep the theme's own design,
//! take only the desktop accent, fall back when unreadable) follows Shelly's
//! accent handling (Seafoam-Labs/Shelly-ALPM, GPL-3.0).

#![cfg_attr(feature = "adwaita", allow(dead_code))]

use std::collections::HashMap;
use std::path::Path;

/// An opaque sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

/// Parse `#rgb`, `#rrggbb`, and `rgb()`/`rgba()` in either the legacy comma
/// form (`rgb(53, 132, 228)`) or the modern space form (`rgb(53 132 228 /
/// 100%)`); channels and alpha may be numbers or percentages. A colour that is
/// not fully opaque (alpha below 1) is "no opinion": nothing is composited.
/// Anything else (names, `alpha()`, `mix()`, `@refs`, `#rrggbbaa`) is rejected.
pub fn parse_color(input: &str) -> Option<Rgb> {
    let s = input.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let nibble = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok();
        return match hex.len() {
            3 => Some(Rgb(nibble(0)? * 17, nibble(1)? * 17, nibble(2)? * 17)),
            6 => {
                let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
                Some(Rgb(byte(0)?, byte(2)?, byte(4)?))
            }
            _ => None,
        };
    }
    let lower = s.to_ascii_lowercase();
    let body = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let (channels, alpha): (Vec<&str>, Option<&str>) = if body.contains(',') {
        if body.contains('/') {
            return None;
        }
        let mut parts: Vec<&str> = body.split(',').map(str::trim).collect();
        let alpha = (parts.len() == 4).then(|| parts.remove(3));
        (parts, alpha)
    } else {
        let (left, alpha) = match body.split_once('/') {
            Some((l, a)) => (l, Some(a.trim())),
            None => (body, None),
        };
        (left.split_whitespace().collect(), alpha)
    };
    if channels.len() != 3 {
        return None;
    }
    let channel = |p: &str| -> Option<u8> {
        let value = match p.strip_suffix('%') {
            Some(pct) => pct.trim().parse::<f64>().ok()? * 255.0 / 100.0,
            None => p.parse::<f64>().ok()?,
        };
        (value.is_finite() && (0.0..=255.0).contains(&value)).then(|| value.round() as u8)
    };
    if let Some(alpha) = alpha {
        let value = match alpha.strip_suffix('%') {
            Some(pct) => pct.trim().parse::<f64>().ok()? / 100.0,
            None => alpha.parse::<f64>().ok()?,
        };
        if !value.is_finite() || !(0.999..=1.0).contains(&value) {
            return None;
        }
    }
    Some(Rgb(
        channel(channels[0])?,
        channel(channels[1])?,
        channel(channels[2])?,
    ))
}

// ---- GTK CSS reading --------------------------------------------------

/// Largest user CSS file read, and the `@import` limits.
const MAX_CSS_BYTES: u64 = 256 * 1024;
const MAX_IMPORT_DEPTH: usize = 3;
const MAX_FILES: usize = 8;
/// The entry files, in lookup order; also what is watched before the first
/// scan has reported which files it looked up.
pub const DEFAULT_FILES: [&str; 2] = ["gtk.css", "colors.css"];
/// Longest `@name` reference chain followed when resolving a colour.
const MAX_REF_DEPTH: usize = 8;

/// A statement of interest in a CSS file, in file order.
enum Item {
    Define(String, String),
    Import(String),
}

/// Scan top-level statements only: braces, strings and comments are tracked,
/// so a directive after a rule block counts and one inside a block does not.
fn parse_items(css: &str) -> Vec<Item> {
    let mut items = Vec::new();
    let mut statement = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = css.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if depth == 0 {
                statement.push(c);
            }
            if c == '\\' {
                if let Some(next) = chars.next() {
                    if depth == 0 {
                        statement.push(next);
                    }
                }
            } else if c == q || c == '\n' {
                quote = None;
            }
            continue;
        }
        match c {
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = '\0';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
                // A comment separates tokens: `@define-color/**/name`.
                if depth == 0 {
                    statement.push(' ');
                }
            }
            '"' | '\'' => {
                quote = Some(c);
                if depth == 0 {
                    statement.push(c);
                }
            }
            '{' => {
                // What came before was a selector or at-rule prelude.
                depth += 1;
                statement.clear();
            }
            '}' => {
                depth = depth.saturating_sub(1);
                statement.clear();
            }
            ';' if depth == 0 => {
                push_item(&mut items, &statement);
                statement.clear();
            }
            _ if depth == 0 => statement.push(c),
            _ => {}
        }
    }
    items
}

fn push_item(items: &mut Vec<Item>, statement: &str) {
    let st = statement.trim();
    if let Some(rest) = st.strip_prefix("@define-color") {
        let rest = rest.trim_start();
        let name_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let (name, value) = rest.split_at(name_end);
        if !name.is_empty() && !value.trim().is_empty() {
            items.push(Item::Define(name.to_owned(), value.trim().to_owned()));
        }
    } else if let Some(rest) = st.strip_prefix("@import") {
        let rest = rest.trim();
        let rest = rest
            .strip_prefix("url(")
            .and_then(|r| r.strip_suffix(')'))
            .unwrap_or(rest)
            .trim();
        let name = rest
            .strip_prefix('"')
            .and_then(|r| r.strip_suffix('"'))
            .or_else(|| rest.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')));
        if let Some(name) = name {
            items.push(Item::Import(name.to_owned()));
        }
    }
}

/// Only plain file names in the same directory are followed.
fn is_local_import(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.contains("..")
}

/// Collect every `@define-color` reachable from `entry`, later definitions
/// (and imports, which are inlined where they appear) overriding earlier ones.
/// `read` returns a file's text by name.
pub fn collect_defines(
    entry: &str,
    read: &dyn Fn(&str) -> Option<String>,
) -> HashMap<String, String> {
    collect_defines_tracked(entry, read, &mut Vec::new())
}

/// Like `collect_defines`, also recording every file name looked up (even
/// ones that do not exist yet), so changes to any of them can be watched.
pub fn collect_defines_tracked(
    entry: &str,
    read: &dyn Fn(&str) -> Option<String>,
    files: &mut Vec<String>,
) -> HashMap<String, String> {
    collect_defines_limited(entry, read, files, MAX_FILES)
}

/// `collect_defines_tracked` that stops looking files up once `files` holds
/// `limit` names.
fn collect_defines_limited(
    entry: &str,
    read: &dyn Fn(&str) -> Option<String>,
    files: &mut Vec<String>,
    limit: usize,
) -> HashMap<String, String> {
    fn walk(
        name: &str,
        read: &dyn Fn(&str) -> Option<String>,
        depth: usize,
        files: &mut Vec<String>,
        out: &mut HashMap<String, String>,
        limit: usize,
    ) {
        if files.len() >= limit {
            return;
        }
        files.push(name.to_owned());
        let Some(text) = read(name) else { return };
        for item in parse_items(&text) {
            match item {
                Item::Define(n, v) => {
                    out.insert(n, v);
                }
                Item::Import(file) => {
                    if depth < MAX_IMPORT_DEPTH && is_local_import(&file) {
                        walk(&file, read, depth + 1, files, out, limit);
                    }
                }
            }
        }
    }
    let mut out = HashMap::new();
    walk(entry, read, 0, files, &mut out, limit);
    out
}

/// Resolve a named colour, following `@other` references a bounded number of
/// times.
pub fn resolve_named(defines: &HashMap<String, String>, name: &str) -> Option<Rgb> {
    let mut value = defines.get(name)?.as_str();
    for _ in 0..=MAX_REF_DEPTH {
        match value.trim().strip_prefix('@') {
            Some(next) => value = defines.get(next.trim())?.as_str(),
            None => return parse_color(value),
        }
    }
    None
}

/// The accent a CSS file (plus its imports) defines: `accent_bg_color`, else
/// `accent_color`.
pub fn accent_from_defines(defines: &HashMap<String, String>) -> Option<Rgb> {
    resolve_named(defines, "accent_bg_color").or_else(|| resolve_named(defines, "accent_color"))
}

/// What reading the user's GTK 4 CSS found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CssScan {
    pub accent: Option<Rgb>,
    /// Every file name looked up (entry files and their imports).
    pub files: Vec<String>,
}

/// Accent from the user's `gtk.css`, then `colors.css`, in `dir`
/// (`~/.config/gtk-4.0`). Unreadable, oversized or unparsable files are
/// skipped.
pub fn scan_user_css(dir: &Path) -> CssScan {
    let read = |name: &str| read_bounded(&dir.join(name));
    let mut scan = CssScan::default();
    for (i, entry) in DEFAULT_FILES.iter().enumerate() {
        // gtk.css and its imports leave one lookup for the colors.css fallback.
        let limit = if i + 1 < DEFAULT_FILES.len() {
            MAX_FILES - (DEFAULT_FILES.len() - 1 - i)
        } else {
            MAX_FILES
        };
        let defines = collect_defines_limited(entry, &read, &mut scan.files, limit);
        if scan.accent.is_none() {
            scan.accent = accent_from_defines(&defines);
        }
    }
    scan
}

#[cfg(test)]
pub fn accent_from_user_css(dir: &Path) -> Option<Rgb> {
    scan_user_css(dir).accent
}

/// Whether a change to `name` (a file in the watched directory, or the
/// directory itself while it is being created from its parent) can change the
/// accent: any file the last scan looked up, or the directory's own name.
pub fn change_is_relevant(name: &str, scanned: &[String], dir_name: &str) -> bool {
    name == dir_name || scanned.iter().any(|f| f == name)
}

/// Read a small regular file without ever blocking: the open is non-blocking
/// (a FIFO without a writer would otherwise hang) and the type is checked on
/// the opened handle.
fn read_bounded(path: &Path) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_CSS_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= MAX_CSS_BYTES).then_some(text)
}

/// The portal's `accent-color` (three doubles in 0..1). Anything outside
/// that range (the spec's "no accent" is out of range) means no opinion.
pub fn portal_accent(r: f64, g: f64, b: f64) -> Option<Rgb> {
    let channel =
        |v: f64| (v.is_finite() && (0.0..=1.0).contains(&v)).then(|| (v * 255.0).round() as u8);
    Some(Rgb(channel(r)?, channel(g)?, channel(b)?))
}

/// Priority: user GTK CSS, then the portal.
pub fn pick_source(css: Option<Rgb>, portal: Option<Rgb>) -> Option<Rgb> {
    css.or(portal)
}

// ---- contrast ---------------------------------------------------------

fn linear(c: u8) -> f64 {
    let v = f64::from(c) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub fn luminance(c: Rgb) -> f64 {
    0.2126 * linear(c.0) + 0.7152 * linear(c.1) + 0.0722 * linear(c.2)
}

/// WCAG contrast ratio, 1..21.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub const WHITE: Rgb = Rgb(255, 255, 255);
pub const BLACK: Rgb = Rgb(0, 0, 0);
/// Dark enough that either it or white reaches 4.5:1 on any single colour.
pub const NEAR_BLACK: Rgb = Rgb(5, 5, 5);

pub const MIN_TEXT_CONTRAST: f64 = 4.5;
pub const MIN_SURFACE_CONTRAST: f64 = 3.0;

/// Linear blend of `a` toward `target` by `t` (0..1), in sRGB like CSS
/// `alpha()` compositing.
pub fn blend(a: Rgb, target: Rgb, t: f64) -> Rgb {
    let mix = |x: u8, y: u8| (f64::from(x) * (1.0 - t) + f64::from(y) * t).round() as u8;
    Rgb(mix(a.0, target.0), mix(a.1, target.1), mix(a.2, target.2))
}

/// Strength of the white/black overlay the theme uses for a suggested-action
/// button's hover and active states.
pub const STATE_SHIFT: f64 = 0.14;
/// The strongest accent tint text is drawn over (`alpha(@caerus_accent, ..)`).
const MAX_TINT: f64 = 0.22;

/// The fills a button-like accent shows: normal, hover, active.
pub fn button_states(bg: Rgb) -> [Rgb; 3] {
    [
        bg,
        blend(bg, WHITE, STATE_SHIFT),
        blend(bg, BLACK, STATE_SHIFT),
    ]
}

/// The better of white and near-black as text on every given fill, with the
/// worst contrast that choice gives.
pub fn best_foreground(fills: &[Rgb]) -> (Rgb, f64) {
    let worst = |fg: Rgb| {
        fills
            .iter()
            .map(|f| contrast(fg, *f))
            .fold(f64::INFINITY, f64::min)
    };
    let (w, b) = (worst(WHITE), worst(NEAR_BLACK));
    if w >= b {
        (WHITE, w)
    } else {
        (NEAR_BLACK, b)
    }
}

fn to_hsl(c: Rgb) -> (f64, f64, f64) {
    let (r, g, b) = (
        f64::from(c.0) / 255.0,
        f64::from(c.1) / 255.0,
        f64::from(c.2) / 255.0,
    );
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn from_hsl(h: f64, s: f64, l: f64) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h / 60.0).floor() as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_byte = |v: f64| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgb(to_byte(r), to_byte(g), to_byte(b))
}

/// Largest lightness shift tried before giving up on a colour.
const MAX_LIGHTNESS_SHIFT: f64 = 0.35;

fn min_contrast(c: Rgb, backgrounds: &[Rgb]) -> f64 {
    backgrounds
        .iter()
        .map(|bg| contrast(c, *bg))
        .fold(f64::INFINITY, f64::min)
}

/// What to do with a desktop accent as a fill colour on a theme variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Usable as it is.
    Keep(Rgb),
    /// Lightness moved until it fits.
    Adjusted(Rgb),
    /// Cannot be made to fit; use the built-in palette.
    Fallback,
}

/// An accent fill fits when it stands out from the surfaces (3:1) and white
/// or near-black text stays at 4.5:1 in its normal, hover and active states.
fn fits(bg: Rgb, surfaces: &[Rgb]) -> bool {
    min_contrast(bg, surfaces) >= MIN_SURFACE_CONTRAST
        && best_foreground(&button_states(bg)).1 >= MIN_TEXT_CONTRAST
}

/// Contrast guard for `accent`: keep it, or shift its lightness by the least
/// amount that fits (darker first on a light theme, lighter first on a dark
/// one), or give up.
pub fn decide(accent: Rgb, dark: bool, surfaces: &[Rgb]) -> Decision {
    if fits(accent, surfaces) {
        return Decision::Keep(accent);
    }
    let (h, s, l) = to_hsl(accent);
    let signs = if dark { [1.0, -1.0] } else { [-1.0, 1.0] };
    for k in 1..=(MAX_LIGHTNESS_SHIFT * 100.0) as i32 {
        for sign in signs {
            let l2 = l + sign * f64::from(k) / 100.0;
            if !(0.0..=1.0).contains(&l2) {
                continue;
            }
            let candidate = from_hsl(h, s, l2);
            if fits(candidate, surfaces) {
                return Decision::Adjusted(candidate);
            }
        }
    }
    Decision::Fallback
}

/// The accent as text colour: the accent itself if it reads at 4.5:1 on the
/// surfaces and on the accent tints drawn behind text, else the nearest
/// lightness (lighter on dark, darker on light) that does.
pub fn text_colour(accent: Rgb, dark: bool, surfaces: &[Rgb]) -> Rgb {
    let mut backgrounds = surfaces.to_vec();
    backgrounds.extend(surfaces.iter().map(|s| blend(*s, accent, MAX_TINT)));
    if min_contrast(accent, &backgrounds) >= MIN_TEXT_CONTRAST {
        return accent;
    }
    let (h, s, l) = to_hsl(accent);
    let step = if dark { 0.01 } else { -0.01 };
    for k in 1..=100 {
        let l2 = l + step * f64::from(k);
        if !(0.0..=1.0).contains(&l2) {
            break;
        }
        let candidate = from_hsl(h, s, l2);
        // The tint is of the fill accent; the text stays on the same hue.
        if min_contrast(candidate, &backgrounds) >= MIN_TEXT_CONTRAST {
            return candidate;
        }
    }
    if dark {
        WHITE
    } else {
        NEAR_BLACK
    }
}

/// The final colours to draw with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accent {
    /// Fill: buttons, switches, scrollbars, focus rings.
    pub bg: Rgb,
    /// Text on `bg`, in every state.
    pub fg: Rgb,
    /// Accent-coloured text on the theme surfaces.
    pub text: Rgb,
    pub hover: Rgb,
    pub active: Rgb,
    pub adjusted: bool,
}

/// Why the built-in green was kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Desktop(Accent),
    /// No source had a usable colour.
    NoSource,
    /// A colour was found but cannot be made readable on this theme.
    Unreadable(Rgb),
}

pub fn resolve(css: Option<Rgb>, portal: Option<Rgb>, dark: bool, surfaces: &[Rgb]) -> Outcome {
    let Some(raw) = pick_source(css, portal) else {
        return Outcome::NoSource;
    };
    let (bg, adjusted) = match decide(raw, dark, surfaces) {
        Decision::Keep(c) => (c, false),
        Decision::Adjusted(c) => (c, true),
        Decision::Fallback => return Outcome::Unreadable(raw),
    };
    let [_, hover, active] = button_states(bg);
    Outcome::Desktop(Accent {
        bg,
        fg: best_foreground(&[bg, hover, active]).0,
        text: text_colour(bg, dark, surfaces),
        hover,
        active,
        adjusted,
    })
}

/// The override sheet: only accent-related names, as literal values so it does
/// not depend on how the theme sheet's own aliases resolve.
pub fn override_css(a: Accent) -> String {
    let (bg, fg, text) = (a.bg.hex(), a.fg.hex(), a.text.hex());
    let (hover, active) = (a.hover.hex(), a.active.hex());
    format!(
        "@define-color caerus_accent {bg};\n\
         @define-color caerus_accent_fg {fg};\n\
         @define-color caerus_accent_text {text};\n\
         @define-color caerus_accent_hover {hover};\n\
         @define-color caerus_accent_active {active};\n\
         @define-color accent_color {text};\n\
         @define-color accent_bg_color {bg};\n\
         @define-color accent_fg_color {fg};\n"
    )
}

/// The surfaces an accent is drawn on (window, view, card) in a palette sheet.
pub fn palette_surfaces(sheet: &str) -> Vec<Rgb> {
    let defs = collect_defines("palette", &|_| Some(sheet.to_owned()));
    ["caerus_window", "caerus_view", "caerus_card"]
        .iter()
        .filter_map(|n| resolve_named(&defs, n))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_functional_colours() {
        assert_eq!(parse_color("#fff"), Some(Rgb(255, 255, 255)));
        assert_eq!(parse_color(" #2f6b4c "), Some(Rgb(0x2f, 0x6b, 0x4c)));
        assert_eq!(parse_color("#A1b"), Some(Rgb(0xaa, 0x11, 0xbb)));
        assert_eq!(parse_color("rgb(1, 2, 3)"), Some(Rgb(1, 2, 3)));
        assert_eq!(parse_color("RGB(100%, 0%, 50%)"), Some(Rgb(255, 0, 128)));
        assert_eq!(parse_color("rgba(10,20,30,1)"), Some(Rgb(10, 20, 30)));
        assert_eq!(parse_color("rgba(10,20,30,1.0)"), Some(Rgb(10, 20, 30)));
        assert_eq!(parse_color("rgba(10,20,30,100%)"), Some(Rgb(10, 20, 30)));
    }

    #[test]
    fn parses_modern_space_separated_syntax() {
        let blue = Some(Rgb(53, 132, 228));
        assert_eq!(parse_color("rgb(53 132 228)"), blue);
        assert_eq!(parse_color("rgb(53 132 228 / 100%)"), blue);
        assert_eq!(parse_color("rgb(53 132 228/1)"), blue);
        assert_eq!(parse_color("rgba(53   132 228 / 1.0)"), blue);
        assert_eq!(
            parse_color("rgb(100% 0% 50% / 100%)"),
            Some(Rgb(255, 0, 128))
        );
        // Not fully opaque: no opinion, never composited.
        assert_eq!(parse_color("rgb(53 132 228 / 50%)"), None);
        assert_eq!(parse_color("rgb(53 132 228 / 0.5)"), None);
        assert_eq!(parse_color("rgb(53, 132, 228, 90%)"), None);
        // Mixed or malformed forms.
        assert_eq!(parse_color("rgb(53, 132 228)"), None);
        assert_eq!(parse_color("rgb(53 132 228, 1)"), None);
        assert_eq!(parse_color("rgb(53, 132, 228 / 1)"), None);
        assert_eq!(parse_color("rgb(53 132 / 1)"), None);
        assert_eq!(parse_color("rgb(53 132 228 / )"), None);
    }

    #[test]
    fn rejects_everything_else() {
        for bad in [
            "",
            "#",
            "#12",
            "#1234",
            "#12345",
            "#1234567",
            "#gggggg",
            "#ff00ff80",
            "red",
            "rgb(1,2)",
            "rgb(1,2,3,4)",
            "rgba(1,2,3,0.5)",
            "rgba(1,2,3,0)",
            "rgb(256,0,0)",
            "rgb(-1,0,0)",
            "rgb(a,b,c)",
            "rgb(1,2,3",
            "rgb 1 2 3",
            "alpha(#fff, 0.5)",
            "@accent",
            "mix(#fff, #000, 0.5)",
            "rgb(nan,0,0)",
            "#é12345",
            "rgb()",
            "rgb(1 2 3 4)",
        ] {
            assert_eq!(parse_color(bad), None, "{bad:?}");
        }
    }

    fn fixture<'a>(files: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            files
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, t)| (*t).to_owned())
        }
    }

    #[test]
    fn reads_define_color_with_comments_and_references() {
        let css = "/* @define-color accent_bg_color #000000; */\n\
                   @define-color blue_3 #3584e4;\n\
                   @define-color accent_bg_color @blue_3;\n\
                   window { color: red; }";
        let files = [("gtk.css", css)];
        let defs = collect_defines("gtk.css", &fixture(&files));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(0x35, 0x84, 0xe4)));
    }

    #[test]
    fn a_comment_between_directive_and_name_still_separates_them() {
        let css = "@define-color/**/accent_bg_color/**/#3584e4;";
        let defs = collect_defines("gtk.css", &fixture(&[("gtk.css", css)]));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(0x35, 0x84, 0xe4)));
    }

    #[test]
    fn missing_imports_cannot_use_up_the_colors_css_lookup() {
        let dir = temp_dir("reserve");
        let imports: String = (0..7).map(|i| format!("@import \"m{i}.css\";\n")).collect();
        std::fs::write(dir.join("gtk.css"), imports).unwrap();
        std::fs::write(
            dir.join("colors.css"),
            "@define-color accent_bg_color #3584e4;",
        )
        .unwrap();
        let scan = scan_user_css(&dir);
        assert_eq!(scan.accent, Some(Rgb(0x35, 0x84, 0xe4)));
        assert!(scan.files.iter().any(|f| f == "colors.css"));
        assert!(scan.files.len() <= MAX_FILES);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn accent_bg_color_beats_accent_color_and_last_definition_wins() {
        let css = "@define-color accent_color #111111;\n\
                   @define-color accent_color #222222;";
        let defs = collect_defines("gtk.css", &fixture(&[("gtk.css", css)]));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(0x22, 0x22, 0x22)));
        let css = "@define-color accent_color #111111;\n\
                   @define-color accent_bg_color rgb(9,9,9);";
        let defs = collect_defines("gtk.css", &fixture(&[("gtk.css", css)]));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(9, 9, 9)));
    }

    #[test]
    fn follows_simple_local_imports_only_and_bounded() {
        let files = [
            (
                "gtk.css",
                "@import \"colors.css\";\n@import url(\"../evil.css\");\n@import 'sub/x.css';",
            ),
            ("colors.css", "@define-color accent_bg_color #ff0000;"),
            ("../evil.css", "@define-color accent_bg_color #00ff00;"),
            ("sub/x.css", "@define-color accent_bg_color #0000ff;"),
        ];
        let defs = collect_defines("gtk.css", &fixture(&files));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(255, 0, 0)));

        // A later definition in the importing file overrides the import.
        let files = [
            (
                "gtk.css",
                "@import \"c.css\";\n@define-color accent_bg_color #010203;",
            ),
            ("c.css", "@define-color accent_bg_color #ff0000;"),
        ];
        let defs = collect_defines("gtk.css", &fixture(&files));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(1, 2, 3)));

        // Import cycles terminate.
        let files = [
            ("a.css", "@import \"b.css\";"),
            (
                "b.css",
                "@import \"a.css\";\n@define-color accent_color #123456;",
            ),
        ];
        let defs = collect_defines("a.css", &fixture(&files));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(0x12, 0x34, 0x56)));
    }

    #[test]
    fn reference_loops_and_unparsable_values_give_nothing() {
        let css = "@define-color accent_bg_color @accent_color;\n\
                   @define-color accent_color @accent_bg_color;";
        let defs = collect_defines("gtk.css", &fixture(&[("gtk.css", css)]));
        assert_eq!(accent_from_defines(&defs), None);
        let css = "@define-color accent_bg_color purple;\n@define-color accent_color #abcdef;";
        let defs = collect_defines("gtk.css", &fixture(&[("gtk.css", css)]));
        // The unparsable accent_bg_color falls through to accent_color.
        assert_eq!(accent_from_defines(&defs), Some(Rgb(0xab, 0xcd, 0xef)));
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("caerus-accent-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn directives_after_rule_blocks_count_and_inside_blocks_do_not() {
        let css = "button { color: red; }\n\
                   @define-color accent_bg_color #112233;\n\
                   window { @define-color accent_bg_color #ffffff; }\n\
                   @media (min-width: 1px) { @define-color accent_color #000000; }\n\
                   /* } */ label { content: \"}\"; }\n\
                   @define-color blue_1 #010203;";
        let defs = collect_defines("g", &fixture(&[("g", css)]));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(0x11, 0x22, 0x33)));
        assert_eq!(resolve_named(&defs, "blue_1"), Some(Rgb(1, 2, 3)));
        assert!(!defs.contains_key("accent_color"));
        // Stray braces never underflow, and strings hide semicolons.
        let css = "} } @define-color a #0a0a0a; x { y: \"; @define-color b #fff;\" }";
        let defs = collect_defines("g", &fixture(&[("g", css)]));
        assert_eq!(resolve_named(&defs, "a"), Some(Rgb(10, 10, 10)));
        assert!(!defs.contains_key("b"));
        // An import after a rule block is still followed.
        let files = [
            ("g", "a { b: c; }\n@import \"palette\";"),
            ("palette", "@define-color accent_bg_color #0a0b0c;"),
        ];
        let defs = collect_defines("g", &fixture(&files));
        assert_eq!(accent_from_defines(&defs), Some(Rgb(10, 11, 12)));
    }

    #[test]
    fn user_css_directory_prefers_gtk_css_then_colors_css() {
        let dir = temp_dir("dir");
        assert_eq!(accent_from_user_css(&dir), None);
        std::fs::write(
            dir.join("colors.css"),
            "@define-color accent_bg_color #0a0b0c;",
        )
        .unwrap();
        assert_eq!(accent_from_user_css(&dir), Some(Rgb(10, 11, 12)));
        std::fs::write(dir.join("gtk.css"), "@define-color accent_color #010101;").unwrap();
        assert_eq!(accent_from_user_css(&dir), Some(Rgb(1, 1, 1)));
        // An oversized gtk.css is ignored.
        let big = format!(
            "@define-color accent_bg_color #ff0000;\n/*{}*/",
            " ".repeat(MAX_CSS_BYTES as usize)
        );
        std::fs::write(dir.join("gtk.css"), big).unwrap();
        assert_eq!(accent_from_user_css(&dir), Some(Rgb(10, 11, 12)));
        // A directory named gtk.css is not a file.
        std::fs::remove_file(dir.join("gtk.css")).unwrap();
        std::fs::create_dir(dir.join("gtk.css")).unwrap();
        assert_eq!(accent_from_user_css(&dir), Some(Rgb(10, 11, 12)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fifo_without_a_writer_does_not_hang_the_scan() {
        let dir = temp_dir("fifo");
        let fifo = dir.join("colors.css");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("mkfifo unavailable; skipping");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        std::fs::write(dir.join("gtk.css"), "@import \"colors.css\";").unwrap();
        // Run off-thread so a regression fails the test instead of hanging it.
        let (tx, rx) = std::sync::mpsc::channel();
        let scan_dir = dir.clone();
        std::thread::spawn(move || {
            let _ = tx.send(scan_user_css(&scan_dir));
        });
        let scan = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("scanning a FIFO must not block");
        assert_eq!(scan.accent, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_records_every_file_it_looked_up_and_the_filter_uses_them() {
        let dir = temp_dir("scan");
        std::fs::write(dir.join("gtk.css"), "@import \"palette\";").unwrap();
        std::fs::write(
            dir.join("palette"),
            "@define-color accent_bg_color #0a0b0c;",
        )
        .unwrap();
        let scan = scan_user_css(&dir);
        assert_eq!(scan.accent, Some(Rgb(10, 11, 12)));
        // colors.css does not exist yet but is still watched.
        assert_eq!(scan.files, ["gtk.css", "palette", "colors.css"]);
        for name in ["gtk.css", "palette", "colors.css", "gtk-4.0"] {
            assert!(change_is_relevant(name, &scan.files, "gtk-4.0"), "{name}");
        }
        for name in ["other.css", "palette~", ".goutputstream-x", "gtk-3.0"] {
            assert!(!change_is_relevant(name, &scan.files, "gtk-4.0"), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn portal_accent_needs_all_channels_in_range() {
        assert_eq!(portal_accent(0.0, 0.5, 1.0), Some(Rgb(0, 128, 255)));
        assert_eq!(portal_accent(-1.0, -1.0, -1.0), None);
        assert_eq!(portal_accent(0.2, 1.5, 0.2), None);
        assert_eq!(portal_accent(f64::NAN, 0.0, 0.0), None);
    }

    #[test]
    fn user_css_beats_portal() {
        let a = Some(Rgb(1, 2, 3));
        let b = Some(Rgb(4, 5, 6));
        assert_eq!(pick_source(a, b), a);
        assert_eq!(pick_source(None, b), b);
        assert_eq!(pick_source(None, None), None);
    }

    #[test]
    fn contrast_matches_wcag_reference_values() {
        assert!((contrast(WHITE, Rgb(0, 0, 0)) - 21.0).abs() < 1e-9);
        assert!((contrast(WHITE, WHITE) - 1.0).abs() < 1e-9);
        // #767676 on white is the classic 4.54:1.
        assert!((contrast(WHITE, Rgb(0x76, 0x76, 0x76)) - 4.54).abs() < 0.01);
    }

    #[test]
    fn button_states_follow_the_css_overlays() {
        // The built-in palettes' literal hover/active colours are these.
        let [normal, hover, active] = button_states(Rgb(0x2f, 0x6b, 0x4c));
        assert_eq!(normal, Rgb(0x2f, 0x6b, 0x4c));
        assert_eq!(hover, Rgb(0x4c, 0x80, 0x65));
        assert_eq!(active, Rgb(0x28, 0x5c, 0x41));
        let [_, hover, active] = button_states(Rgb(0x7f, 0xd1, 0xa5));
        assert_eq!(hover, Rgb(0x91, 0xd7, 0xb2));
        assert_eq!(active, Rgb(0x6d, 0xb4, 0x8e));
    }

    const LIGHT_BG: [Rgb; 2] = [Rgb(0xee, 0xf5, 0xf1), WHITE];
    const DARK_BG: [Rgb; 2] = [Rgb(0x14, 0x1a, 0x17), Rgb(0x10, 0x15, 0x12)];

    /// The invariant every desktop accent that is used must satisfy.
    fn assert_fits(a: Accent, dark: bool, surfaces: &[Rgb]) {
        for fill in button_states(a.bg) {
            assert!(contrast(a.fg, fill) >= MIN_TEXT_CONTRAST, "fg on {fill:?}");
        }
        assert!(min_contrast(a.bg, surfaces) >= MIN_SURFACE_CONTRAST);
        for s in surfaces {
            assert!(contrast(a.text, *s) >= MIN_TEXT_CONTRAST, "text on {s:?}");
            let tint = blend(*s, a.bg, MAX_TINT);
            assert!(contrast(a.text, tint) >= MIN_TEXT_CONTRAST, "text on tint");
        }
        let _ = dark;
    }

    #[test]
    fn grey_767676_loses_its_hover_contrast_so_it_is_adjusted() {
        // White text on #767676 is 4.54:1, but the hover overlay drops it
        // to about 3.5:1, so the accent must move.
        let grey = Rgb(0x76, 0x76, 0x76);
        let hover = button_states(grey)[1];
        assert!(contrast(WHITE, grey) >= MIN_TEXT_CONTRAST);
        assert!(contrast(WHITE, hover) < MIN_TEXT_CONTRAST);
        let Outcome::Desktop(a) = resolve(Some(grey), None, false, &LIGHT_BG) else {
            panic!("expected a desktop accent");
        };
        assert!(a.adjusted);
        assert_ne!(a.bg, grey);
        assert_fits(a, false, &LIGHT_BG);
    }

    #[test]
    fn blue_3584e4_gets_a_darker_text_colour_for_links() {
        let blue = Rgb(0x35, 0x84, 0xe4);
        assert!(contrast(blue, WHITE) < MIN_TEXT_CONTRAST, "3.77:1 as text");
        let Outcome::Desktop(a) = resolve(Some(blue), None, false, &LIGHT_BG) else {
            panic!("expected a desktop accent");
        };
        assert!(contrast(a.text, WHITE) >= MIN_TEXT_CONTRAST, "link text");
        assert_fits(a, false, &LIGHT_BG);
        let Outcome::Desktop(d) = resolve(Some(blue), None, true, &DARK_BG) else {
            panic!("expected a desktop accent");
        };
        assert_fits(d, true, &DARK_BG);
    }

    #[test]
    fn every_used_accent_fits_on_both_variants() {
        let mut used = 0;
        for r in (0..=255).step_by(51) {
            for g in (0..=255).step_by(51) {
                for b in (0..=255).step_by(51) {
                    let c = Rgb(r as u8, g as u8, b as u8);
                    for (dark, bg) in [(false, &LIGHT_BG), (true, &DARK_BG)] {
                        if let Outcome::Desktop(a) = resolve(Some(c), None, dark, bg) {
                            assert_fits(a, dark, bg);
                            used += 1;
                        }
                    }
                }
            }
        }
        assert!(used > 100, "most colours are usable, got {used}");
    }

    #[test]
    fn readable_accents_are_kept() {
        let light_green = Rgb(0x2f, 0x6b, 0x4c);
        let dark_green = Rgb(0x7f, 0xd1, 0xa5);
        assert_eq!(
            decide(light_green, false, &LIGHT_BG),
            Decision::Keep(light_green)
        );
        assert_eq!(
            decide(dark_green, true, &DARK_BG),
            Decision::Keep(dark_green)
        );
    }

    #[test]
    fn low_contrast_accents_move_toward_readable_or_fall_back() {
        // Pale yellow on a light theme is darkened until it reaches 3:1.
        let pale = Rgb(0xf6, 0xd3, 0x2d);
        match decide(pale, false, &LIGHT_BG) {
            Decision::Adjusted(c) => {
                assert!(min_contrast(c, &LIGHT_BG) >= MIN_SURFACE_CONTRAST);
                assert!(luminance(c) < luminance(pale));
            }
            other => panic!("{other:?}"),
        }
        // Dark navy on a dark theme is lightened.
        let navy = Rgb(0x30, 0x40, 0x90);
        match decide(navy, true, &DARK_BG) {
            Decision::Adjusted(c) => {
                assert!(min_contrast(c, &DARK_BG) >= MIN_SURFACE_CONTRAST);
                assert!(luminance(c) > luminance(navy));
            }
            other => panic!("{other:?}"),
        }
        // White cannot be fixed on a light theme within the allowed shift.
        assert_eq!(decide(WHITE, false, &LIGHT_BG), Decision::Fallback);
        assert_eq!(decide(Rgb(0, 0, 0), true, &DARK_BG), Decision::Fallback);
    }

    #[test]
    fn resolve_combines_priority_guard_and_foreground() {
        let (green, orange) = (Rgb(0x2f, 0x6b, 0x4c), Rgb(0xe6, 0x61, 0x00));
        let (css, portal) = (Some(green), Some(orange));
        match resolve(css, portal, false, &LIGHT_BG) {
            Outcome::Desktop(a) => {
                assert_eq!(a.bg, green);
                assert!(!a.adjusted);
                assert!(contrast(a.fg, a.bg) >= MIN_TEXT_CONTRAST);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            resolve(None, portal, true, &DARK_BG),
            Outcome::Desktop(a) if a.fg == WHITE || a.fg == NEAR_BLACK
        ));
        assert_eq!(resolve(None, None, false, &LIGHT_BG), Outcome::NoSource);
        assert_eq!(
            resolve(Some(WHITE), None, false, &LIGHT_BG),
            Outcome::Unreadable(WHITE)
        );
        // The adjusted colour's foreground is checked against the adjusted colour.
        if let Outcome::Desktop(a) = resolve(Some(Rgb(0xf6, 0xd3, 0x2d)), None, false, &LIGHT_BG) {
            assert!(a.adjusted);
            assert!(contrast(a.fg, a.bg) >= MIN_TEXT_CONTRAST);
        } else {
            panic!("expected an adjusted accent");
        }
    }

    #[test]
    fn override_sheet_only_touches_accent_names() {
        let Outcome::Desktop(a) = resolve(Some(Rgb(0x35, 0x84, 0xe4)), None, false, &LIGHT_BG)
        else {
            panic!("expected a desktop accent");
        };
        let css = override_css(a);
        let defs = collect_defines("x", &fixture(&[("x", &css)]));
        let mut names: Vec<&str> = defs.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "accent_bg_color",
                "accent_color",
                "accent_fg_color",
                "caerus_accent",
                "caerus_accent_active",
                "caerus_accent_fg",
                "caerus_accent_hover",
                "caerus_accent_text"
            ]
        );
        assert_eq!(defs["caerus_accent"], a.bg.hex());
        assert_eq!(defs["caerus_accent_text"], a.text.hex());
        assert_eq!(defs["accent_color"], a.text.hex());
    }

    #[test]
    fn builtin_palettes_are_consistent_with_the_guard() {
        for (sheet, dark) in [
            (include_str!("themes/caerus-light.css"), false),
            (include_str!("themes/caerus-dark.css"), true),
        ] {
            let defs = collect_defines("s", &fixture(&[("s", sheet)]));
            let surfaces = palette_surfaces(sheet);
            assert_eq!(surfaces.len(), 3);
            let get = |n: &str| resolve_named(&defs, n).unwrap();
            let green = get("caerus_accent");
            assert_eq!(decide(green, dark, &surfaces), Decision::Keep(green));
            let [_, hover, active] = button_states(green);
            assert_eq!(get("caerus_accent_hover"), hover);
            assert_eq!(get("caerus_accent_active"), active);
            assert_eq!(
                get("caerus_accent_text"),
                text_colour(green, dark, &surfaces)
            );
            let fg = get("caerus_accent_fg");
            for fill in button_states(green) {
                assert!(contrast(fg, fill) >= MIN_TEXT_CONTRAST);
            }
        }
    }
}
