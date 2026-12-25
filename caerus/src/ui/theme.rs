//! Appearance: the color scheme (System / Light / Dark) and the optional
//! built-in Caerus theme.
//!
//! Everything that touches `GtkSettings`, the display style providers or the
//! desktop's dark/light preference lives here. The scheme-resolution order is a
//! pure function (`resolve_system`) so it can be tested without a display.
//!
//! The built-in theme can follow the desktop accent colour (`accent.rs`).
//!
//! The approach to the built-in theme (taking the desktop GTK theme out of the
//! picture, loading libgtk's embedded base stylesheet, scoping every component
//! rule under a root class) is adapted from Shelly's `services/theme.zig`
//! (Seafoam-Labs/Shelly-ALPM, GPL-3.0).

/// Window class present on every toplevel while the built-in theme is active.
/// All built-in component rules are scoped under it.
#[cfg_attr(feature = "adwaita", allow(dead_code))]
pub const ROOT_CLASS: &str = "caerus-themed";

/// Whether this build offers the built-in theme (the libadwaita build does not).
pub const BUILTIN_THEME_SUPPORTED: bool = cfg!(not(feature = "adwaita"));

/// Lookup methods shared by every small, `ALL`-enumerable appearance choice
/// (`ColorScheme`, `BuiltinTheme`): parsing a saved key, and converting to and
/// from a dropdown's selected index. Each enum still defines its own `ALL`,
/// `key` and `label`, since those differ per choice.
macro_rules! choice_lookup_methods {
    () => {
        pub fn parse(value: &str) -> Option<Self> {
            Self::ALL.iter().copied().find(|s| s.key() == value.trim())
        }

        pub fn from_index(index: u32) -> Self {
            Self::ALL.get(index as usize).copied().unwrap_or_default()
        }

        pub fn index(self) -> u32 {
            Self::ALL.iter().position(|s| *s == self).unwrap_or(0) as u32
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ColorScheme {
    #[default]
    System,
    Light,
    Dark,
}

impl ColorScheme {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    choice_lookup_methods!();

    pub const fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BuiltinTheme {
    /// Render with whatever GTK theme the desktop has (today's look).
    #[default]
    System,
    Caerus,
}

impl BuiltinTheme {
    pub const ALL: [Self; 2] = [Self::System, Self::Caerus];

    choice_lookup_methods!();

    pub const fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Caerus => "caerus",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Caerus => "Caerus",
        }
    }
}

/// Pure scheme resolution, kept free of GTK so the order is unit-tested.
#[cfg_attr(feature = "adwaita", allow(dead_code))]
pub mod resolve {
    use super::ColorScheme;

    /// Where the "system" preference came from.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Source {
        GtkInterfaceScheme,
        Portal,
        GnomeSettings,
        PreferDarkSetting,
    }

    /// What each source reports: `Some(dark)` when it has an opinion,
    /// `None` when it is missing or has no preference.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Reports {
        pub gtk_interface_scheme: Option<bool>,
        pub portal: Option<bool>,
        pub gnome_settings: Option<bool>,
        pub prefer_dark_setting: bool,
    }

    /// `GtkInterfaceColorScheme`: 0 unsupported, 1 default, 2 dark, 3 light.
    pub fn gtk_interface_scheme(value: i32) -> Option<bool> {
        match value {
            2 => Some(true),
            3 => Some(false),
            _ => None,
        }
    }

    /// `org.freedesktop.appearance color-scheme`: 0 no preference, 1 dark, 2 light.
    pub fn portal(value: u32) -> Option<bool> {
        match value {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }

    /// `org.gnome.desktop.interface color-scheme`.
    pub fn gnome_settings(value: &str) -> Option<bool> {
        match value {
            "prefer-dark" => Some(true),
            "prefer-light" => Some(false),
            _ => None,
        }
    }

    /// First source with an opinion wins; the legacy prefer-dark setting is
    /// the last resort and always answers.
    pub fn system(reports: Reports) -> (bool, Source) {
        if let Some(dark) = reports.gtk_interface_scheme {
            return (dark, Source::GtkInterfaceScheme);
        }
        if let Some(dark) = reports.portal {
            return (dark, Source::Portal);
        }
        if let Some(dark) = reports.gnome_settings {
            return (dark, Source::GnomeSettings);
        }
        (reports.prefer_dark_setting, Source::PreferDarkSetting)
    }

    /// The variant to draw: an explicit choice beats the system preference.
    pub fn effective_dark(scheme: ColorScheme, system_dark: bool) -> bool {
        match scheme {
            ColorScheme::System => system_dark,
            ColorScheme::Light => false,
            ColorScheme::Dark => true,
        }
    }
}

#[cfg(test)]
pub use imp::smoke_test_theme_switching;
pub use imp::{apply, style_toplevel};

#[cfg(not(feature = "adwaita"))]
mod imp {
    use super::resolve::{self, Reports, Source};
    use super::{BuiltinTheme, ColorScheme, ROOT_CLASS};
    use crate::ui::accent::{self, Outcome, Rgb};
    use gio::prelude::*;
    use gtk::prelude::*;
    use std::cell::{Cell, RefCell};

    const INTERFACE_SCHEME: &str = "gtk-interface-color-scheme";
    const PREFER_DARK: &str = "gtk-application-prefer-dark-theme";
    const THEME_NAME: &str = "gtk-theme-name";
    const PROVIDER_SCHEME: &str = "prefers-color-scheme";

    const DARK_PALETTE: &str = include_str!("themes/caerus-dark.css");
    const LIGHT_PALETTE: &str = include_str!("themes/caerus-light.css");
    const COMPONENTS: &str = include_str!("themes/caerus-components.css");

    /// A base stylesheet embedded in the running libgtk. It travels with the
    /// GTK build, so it always matches the widget internals.
    #[derive(Clone, Copy)]
    struct Base {
        resource: &'static str,
        /// Separate dark sheet for GTK without configurable CSS media queries.
        dark_resource: &'static str,
        pin: &'static str,
    }

    /// GTK 4.23 renamed the embedded Adwaita base to "Default".
    const DEFAULT_BASE: &str = "/org/gtk/libgtk/theme/Default/gtk.css";
    const DEFAULT_BASE_DARK: &str = "/org/gtk/libgtk/theme/Default/gtk-dark.css";
    const ADWAITA_BASE: &str = "/org/gtk/libgtk/theme/Adwaita/gtk.css";
    const ADWAITA_BASE_DARK: &str = "/org/gtk/libgtk/theme/Adwaita/gtk-dark.css";
    /// Blank placeholder theme GTK embeds; pinning it empties GTK's own
    /// theme slot so nothing from the desktop selection loads.
    const EMPTY_THEME: &str = "/org/gtk/libgtk/theme/Empty/gtk.css";

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Forced {
        InterfaceScheme,
        PreferDark,
    }

    struct State {
        scheme: ColorScheme,
        theme: BuiltinTheme,
        dark: bool,
        forced: Option<Forced>,
        base: Option<Base>,
        base_resolved: bool,
        base_provider: Option<gtk::CssProvider>,
        base_loaded_dark: Option<bool>,
        theme_provider: Option<gtk::CssProvider>,
        theme_loaded_dark: Option<bool>,
        pinned: bool,
        watchers_started: bool,
        gnome: Option<gio::Settings>,
        portal: Option<u32>,
        portal_connection: Option<gio::DBusConnection>,
        use_accent: bool,
        css_accent: Option<Rgb>,
        portal_accent: Option<Rgb>,
        accent_provider: Option<gtk::CssProvider>,
        accent_loaded: Option<String>,
        accent_warned: Option<Rgb>,
        accent_monitor: Option<gio::FileMonitor>,
        monitor_on_dir: bool,
        css_files: Vec<String>,
        accent_sources: bool,
        /// Identifies the latest user-CSS scan; a result for an older scan,
        /// or one finishing after the sources were stopped, is dropped.
        css_scan_seq: u32,
        /// True from the start of a scan until its result lands: files it
        /// has not listed yet (a fresh `@import`) are not in `css_files`, so
        /// every change in the directory counts meanwhile.
        css_scan_pending: bool,
        /// Bumped by every portal `accent-color` notification; a `Read`
        /// reply older than the latest notification is dropped.
        portal_accent_seq: u32,
    }

    thread_local! {
        static STATE: RefCell<State> = const { RefCell::new(State {
            scheme: ColorScheme::System,
            theme: BuiltinTheme::System,
            dark: false,
            forced: None,
            base: None,
            base_resolved: false,
            base_provider: None,
            base_loaded_dark: None,
            theme_provider: None,
            theme_loaded_dark: None,
            pinned: false,
            watchers_started: false,
            gnome: None,
            portal: None,
            portal_connection: None,
            use_accent: true,
            css_accent: None,
            portal_accent: None,
            accent_provider: None,
            accent_loaded: None,
            accent_warned: None,
            accent_monitor: None,
            monitor_on_dir: false,
            css_files: Vec::new(),
            accent_sources: false,
            css_scan_seq: 0,
            css_scan_pending: false,
            portal_accent_seq: 0,
        }) };
        /// Bumped on every user-CSS change; a debounce timer acts only if no
        /// newer change arrived.
        static CSS_EVENTS: Cell<u32> = const { Cell::new(0) };
        #[cfg(test)]
        static TEST_CSS_ACCENT: Cell<Option<Option<Rgb>>> = const { Cell::new(None) };
        /// Set while this module writes GtkSettings, so the notify handlers
        /// it triggers do not re-enter.
        static APPLYING: Cell<bool> = const { Cell::new(false) };
        /// Set while a refresh asked for by a scheme notification is queued.
        static REFRESH_QUEUED: Cell<bool> = const { Cell::new(false) };
    }

    /// Apply the saved choices (first call) or a live change from settings.
    pub fn apply(scheme: ColorScheme, theme: BuiltinTheme, desktop_accent: bool) {
        let first = STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.scheme = scheme;
            st.theme = theme;
            st.use_accent = desktop_accent;
            !st.watchers_started
        });
        if first {
            start_watchers();
        }
        refresh();
    }

    /// Give a new toplevel (a dialog window) the root class when the
    /// built-in theme is active.
    pub fn style_toplevel(window: &impl IsA<gtk::Window>) {
        if STATE.with(|s| s.borrow().theme == BuiltinTheme::Caerus) {
            window.upcast_ref::<gtk::Window>().add_css_class(ROOT_CLASS);
        }
    }

    /// Parse errors from loading both variants into throw-away providers.
    #[cfg(test)]
    pub fn sheet_errors() -> Vec<String> {
        let errors = std::rc::Rc::new(RefCell::new(Vec::new()));
        for (name, dark) in [("light", false), ("dark", true)] {
            let provider = gtk::CssProvider::new();
            let sink = errors.clone();
            provider.connect_parsing_error(move |_, section, error| {
                sink.borrow_mut().push(format!("{name} {section}: {error}"));
            });
            provider.load_from_string(&theme_sheet(dark));
        }
        let result = errors.borrow().clone();
        result
    }

    #[cfg(test)]
    fn accent_active() -> bool {
        STATE.with(|s| s.borrow().accent_provider.is_some())
    }

    #[cfg(test)]
    pub fn is_dark() -> bool {
        STATE.with(|s| s.borrow().dark)
    }

    #[cfg(test)]
    pub fn raw_interface_scheme() -> Option<i32> {
        gtk::Settings::default().and_then(|s| read_interface_scheme(&s))
    }

    /// Runtime switching of theme and scheme, including the restore path.
    /// Runs inside the single display test (GTK stays on one thread).
    #[cfg(test)]
    pub fn smoke_test_theme_switching() {
        let settings = gtk::Settings::default().expect("display settings");
        assert_eq!(
            sheet_errors(),
            Vec::<String>::new(),
            "theme sheets must parse"
        );
        apply(ColorScheme::System, BuiltinTheme::System, true);
        let desktop_theme = settings.gtk_theme_name();
        let desktop_scheme = raw_interface_scheme();
        let desktop_dark = is_dark();

        let early = gtk::Window::new();
        assert!(
            !early.has_css_class(ROOT_CLASS),
            "system mode adds no class"
        );

        apply(ColorScheme::Light, BuiltinTheme::Caerus, true);
        assert!(
            early.has_css_class(ROOT_CLASS),
            "existing toplevels get the class"
        );
        assert!(!is_dark());
        let (late, _) =
            crate::ui::dialog_util::modal_window("Theme probe", None, false, (200, 100), 4);
        assert!(
            late.has_css_class(ROOT_CLASS),
            "dialogs opened later are themed"
        );
        if resource_exists(EMPTY_THEME) {
            assert_eq!(settings.gtk_theme_name().as_deref(), Some("Empty"));
        }
        if has_interface_scheme(&settings) {
            assert_eq!(read_interface_scheme(&settings), Some(3));
        }

        apply(ColorScheme::Dark, BuiltinTheme::Caerus, true);
        assert!(is_dark());
        assert!(late.has_css_class(ROOT_CLASS));
        if has_interface_scheme(&settings) {
            assert_eq!(read_interface_scheme(&settings), Some(2));
        }
        STATE.with(|state| {
            let state = state.borrow();
            if let Some(provider) = &state.base_provider {
                if provider.find_property(PROVIDER_SCHEME).is_some() {
                    let value = provider.property_value(PROVIDER_SCHEME);
                    assert_eq!(
                        glib::EnumValue::from_value(&value).map(|(_, value)| value.nick()),
                        Some("dark")
                    );
                }
            }
        });

        // A forced scheme without the built-in theme leaves the desktop theme alone.
        apply(ColorScheme::Light, BuiltinTheme::System, true);
        assert!(!early.has_css_class(ROOT_CLASS));
        assert!(!late.has_css_class(ROOT_CLASS));
        assert_eq!(
            settings.gtk_theme_name(),
            desktop_theme,
            "the theme pin is released"
        );

        apply(ColorScheme::System, BuiltinTheme::Caerus, true);
        assert_eq!(is_dark(), desktop_dark, "System follows the desktop again");
        // The accent provider exists only with the built-in theme and the
        // option on, and only while a usable desktop accent is known.
        TEST_CSS_ACCENT.set(Some(Some(Rgb(0x35, 0x84, 0xe4))));
        apply(ColorScheme::System, BuiltinTheme::System, true);
        assert!(
            STATE.with(|s| !s.borrow().accent_sources),
            "nothing is read while the built-in theme is off"
        );
        apply(ColorScheme::Light, BuiltinTheme::Caerus, true);
        assert!(accent_active(), "desktop accent applied");
        apply(ColorScheme::Light, BuiltinTheme::Caerus, false);
        assert!(!accent_active(), "option off keeps the green");
        apply(ColorScheme::Light, BuiltinTheme::Caerus, true);
        assert!(accent_active());
        apply(ColorScheme::Light, BuiltinTheme::System, true);
        assert!(!accent_active(), "no accent without the built-in theme");
        apply(ColorScheme::Light, BuiltinTheme::Caerus, false);
        assert!(
            STATE.with(|s| !s.borrow().accent_sources),
            "nothing is read while the option is off"
        );
        TEST_CSS_ACCENT.set(Some(Some(accent::WHITE)));
        apply(ColorScheme::Light, BuiltinTheme::Caerus, true);
        assert!(!accent_active(), "unreadable accent falls back");
        TEST_CSS_ACCENT.set(None);
        apply(ColorScheme::System, BuiltinTheme::Caerus, true);
        apply(ColorScheme::System, BuiltinTheme::System, true);
        assert_eq!(settings.gtk_theme_name(), desktop_theme);
        assert_eq!(
            raw_interface_scheme(),
            desktop_scheme,
            "scheme handed back to the desktop"
        );
        assert_eq!(is_dark(), desktop_dark);
        late.destroy();
        early.destroy();
        outside_change_settles(&settings);
    }

    /// Something else writes the setting while the scheme is pushed from the
    /// portal: the pin must be restored once. A regression loops inside the
    /// write below and is ended only by the test run's own timeout.
    #[cfg(test)]
    fn outside_change_settles(settings: &gtk::Settings) {
        if !has_interface_scheme(settings) {
            return;
        }
        // Portal value 2 is light. A GTK that reads the desktop scheme itself
        // answers first, and then nothing is pushed.
        let portal = STATE.with(|s| s.borrow_mut().portal.replace(2));
        refresh();
        let pushed = STATE.with(|s| s.borrow().forced.is_some());
        write_interface_scheme(settings, 2);
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while REFRESH_QUEUED.get() && std::time::Instant::now() < deadline {
            context.iteration(false);
        }
        assert!(!REFRESH_QUEUED.get(), "the queued refresh must run");
        if pushed {
            assert_eq!(
                read_interface_scheme(settings),
                Some(3),
                "the portal's light scheme is pushed again"
            );
            assert!(!is_dark());
        }
        settings.reset_property(INTERFACE_SCHEME);
        STATE.with(|s| s.borrow_mut().portal = portal);
        refresh();
    }

    fn set_root_class(on: bool) {
        for toplevel in gtk::Window::list_toplevels() {
            if on {
                toplevel.add_css_class(ROOT_CLASS);
            } else {
                toplevel.remove_css_class(ROOT_CLASS);
            }
        }
    }

    fn refresh() {
        if APPLYING.replace(true) {
            return;
        }
        let Some(display) = gtk::gdk::Display::default() else {
            APPLYING.set(false);
            return;
        };
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            apply_scheme(&mut st);
            apply_theme(&mut st, &display);
        });
        APPLYING.set(false);
    }

    // ---- color scheme ----------------------------------------------------

    fn has_interface_scheme(settings: &gtk::Settings) -> bool {
        settings.find_property(INTERFACE_SCHEME).is_some()
    }

    fn read_interface_scheme(settings: &gtk::Settings) -> Option<i32> {
        settings.find_property(INTERFACE_SCHEME)?;
        let value = settings.property_value(INTERFACE_SCHEME);
        glib::EnumValue::from_value(&value).map(|(_, enum_value)| enum_value.value())
    }

    fn write_interface_scheme(settings: &gtk::Settings, enum_value: i32) {
        let Some(pspec) = settings.find_property(INTERFACE_SCHEME) else {
            return;
        };
        let Some(value) = glib::EnumClass::with_type(pspec.value_type())
            .and_then(|class| class.to_value(enum_value))
        else {
            return;
        };
        settings.set_property_from_value(INTERFACE_SCHEME, &value);
    }

    /// Pin the dark/light variant for an explicit Light/Dark choice, or for a
    /// system preference GTK itself cannot see (portal / GSettings on GTK
    /// without a portal reader).
    fn force_dark(st: &mut State, settings: &gtk::Settings, dark: bool) {
        if has_interface_scheme(settings) {
            let want = if dark { 2 } else { 3 };
            if read_interface_scheme(settings) != Some(want) {
                write_interface_scheme(settings, want);
            }
            st.forced = Some(Forced::InterfaceScheme);
        } else {
            if settings.is_gtk_application_prefer_dark_theme() != dark {
                settings.set_gtk_application_prefer_dark_theme(dark);
            }
            st.forced = Some(Forced::PreferDark);
        }
    }

    /// Hand the property back to the settings backends. Never write a value
    /// back: a property set by the application stops following the desktop.
    fn unforce(st: &mut State, settings: &gtk::Settings) {
        match st.forced.take() {
            Some(Forced::InterfaceScheme) => settings.reset_property(INTERFACE_SCHEME),
            Some(Forced::PreferDark) => settings.reset_property(PREFER_DARK),
            None => {}
        }
    }

    fn apply_scheme(st: &mut State) {
        let Some(settings) = gtk::Settings::default() else {
            st.dark = resolve::effective_dark(st.scheme, false);
            return;
        };
        match st.scheme {
            ColorScheme::Light | ColorScheme::Dark => {
                st.dark = st.scheme == ColorScheme::Dark;
                force_dark(st, &settings, st.dark);
            }
            ColorScheme::System => {
                unforce(st, &settings);
                let reports = Reports {
                    gtk_interface_scheme: read_interface_scheme(&settings)
                        .and_then(resolve::gtk_interface_scheme),
                    portal: st.portal.and_then(resolve::portal),
                    gnome_settings: st
                        .gnome
                        .as_ref()
                        .and_then(|g| resolve::gnome_settings(g.string("color-scheme").as_str())),
                    // GTK that has the interface color scheme deprecates this
                    // flag (reading it logs a warning), so only ask without it.
                    prefer_dark_setting: !has_interface_scheme(&settings)
                        && settings.is_gtk_application_prefer_dark_theme(),
                };
                let (dark, source) = resolve::system(reports);
                st.dark = dark;
                // GTK follows its own setting and the legacy prefer-dark
                // flag; the other two need to be pushed into it.
                if matches!(source, Source::Portal | Source::GnomeSettings) {
                    force_dark(st, &settings, dark);
                }
            }
        }
    }

    fn start_watchers() {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.watchers_started = true;
            // GNOME's schema only when installed: Settings::new aborts otherwise.
            if let Some(schema) = gio::SettingsSchemaSource::default()
                .and_then(|src| src.lookup("org.gnome.desktop.interface", true))
            {
                if schema.has_key("color-scheme") {
                    let gnome = gio::Settings::new("org.gnome.desktop.interface");
                    gnome.connect_changed(Some("color-scheme"), |_, _| on_external_change());
                    st.gnome = Some(gnome);
                }
            }
        });
        if let Some(settings) = gtk::Settings::default() {
            if has_interface_scheme(&settings) {
                settings.connect_notify_local(Some(INTERFACE_SCHEME), |_, _| queue_refresh());
            } else {
                settings.connect_notify_local(Some(PREFER_DARK), |_, _| queue_refresh());
            }
            settings.connect_notify_local(Some(THEME_NAME), |_, _| on_theme_name_changed());
        }
        start_portal();
    }

    fn on_external_change() {
        if !APPLYING.get() {
            refresh();
        }
    }

    /// A scheme property changed. `refresh` may write that same property, and
    /// a write inside its own `notify` handler makes GObject restart the
    /// emission after the handler returns, when `APPLYING` is already clear:
    /// an endless loop. So refresh after the emission, but before the redraw.
    fn queue_refresh() {
        if APPLYING.get() || REFRESH_QUEUED.replace(true) {
            return;
        }
        glib::idle_add_local_full(glib::Priority::HIGH_IDLE, || {
            REFRESH_QUEUED.set(false);
            refresh();
            glib::ControlFlow::Break
        });
    }

    /// The desktop may re-apply its theme name while the built-in theme is
    /// on (e.g. an XSettings broadcast); keep the pin.
    fn on_theme_name_changed() {
        if APPLYING.get() {
            return;
        }
        if STATE.with(|s| s.borrow().theme == BuiltinTheme::Caerus) {
            refresh();
        }
    }

    fn unwrap_variant(mut value: glib::Variant) -> glib::Variant {
        while value.type_() == glib::VariantTy::VARIANT {
            let Some(inner) = value.as_variant() else {
                break;
            };
            value = inner;
        }
        value
    }

    /// Read the portal's color scheme and watch it for changes. A missing
    /// portal is not an error: the later sources in `resolve::system` answer.
    fn start_portal() {
        gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, |result| {
            if let Ok(connection) = result {
                watch_portal(connection);
            }
        });
    }

    fn watch_portal(connection: gio::DBusConnection) {
        connection.signal_subscribe(
            Some("org.freedesktop.portal.Desktop"),
            Some("org.freedesktop.portal.Settings"),
            Some("SettingChanged"),
            Some("/org/freedesktop/portal/desktop"),
            None,
            gio::DBusSignalFlags::NONE,
            |_conn, _sender, _path, _iface, _signal, params| {
                if params.n_children() != 3
                    || params.child_value(0).str() != Some("org.freedesktop.appearance")
                {
                    return;
                }
                match params.child_value(1).str() {
                    Some("color-scheme") => {
                        if let Some(value) = unwrap_variant(params.child_value(2)).get::<u32>() {
                            STATE.with(|s| s.borrow_mut().portal = Some(value));
                            on_external_change();
                        }
                    }
                    Some("accent-color") => {
                        let value = portal_accent_value(&params.child_value(2));
                        STATE.with(|s| {
                            let mut st = s.borrow_mut();
                            st.portal_accent_seq = st.portal_accent_seq.wrapping_add(1);
                            st.portal_accent = value;
                        });
                        on_external_change();
                    }
                    _ => {}
                }
            },
        );
        connection.call(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "Read",
            Some(&("org.freedesktop.appearance", "color-scheme").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
            |result| {
                let initial = result
                    .ok()
                    .and_then(|reply| reply.try_child_value(0))
                    .and_then(|value| unwrap_variant(value).get::<u32>());
                if let Some(initial) = initial {
                    // A SettingChanged signal may have delivered a newer scheme.
                    STATE.with(|s| {
                        s.borrow_mut().portal.get_or_insert(initial);
                    });
                    on_external_change();
                }
            },
        );
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.portal_connection = Some(connection);
            if st.accent_sources {
                request_portal_accent(&st);
            }
        });
    }

    /// The portal's `accent-color`: `(ddd)`, each 0..1; out of range = none.
    fn portal_accent_value(value: &glib::Variant) -> Option<Rgb> {
        let (r, g, b) = unwrap_variant(value.clone()).get::<(f64, f64, f64)>()?;
        accent::portal_accent(r, g, b)
    }

    // ---- desktop accent --------------------------------------------------

    const GTK_DIR_NAME: &str = "gtk-4.0";

    fn user_gtk_dir() -> std::path::PathBuf {
        glib::user_config_dir().join(GTK_DIR_NAME)
    }

    /// Tests substitute a scan result so they never read the real
    /// configuration; it is applied synchronously.
    #[cfg(test)]
    fn test_css_scan() -> Option<accent::CssScan> {
        TEST_CSS_ACCENT.get().map(|accent| accent::CssScan {
            accent,
            files: Vec::new(),
        })
    }

    /// Reads the user's GTK 4 CSS on a worker (the directory may be on a slow
    /// mount) and applies the result on the GTK thread, unless a newer scan
    /// or `stop_accent_sources` has superseded it.
    fn start_css_scan(st: &mut State) {
        st.css_scan_seq = st.css_scan_seq.wrapping_add(1);
        let seq = st.css_scan_seq;
        #[cfg(test)]
        if let Some(scan) = test_css_scan() {
            st.css_accent = scan.accent;
            st.css_files = scan.files;
            return;
        }
        st.css_scan_pending = true;
        crate::ui::dialog_util::run_async(
            || accent::scan_user_css(&user_gtk_dir()),
            move |result| {
                let applied = STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    if st.css_scan_seq != seq {
                        return false;
                    }
                    st.css_scan_pending = false;
                    let Ok(scan) = result else { return false };
                    if !st.accent_sources {
                        return false;
                    }
                    st.css_accent = scan.accent;
                    st.css_files = scan.files;
                    true
                });
                if applied {
                    on_external_change();
                }
            },
        );
    }

    /// Start everything the desktop accent needs: watch the user CSS, read
    /// it, and ask the portal. Runs only while the built-in theme and the
    /// option are both on, so nothing is read or asked otherwise.
    fn start_accent_sources(st: &mut State) {
        st.accent_sources = true;
        // Until the first scan reports, any change to the usual files counts.
        st.css_files = accent::DEFAULT_FILES
            .iter()
            .map(|f| (*f).to_owned())
            .collect();
        // Watch first, then read: an edit between the two still raises an
        // event, so the snapshot cannot stay stale.
        arm_monitor(st);
        start_css_scan(st);
        request_portal_accent(st);
    }

    fn stop_accent_sources(st: &mut State) {
        st.accent_sources = false;
        st.css_scan_seq = st.css_scan_seq.wrapping_add(1);
        st.css_scan_pending = false;
        // Reads still in flight belong to the session that just ended.
        st.portal_accent_seq = st.portal_accent_seq.wrapping_add(1);
        st.accent_monitor = None;
        st.css_accent = None;
        st.css_files.clear();
        st.portal_accent = None;
    }

    /// Ask the portal for `accent-color` without blocking: a portal that
    /// answers the scheme but stalls here must not hold up the window.
    fn request_portal_accent(st: &State) {
        let Some(connection) = st.portal_connection.as_ref() else {
            return;
        };
        let seq = st.portal_accent_seq;
        connection.call(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "Read",
            Some(&("org.freedesktop.appearance", "accent-color").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
            move |reply| {
                let value = reply
                    .ok()
                    .and_then(|r| r.try_child_value(0))
                    .and_then(|value| portal_accent_value(&value));
                let wanted = STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    // A notification that arrived while this call was
                    // pending is newer than this reply: keep it.
                    if st.accent_sources && st.portal_accent_seq == seq {
                        st.portal_accent = value;
                    }
                    st.accent_sources
                });
                if wanted {
                    on_external_change();
                }
            },
        );
    }

    /// Watch `~/.config/gtk-4.0` (catches editors that replace a file) or,
    /// while it does not exist yet, `~/.config` for its creation.
    fn arm_monitor(st: &mut State) {
        let exists = user_gtk_dir().is_dir();
        if st.accent_monitor.is_some() && st.monitor_on_dir == exists {
            return;
        }
        let watched = if exists {
            user_gtk_dir()
        } else {
            glib::user_config_dir()
        };
        let monitor = gio::File::for_path(watched)
            .monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            .ok();
        if let Some(monitor) = &monitor {
            monitor.connect_changed(|_, file, other, _| {
                let name = |f: Option<&gio::File>| {
                    f.and_then(FileExt::basename)
                        .and_then(|n| n.to_str().map(str::to_owned))
                };
                let relevant = STATE.with(|s| match s.try_borrow() {
                    Ok(st) => {
                        st.css_scan_pending
                            || [name(Some(file)), name(other)]
                                .iter()
                                .flatten()
                                .any(|n| accent::change_is_relevant(n, &st.css_files, GTK_DIR_NAME))
                    }
                    Err(_) => true,
                });
                if relevant {
                    schedule_css_reload();
                }
            });
        }
        st.accent_monitor = monitor;
        st.monitor_on_dir = exists;
    }

    fn schedule_css_reload() {
        let ticket = CSS_EVENTS.get().wrapping_add(1);
        CSS_EVENTS.set(ticket);
        glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
            if CSS_EVENTS.get() != ticket || !STATE.with(|s| s.borrow().accent_sources) {
                return;
            }
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                if st.accent_sources {
                    // Re-arm (it may move to the new directory) before the
                    // read, so an edit in between is not lost.
                    arm_monitor(&mut st);
                    start_css_scan(&mut st);
                }
            });
            on_external_change();
        });
    }

    /// Install, update or remove the accent override sheet. Only
    /// accent-related colours are overridden, above the theme sheet.
    fn apply_accent(st: &mut State, display: &gtk::gdk::Display) {
        let wanted = st.theme == BuiltinTheme::Caerus && st.use_accent;
        if wanted && !st.accent_sources {
            start_accent_sources(st);
        } else if !wanted && st.accent_sources {
            stop_accent_sources(st);
        }
        let outcome = if wanted {
            let palette = if st.dark { DARK_PALETTE } else { LIGHT_PALETTE };
            accent::resolve(
                st.css_accent,
                st.portal_accent,
                st.dark,
                &accent::palette_surfaces(palette),
            )
        } else {
            Outcome::NoSource
        };
        // Warn once per unreadable colour, not on every refresh.
        let unreadable = match outcome {
            Outcome::Unreadable(c) => Some(c),
            _ => None,
        };
        if unreadable.is_some() && unreadable != st.accent_warned {
            // Not eprintln!: it panics if stderr rejects the write, and this
            // runs inside a GTK signal handler.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "caerus: desktop accent {} is not readable on the {} theme; keeping the \
                 built-in green",
                unreadable.map(Rgb::hex).unwrap_or_default(),
                if st.dark { "dark" } else { "light" }
            );
        }
        st.accent_warned = unreadable;
        let Outcome::Desktop(chosen) = outcome else {
            if let Some(provider) = st.accent_provider.take() {
                gtk::style_context_remove_provider_for_display(display, &provider);
            }
            st.accent_loaded = None;
            return;
        };
        let sheet = accent::override_css(chosen);
        if st.accent_loaded.as_deref() == Some(sheet.as_str()) && st.accent_provider.is_some() {
            return;
        }
        let provider = st.accent_provider.get_or_insert_with(|| {
            let provider = gtk::CssProvider::new();
            // Just above the theme sheet (USER + 1).
            gtk::style_context_add_provider_for_display(
                display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
            );
            provider
        });
        provider.load_from_string(&sheet);
        st.accent_loaded = Some(sheet);
    }

    // ---- built-in theme --------------------------------------------------

    fn resource_exists(path: &str) -> bool {
        gio::resources_get_info(path, gio::ResourceLookupFlags::NONE).is_ok()
    }

    /// Probe which base stylesheet this libgtk embeds. GTK's resource set is
    /// fixed for the session, so this runs once.
    fn resolve_base(st: &mut State) {
        if st.base_resolved {
            return;
        }
        st.base_resolved = true;
        let pin_for = |fallback: &'static str| {
            if resource_exists(EMPTY_THEME) {
                "Empty"
            } else {
                fallback
            }
        };
        st.base = if resource_exists(DEFAULT_BASE) {
            Some(Base {
                resource: DEFAULT_BASE,
                dark_resource: DEFAULT_BASE_DARK,
                pin: pin_for("Default"),
            })
        } else if resource_exists(ADWAITA_BASE) {
            Some(Base {
                resource: ADWAITA_BASE,
                dark_resource: ADWAITA_BASE_DARK,
                pin: pin_for("Adwaita"),
            })
        } else {
            None
        };
        if st.base.is_none() {
            eprintln!(
                "caerus: no embedded base theme found in this GTK; the Caerus theme is \
                 layered over the desktop theme instead of replacing it"
            );
        }
    }

    fn provider_scheme(provider: &gtk::CssProvider, dark: bool) -> Option<glib::Value> {
        let property = provider.find_property(PROVIDER_SCHEME)?;
        glib::EnumClass::with_type(property.value_type())?.to_value_by_nick(if dark {
            "dark"
        } else {
            "light"
        })
    }

    fn theme_sheet(dark: bool) -> String {
        let palette = if dark { DARK_PALETTE } else { LIGHT_PALETTE };
        format!("{palette}\n{COMPONENTS}")
    }

    fn apply_theme(st: &mut State, display: &gtk::gdk::Display) {
        let Some(settings) = gtk::Settings::default() else {
            return;
        };
        if st.theme == BuiltinTheme::Caerus {
            resolve_base(st);
            let dark = st.dark;
            if let Some(base) = st.base {
                if settings.gtk_theme_name().as_deref() != Some(base.pin) {
                    settings.set_gtk_theme_name(Some(base.pin));
                }
                st.pinned = true;
                let (provider, fresh) = match st.base_provider.clone() {
                    Some(p) => (p, false),
                    None => (gtk::CssProvider::new(), true),
                };
                if st.base_loaded_dark != Some(dark) {
                    if let Some(scheme) = provider_scheme(&provider, dark) {
                        provider.set_property_from_value(PROVIDER_SCHEME, &scheme);
                        if fresh {
                            provider.load_from_resource(base.resource);
                        }
                    } else {
                        let path = if dark && resource_exists(base.dark_resource) {
                            base.dark_resource
                        } else {
                            base.resource
                        };
                        provider.load_from_resource(path);
                    }
                    st.base_loaded_dark = Some(dark);
                }
                if fresh {
                    gtk::style_context_add_provider_for_display(
                        display,
                        &provider,
                        gtk::STYLE_PROVIDER_PRIORITY_THEME,
                    );
                    st.base_provider = Some(provider);
                }
            }
            let (provider, fresh) = match st.theme_provider.clone() {
                Some(p) => (p, false),
                None => (gtk::CssProvider::new(), true),
            };
            if st.theme_loaded_dark != Some(dark) {
                provider.load_from_string(&theme_sheet(dark));
                st.theme_loaded_dark = Some(dark);
            }
            if fresh {
                // Above USER so ~/.config/gtk-4.0/gtk.css cannot repaint it.
                gtk::style_context_add_provider_for_display(
                    display,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
                );
                st.theme_provider = Some(provider);
            }
            set_root_class(true);
            apply_accent(st, display);
        } else {
            apply_accent(st, display);
            if let Some(provider) = st.theme_provider.take() {
                gtk::style_context_remove_provider_for_display(display, &provider);
            }
            if let Some(provider) = st.base_provider.take() {
                gtk::style_context_remove_provider_for_display(display, &provider);
            }
            st.theme_loaded_dark = None;
            st.base_loaded_dark = None;
            if st.pinned {
                st.pinned = false;
                // Reset, do not write the old name back, so the desktop's
                // theme (and later changes to it) apply again.
                settings.reset_property(THEME_NAME);
            }
            set_root_class(false);
        }
    }
}

#[cfg(feature = "adwaita")]
mod imp {
    use super::{BuiltinTheme, ColorScheme};
    use gtk::prelude::*;

    /// The libadwaita build only maps the color scheme onto `AdwStyleManager`;
    /// the built-in theme is not offered here.
    pub fn apply(scheme: ColorScheme, _theme: BuiltinTheme, _desktop_accent: bool) {
        adw::StyleManager::default().set_color_scheme(match scheme {
            // `Default` behaves like the `PreferLight` set at startup.
            ColorScheme::System => adw::ColorScheme::Default,
            ColorScheme::Light => adw::ColorScheme::ForceLight,
            ColorScheme::Dark => adw::ColorScheme::ForceDark,
        });
    }

    pub fn style_toplevel(_window: &impl IsA<gtk::Window>) {}

    /// The scheme maps onto the style manager; the theme choice is ignored.
    #[cfg(test)]
    pub fn smoke_test_theme_switching() {
        let manager = adw::StyleManager::default();
        apply(ColorScheme::Dark, BuiltinTheme::Caerus, true);
        assert!(manager.is_dark());
        apply(ColorScheme::Light, BuiltinTheme::Caerus, true);
        assert!(!manager.is_dark());
        apply(ColorScheme::System, BuiltinTheme::System, true);
        assert_eq!(manager.color_scheme(), adw::ColorScheme::Default);
    }
}

#[cfg(test)]
mod tests {
    use super::resolve::*;
    use super::*;

    #[test]
    fn scheme_and_theme_settings_parse_and_round_trip() {
        for scheme in ColorScheme::ALL {
            assert_eq!(ColorScheme::parse(scheme.key()), Some(scheme));
            assert_eq!(ColorScheme::from_index(scheme.index()), scheme);
        }
        for theme in BuiltinTheme::ALL {
            assert_eq!(BuiltinTheme::parse(theme.key()), Some(theme));
            assert_eq!(BuiltinTheme::from_index(theme.index()), theme);
        }
        assert_eq!(ColorScheme::parse(" dark "), Some(ColorScheme::Dark));
        assert_eq!(ColorScheme::parse("Dark"), None);
        assert_eq!(ColorScheme::parse("1"), None);
        assert_eq!(BuiltinTheme::parse("shelly"), None);
        assert_eq!(ColorScheme::from_index(99), ColorScheme::System);
        assert_eq!(BuiltinTheme::from_index(99), BuiltinTheme::System);
    }

    #[test]
    fn source_values_map_to_dark_light_or_no_opinion() {
        assert_eq!(gtk_interface_scheme(0), None);
        assert_eq!(gtk_interface_scheme(1), None);
        assert_eq!(gtk_interface_scheme(2), Some(true));
        assert_eq!(gtk_interface_scheme(3), Some(false));
        assert_eq!(portal(0), None);
        assert_eq!(portal(1), Some(true));
        assert_eq!(portal(2), Some(false));
        assert_eq!(portal(7), None);
        assert_eq!(gnome_settings("prefer-dark"), Some(true));
        assert_eq!(gnome_settings("prefer-light"), Some(false));
        assert_eq!(gnome_settings("default"), None);
    }

    #[test]
    fn first_source_with_an_opinion_wins() {
        let all = Reports {
            gtk_interface_scheme: Some(false),
            portal: Some(true),
            gnome_settings: Some(true),
            prefer_dark_setting: true,
        };
        assert_eq!(system(all), (false, Source::GtkInterfaceScheme));
        let no_gtk = Reports {
            gtk_interface_scheme: None,
            ..all
        };
        assert_eq!(system(no_gtk), (true, Source::Portal));
        let portal_light = Reports {
            portal: Some(false),
            ..no_gtk
        };
        assert_eq!(system(portal_light), (false, Source::Portal));
        let no_portal = Reports {
            portal: None,
            gnome_settings: Some(false),
            ..no_gtk
        };
        assert_eq!(system(no_portal), (false, Source::GnomeSettings));
    }

    #[test]
    fn legacy_prefer_dark_is_the_last_resort() {
        let dark = Reports {
            prefer_dark_setting: true,
            ..Reports::default()
        };
        assert_eq!(system(dark), (true, Source::PreferDarkSetting));
        assert_eq!(
            system(Reports::default()),
            (false, Source::PreferDarkSetting)
        );
    }

    #[test]
    fn explicit_scheme_overrides_the_system_preference() {
        for system_dark in [false, true] {
            assert!(!effective_dark(ColorScheme::Light, system_dark));
            assert!(effective_dark(ColorScheme::Dark, system_dark));
            assert_eq!(
                effective_dark(ColorScheme::System, system_dark),
                system_dark
            );
        }
    }
}
