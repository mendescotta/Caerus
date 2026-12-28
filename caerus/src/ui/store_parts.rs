//! The widgets every store view is made of: app cards and their grids,
//! category tiles, the app page, and moving between a store's pages.
use crate::ui::widgets::link_or_text;
use crate::ui::workflows::{run_store_escape, store_escape_action, StoreEscape};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::Cell;
use std::rc::Rc;

/// Content stops growing past this width, as in GNOME Software.
pub(super) const CONTENT_WIDTH: i32 = 980;
/// Icon sizes of an app card and of the app page.
pub(super) const CARD_ICON: i32 = 56;
pub(super) const PAGE_ICON: i32 = 128;

/// An app card, as every store view shows them;
/// its parts are found again from its root when a grid rebinds it.
pub(super) struct AppCard {
    pub(super) root: gtk::Box,
    pub(super) icon: gtk::Image,
    pub(super) name: gtk::Label,
    pub(super) developer: gtk::Label,
    pub(super) summary: gtk::Label,
    pub(super) chip: gtk::Label,
    /// Where the app comes from, one small label per source.
    pub(super) tags: gtk::Box,
}

impl AppCard {
    pub(super) fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        root.add_css_class("app-card");
        root.set_hexpand(true);
        let icon = gtk::Image::new();
        icon.set_pixel_size(CARD_ICON);
        icon.set_valign(gtk::Align::Center);
        root.append(&icon);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_valign(gtk::Align::Center);
        text.set_hexpand(true);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        // Grids fit as many cards per line as their natural width allows;
        // a long name or summary must not cost the grid a column.
        name.set_max_width_chars(22);
        name.add_css_class("heading");
        text.append(&name);
        let developer = gtk::Label::new(None);
        developer.set_xalign(0.0);
        developer.set_ellipsize(gtk::pango::EllipsizeMode::End);
        developer.set_max_width_chars(26);
        developer.add_css_class("caption");
        developer.add_css_class("dim-label");
        text.append(&developer);
        let summary = gtk::Label::new(None);
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        summary.set_lines(2);
        summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
        summary.set_max_width_chars(24);
        summary.set_margin_top(2);
        text.append(&summary);
        let chip = gtk::Label::new(Some("Installed"));
        chip.add_css_class("chip");
        chip.add_css_class("chip-ok");
        chip.set_halign(gtk::Align::Start);
        chip.set_margin_top(4);
        text.append(&chip);
        let tags = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tags.set_margin_top(4);
        tags.set_visible(false);
        text.append(&tags);
        root.append(&text);
        AppCard {
            root,
            icon,
            name,
            developer,
            summary,
            chip,
            tags,
        }
    }

    pub(super) fn find(root: &gtk::Box) -> Option<Self> {
        let icon = root.first_child().and_downcast::<gtk::Image>()?;
        let text = icon.next_sibling().and_downcast::<gtk::Box>()?;
        let name = text.first_child().and_downcast::<gtk::Label>()?;
        let developer = name.next_sibling().and_downcast::<gtk::Label>()?;
        let summary = developer.next_sibling().and_downcast::<gtk::Label>()?;
        let chip = summary.next_sibling().and_downcast::<gtk::Label>()?;
        let tags = chip.next_sibling().and_downcast::<gtk::Box>()?;
        Some(AppCard {
            root: root.clone(),
            icon,
            name,
            developer,
            summary,
            chip,
            tags,
        })
    }

    /// Text and CSS class; `None` hides the chip.
    pub(super) fn set_chip(&self, chip: Option<(&str, &str)>) {
        set_chip(&self.chip, chip);
    }

    /// Replaces the tags; without any, their row takes no space.
    pub(super) fn set_tags(&self, tags: &[&str]) {
        clear_box(&self.tags);
        for tag in tags {
            let label = gtk::Label::new(Some(tag));
            label.add_css_class("chip");
            self.tags.append(&label);
        }
        self.tags.set_visible(!tags.is_empty());
    }
}

pub(super) fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.add_css_class("title-4");
    label
}

pub(super) fn grid(columns: u32) -> gtk::FlowBox {
    let grid = gtk::FlowBox::new();
    grid.set_selection_mode(gtk::SelectionMode::None);
    grid.set_homogeneous(true);
    grid.set_min_children_per_line(1);
    grid.set_max_children_per_line(columns);
    grid.set_column_spacing(12);
    grid.set_row_spacing(12);
    grid.set_valign(gtk::Align::Start);
    grid
}

/// A centered column, `CONTENT_WIDTH` wide where the window allows, inside a
/// vertical scroller, so pages keep one width whatever their text. Narrower
/// windows give the column all their width; it never raises the window's
/// minimum width the way a width request would.
pub(super) fn clamped_page(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let clamp = gtk::Box::new(gtk::Orientation::Vertical, 0);
    clamp.add_css_class("discover-clamp");
    clamp.append(child);
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_vexpand(true);
    scroller.set_child(Some(&clamped(&clamp)));
    scroller
}

/// The centered column of `clamped_page`, without its scroller and margins.
pub(super) fn clamped(child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.set_hexpand(true);
    frame.set_layout_manager(Some(clamp::ClampLayout::new(CONTENT_WIDTH)));
    frame.append(child);
    frame
}

/// Lays out a single child centered and at most `max` pixels wide, never
/// narrower than the child's minimum.
mod clamp {
    use gtk::glib;
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    glib::wrapper! {
        pub struct ClampLayout(ObjectSubclass<imp::ClampLayout>) @extends gtk::LayoutManager;
    }

    impl ClampLayout {
        pub fn new(max: i32) -> Self {
            let layout: Self = glib::Object::new();
            layout.imp().max.set(max);
            layout
        }
    }

    mod imp {
        use super::*;
        use std::cell::Cell;

        #[derive(Default)]
        pub struct ClampLayout {
            pub max: Cell<i32>,
        }

        #[glib::object_subclass]
        impl ObjectSubclass for ClampLayout {
            const NAME: &'static str = "CaerusClampLayout";
            type Type = super::ClampLayout;
            type ParentType = gtk::LayoutManager;
        }

        impl ObjectImpl for ClampLayout {}

        impl ClampLayout {
            fn child_width(&self, child: &gtk::Widget, available: i32) -> i32 {
                let (min, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                available.min(self.max.get()).max(min)
            }
        }

        impl LayoutManagerImpl for ClampLayout {
            fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
                gtk::SizeRequestMode::HeightForWidth
            }

            fn measure(
                &self,
                widget: &gtk::Widget,
                orientation: gtk::Orientation,
                for_size: i32,
            ) -> (i32, i32, i32, i32) {
                let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                    return (0, 0, -1, -1);
                };
                if orientation == gtk::Orientation::Horizontal {
                    let (min, natural, ..) = child.measure(orientation, -1);
                    return (min, natural.min(self.max.get()).max(min), -1, -1);
                }
                let width = if for_size < 0 {
                    -1
                } else {
                    self.child_width(&child, for_size)
                };
                let (min, natural, ..) = child.measure(orientation, width);
                (min, natural, -1, -1)
            }

            fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
                let Some(child) = widget.first_child().filter(WidgetExt::should_layout) else {
                    return;
                };
                let child_width = self.child_width(&child, width);
                let x = ((width - child_width) / 2).max(0);
                child.size_allocate(&gtk::Allocation::new(x, 0, child_width, height), -1);
            }
        }
    }
}

pub(super) fn back_button(label: &str) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&gtk::Image::from_icon_name("go-previous-symbolic"));
    content.append(&gtk::Label::new(Some(label)));
    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.add_css_class("flat");
    button.set_halign(gtk::Align::Start);
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

pub(super) fn clear_flow(flow: &gtk::FlowBox) {
    while let Some(child) = flow.first_child() {
        flow.remove(&child);
    }
}

pub(super) fn symbolic_or_fallback(name: &str) -> &str {
    let present = gtk::gdk::Display::default()
        .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(name));
    if present {
        name
    } else {
        "package-x-generic-symbolic"
    }
}

/// Columns of app cards, category tiles and an app page's info tiles, by window width.
pub(super) fn set_store_columns(
    narrow: bool,
    cards: &[&gtk::FlowBox],
    categories: &gtk::FlowBox,
    tiles: &gtk::FlowBox,
) {
    let fix = |flow: &gtk::FlowBox, columns: u32| {
        flow.set_min_children_per_line(columns);
        flow.set_max_children_per_line(columns);
    };
    for flow in cards {
        fix(flow, if narrow { 1 } else { 3 });
    }
    fix(categories, if narrow { 2 } else { 3 });
    fix(tiles, if narrow { 2 } else { 4 });
}

pub(super) fn tile(icon: &str, value: &str, caption: &str) -> gtk::Box {
    let tile = gtk::Box::new(gtk::Orientation::Vertical, 4);
    tile.add_css_class("info-tile");
    let image = gtk::Image::from_icon_name(symbolic_or_fallback(icon));
    image.set_pixel_size(20);
    tile.append(&image);
    let value_label = gtk::Label::new(Some(value));
    value_label.add_css_class("heading");
    value_label.set_wrap(true);
    value_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    value_label.set_justify(gtk::Justification::Center);
    value_label.set_max_width_chars(18);
    value_label.set_selectable(true);
    tile.append(&value_label);
    let caption_label = gtk::Label::new(Some(caption));
    caption_label.add_css_class("caption");
    caption_label.add_css_class("dim-label");
    tile.append(&caption_label);
    tile
}

/// Shows `image` as a symbol in the middle of `size` pixels, for
/// an app without an icon of its own.
pub(super) fn set_icon_tile(image: &gtk::Image, size: i32, symbol: &str) {
    image.set_size_request(size, size);
    image.set_icon_name(Some(symbolic_or_fallback(symbol)));
    image.set_pixel_size(size / 2);
}

/// Makes `image` a plain icon of `size` pixels again. Grids reuse their
/// cards, so call it before showing an app's own icon.
pub(super) fn clear_icon_tile(image: &gtk::Image, size: i32) {
    image.set_size_request(-1, -1);
    image.set_pixel_size(size);
    // No longer waiting for a downloaded icon.
    image.set_widget_name("");
}

/// A line above the pages telling what a source is doing or what failed;
/// hidden while there is nothing to tell.
#[cfg(any(feature = "flatpak", feature = "appimage"))]
pub(super) struct StatusLine {
    pub(super) root: gtk::Box,
    label: gtk::Label,
    retry: gtk::Button,
}

#[cfg(any(feature = "flatpak", feature = "appimage"))]
impl StatusLine {
    pub(super) fn new(retry: impl Fn() + 'static) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        root.set_visible(false);
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_selectable(true);
        label.set_hexpand(true);
        root.append(&label);
        let button = gtk::Button::with_label("Retry");
        button.set_valign(gtk::Align::Center);
        button.connect_clicked(move |_| retry());
        root.append(&button);
        Self {
            root,
            label,
            retry: button,
        }
    }

    pub(super) fn show(&self, text: Option<String>, error: bool, retry: bool) {
        self.root.set_visible(text.is_some());
        self.label.set_text(&text.unwrap_or_default());
        if error {
            self.label.add_css_class("error");
        } else {
            self.label.remove_css_class("error");
        }
        self.retry.set_visible(retry);
    }
}

fn drop_classes(widget: &impl IsA<gtk::Widget>, prefix: &str) {
    for class in widget.css_classes() {
        if class.starts_with(prefix) {
            widget.remove_css_class(&class);
        }
    }
}

fn set_chip(label: &gtk::Label, chip: Option<(&str, &str)>) {
    drop_classes(label, "chip-");
    if let Some((text, class)) = chip {
        label.set_text(text);
        label.add_css_class(class);
    }
    label.set_visible(chip.is_some());
}

fn clear_box(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

/// A virtualized card grid over `model`; activating a card opens its item.
/// Cards are reused, so `fill` must set every part it ever changes. The grid
/// owns both closures: they must hold the view it belongs to weakly.
pub(super) fn card_grid(
    model: &impl IsA<gio::ListModel>,
    fill: impl Fn(&AppCard, &glib::Object) + 'static,
    open: impl Fn(&glib::Object) + 'static,
) -> gtk::GridView {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&AppCard::new().root));
        }
    });
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        if let (Some(obj), Some(card)) = (
            item.item(),
            item.child()
                .and_downcast::<gtk::Box>()
                .as_ref()
                .and_then(AppCard::find),
        ) {
            fill(&card, &obj);
        }
    });
    let view = gtk::GridView::new(
        Some(gtk::NoSelection::new(Some(model.clone()))),
        Some(factory),
    );
    view.set_min_columns(1);
    view.set_max_columns(3);
    view.set_single_click_activate(true);
    view.add_css_class("store-grid");
    view.connect_activate(move |view, position| {
        if let Some(obj) = view.model().and_then(|model| model.item(position)) {
            open(&obj);
        }
    });
    view
}

/// A card as a button, for the small sections of an Explore page.
pub(super) fn card_button(
    name: &str,
    fill: impl FnOnce(&AppCard),
    open: impl Fn() + 'static,
) -> gtk::Button {
    let card = AppCard::new();
    fill(&card);
    // The button is the card here; two backgrounds would add up.
    card.root.remove_css_class("app-card");
    let button = gtk::Button::new();
    button.set_child(Some(&card.root));
    button.add_css_class("app-card");
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button.connect_clicked(move |_| open());
    button
}

pub(super) fn category_tile(name: &str, symbol: &str, open: impl Fn() + 'static) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.set_halign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(symbolic_or_fallback(symbol));
    icon.set_pixel_size(24);
    content.append(&icon);
    let label = gtk::Label::new(Some(name));
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    content.append(&label);
    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.add_css_class("category-tile");
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button.connect_clicked(move |_| open());
    button
}

/// The page of one app. A source fills it in and adds its own buttons.
pub(super) struct AppPage {
    pub(super) icon: gtk::Image,
    pub(super) name: gtk::Label,
    pub(super) developer: gtk::Label,
    pub(super) chip: gtk::Label,
    pub(super) note: gtk::Label,
    pub(super) progress: gtk::ProgressBar,
    /// "Get it from": the sources of this app. Whoever fills it shows it, and
    /// only for two or more.
    pub(super) offers: gtk::Box,
    /// The chosen source's buttons.
    pub(super) actions: gtk::Box,
    pub(super) summary: gtk::Label,
    pub(super) description: gtk::Label,
    pub(super) tiles: gtk::FlowBox,
    pub(super) links: gtk::FlowBox,
    /// Goes up when the page is cleared: work that follows an app compares it
    /// to know the page still shows that app.
    pub(super) fills: Rc<Cell<u32>>,
}

impl AppPage {
    /// Appends the page's parts to `content`.
    fn new(content: &gtk::Box) -> Self {
        let hero = gtk::Box::new(gtk::Orientation::Horizontal, 24);
        let icon = gtk::Image::new();
        icon.set_valign(gtk::Align::Center);
        hero.append(&icon);
        let identity = gtk::Box::new(gtk::Orientation::Vertical, 4);
        identity.set_hexpand(true);
        identity.set_valign(gtk::Align::Center);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_wrap(true);
        name.add_css_class("title-1");
        identity.append(&name);
        let developer = gtk::Label::new(None);
        developer.set_xalign(0.0);
        developer.set_selectable(true);
        developer.add_css_class("dim-label");
        identity.append(&developer);
        let chip = gtk::Label::new(None);
        chip.add_css_class("chip");
        chip.set_halign(gtk::Align::Start);
        chip.set_margin_top(4);
        identity.append(&chip);
        let note = gtk::Label::new(None);
        note.set_xalign(0.0);
        note.set_wrap(true);
        note.add_css_class("caption");
        identity.append(&note);
        let progress = gtk::ProgressBar::new();
        identity.append(&progress);
        hero.append(&identity);
        let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
        actions.set_valign(gtk::Align::Center);
        hero.append(&actions);
        content.append(&hero);
        let offers = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.append(&offers);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let summary = gtk::Label::new(None);
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        summary.add_css_class("title-3");
        content.append(&summary);
        let description = gtk::Label::new(None);
        description.set_xalign(0.0);
        description.set_wrap(true);
        description.set_selectable(true);
        content.append(&description);
        let tiles = grid(4);
        tiles.set_margin_top(6);
        content.append(&tiles);
        let links = gtk::FlowBox::new();
        links.set_selection_mode(gtk::SelectionMode::None);
        links.set_homogeneous(false);
        links.set_halign(gtk::Align::Start);
        links.set_max_children_per_line(9);
        content.append(&links);
        let page = Self {
            icon,
            name,
            developer,
            chip,
            note,
            progress,
            offers,
            actions,
            summary,
            description,
            tiles,
            links,
            fills: Rc::default(),
        };
        page.clear();
        page
    }

    /// Back to an empty page, so nothing of the last app or source stays.
    pub(super) fn clear(&self) {
        self.fills.set(self.fills.get().wrapping_add(1));
        clear_icon_tile(&self.icon, PAGE_ICON);
        self.icon.set_icon_name(None);
        for label in [
            &self.name,
            &self.developer,
            &self.summary,
            &self.description,
        ] {
            label.set_text("");
        }
        // A source without a long text hides this one.
        self.description.set_visible(true);
        self.set_chip(None);
        self.set_note("", false);
        self.progress.set_visible(false);
        self.progress.set_fraction(0.0);
        clear_box(&self.offers);
        self.offers.set_visible(false);
        clear_box(&self.actions);
        clear_flow(&self.tiles);
        self.set_links(&[]);
    }

    /// Text and CSS class; `None` hides the chip.
    pub(super) fn set_chip(&self, chip: Option<(&str, &str)>) {
        set_chip(&self.chip, chip);
    }

    /// The line under the chip; an empty one is hidden.
    pub(super) fn set_note(&self, text: &str, error: bool) {
        self.note.set_text(text);
        self.note.set_visible(!text.is_empty());
        if error {
            self.note.add_css_class("error");
        } else {
            self.note.remove_css_class("error");
        }
    }

    /// Adds a button under the ones already there. The page owns `run`, which
    /// must hold the view weakly.
    pub(super) fn add_action(
        &self,
        label: &str,
        class: Option<&str>,
        run: impl Fn(&gtk::Button) + 'static,
    ) -> gtk::Button {
        let button = gtk::Button::with_label(label);
        if let Some(class) = class {
            button.add_css_class(class);
        }
        button.connect_clicked(run);
        self.actions.append(&button);
        button
    }

    /// Replaces the links, each a URL and its label; without any, their row
    /// is hidden.
    pub(super) fn set_links(&self, links: &[(&str, &str)]) {
        clear_flow(&self.links);
        for (url, label) in links {
            self.links.insert(&link_or_text(url, label), -1);
        }
        self.links.set_visible(!links.is_empty());
    }
}

/// A store's pages, "explore", "results", "category" and "app", and moving
/// between them.
pub(super) struct StorePages {
    pub(super) stack: gtk::Stack,
    pub(super) app: AppPage,
    pub(super) results_title: gtk::Label,
    pub(super) category_title: gtk::Label,
    pub(super) category_count: gtk::Label,
    app_scroller: gtk::ScrolledWindow,
    /// The page the app page was opened from.
    app_return: Cell<&'static str>,
    searching: Cell<bool>,
}

impl StorePages {
    /// `explore` gets the shared page width and scrolls; the grids scroll
    /// under their titles.
    pub(super) fn new(
        explore: &impl IsA<gtk::Widget>,
        results: &gtk::GridView,
        category: &gtk::GridView,
    ) -> Rc<Self> {
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        stack.add_css_class("discover");
        stack.add_named(&clamped_page(explore), Some("explore"));

        let results_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        results_page.add_css_class("discover-clamp");
        let results_title = heading("");
        results_page.append(&results_title);
        results_page.append(&scrolled(results));
        stack.add_named(&results_page, Some("results"));

        let category_page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        category_page.add_css_class("discover-clamp");
        let category_back = back_button("Explore");
        category_page.append(&category_back);
        let category_title = gtk::Label::new(None);
        category_title.set_xalign(0.0);
        category_title.add_css_class("title-1");
        category_page.append(&category_title);
        let category_count = gtk::Label::new(None);
        category_count.set_xalign(0.0);
        category_count.add_css_class("dim-label");
        category_page.append(&category_count);
        category_page.append(&scrolled(category));
        stack.add_named(&category_page, Some("category"));

        let app_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
        let app_back = back_button("Back");
        app_box.append(&app_back);
        let app = AppPage::new(&app_box);
        let app_scroller = clamped_page(&app_box);
        stack.add_named(&app_scroller, Some("app"));

        let pages = Rc::new(Self {
            stack,
            app,
            results_title,
            category_title,
            category_count,
            app_scroller,
            app_return: Cell::new("explore"),
            searching: Cell::new(false),
        });
        for button in [&category_back, &app_back] {
            let weak = Rc::downgrade(&pages);
            button.connect_clicked(move |_| {
                if let Some(pages) = weak.upgrade() {
                    pages.go_back();
                }
            });
        }
        pages
    }

    fn visible(&self) -> glib::GString {
        self.stack.visible_child_name().unwrap_or_default()
    }

    fn go_back(&self) {
        if let StoreEscape::Back(target) =
            store_escape_action(&self.visible(), self.app_return.get(), self.searching.get())
        {
            self.stack.set_visible_child_name(target);
        }
    }

    /// Shows the results, or Explore when nothing is searched for, whatever
    /// page is open. Call it when the search changes, not on a reload.
    pub(super) fn set_searching(&self, searching: bool) {
        self.searching.set(searching);
        self.stack
            .set_visible_child_name(if searching { "results" } else { "explore" });
    }

    pub(super) fn show_category(&self) {
        self.stack.set_visible_child_name("category");
    }

    /// Shows the app page from its top; Back returns to `from`.
    pub(super) fn show_app(&self, from: &'static str) {
        self.app_return.set(from);
        self.stack.set_visible_child_name("app");
        self.app_scroller.vadjustment().set_value(0.0);
    }

    /// Backs out of the app page if it is showing, as when its app is gone.
    pub(super) fn leave_app(&self) {
        if self.visible() == "app" {
            self.go_back();
        }
    }

    /// Does what Esc means here, and says whether that was anything.
    /// `reported` is the search the view was last told about.
    pub(super) fn escape(&self, search: &gtk::SearchEntry, reported: &str) -> bool {
        run_store_escape(&self.stack, search, self.app_return.get(), reported)
    }
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_vexpand(true);
    scroller.set_child(Some(child));
    scroller
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    fn page(pages: &StorePages) -> String {
        pages.stack.visible_child_name().unwrap_or_default().into()
    }

    fn strings(items: &[&str]) -> gtk::StringList {
        gtk::StringList::new(items)
    }

    fn text(obj: &glib::Object) -> String {
        obj.downcast_ref::<gtk::StringObject>()
            .map(|s| s.string().to_string())
            .unwrap_or_default()
    }

    fn empty_pages() -> Rc<StorePages> {
        let grid = || card_grid(&strings(&[]), |_, _| {}, |_| {});
        StorePages::new(
            &gtk::Box::new(gtk::Orientation::Vertical, 0),
            &grid(),
            &grid(),
        )
    }

    fn click_back(pages: &StorePages) {
        fn back(widget: &gtk::Widget) -> Option<gtk::Button> {
            if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                return Some(button.clone());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = back(&current) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }
        back(&pages.stack.visible_child().unwrap())
            .unwrap()
            .emit_clicked();
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn store_pages_return_where_they_came_from() {
        crate::ui::run_on_gtk_thread(|| {
            let pages = empty_pages();
            let search = gtk::SearchEntry::new();
            assert_eq!(page(&pages), "explore");

            pages.show_category();
            pages.show_app("category");
            assert_eq!(page(&pages), "app");
            assert!(pages.escape(&search, ""));
            assert_eq!(page(&pages), "category");
            pages.leave_app();
            assert_eq!(page(&pages), "category", "only the app page is left");
            assert!(pages.escape(&search, ""));
            assert_eq!(page(&pages), "explore");
            assert!(!pages.escape(&search, ""));

            pages.set_searching(true);
            assert_eq!(page(&pages), "results");
            let on_page = |label: &gtk::Label, name: &str| {
                label.is_ancestor(&pages.stack.child_by_name(name).unwrap())
            };
            assert!(on_page(&pages.results_title, "results"));
            assert!(on_page(&pages.category_title, "category"));
            assert!(on_page(&pages.category_count, "category"));
            pages.show_app("results");
            pages.leave_app();
            assert_eq!(page(&pages), "results");
            pages.set_searching(false);
            assert_eq!(page(&pages), "explore");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn store_back_buttons_follow_the_search() {
        crate::ui::run_on_gtk_thread(|| {
            let pages = empty_pages();
            pages.show_category();
            pages.show_app("category");
            click_back(&pages);
            assert_eq!(page(&pages), "category");
            click_back(&pages);
            assert_eq!(page(&pages), "explore");

            pages.set_searching(true);
            pages.show_category();
            click_back(&pages);
            assert_eq!(page(&pages), "results");

            let weak = Rc::downgrade(&pages);
            drop(pages);
            assert!(weak.upgrade().is_none(), "the back buttons keep the pages");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn opening_an_app_scrolls_its_page_to_the_top() {
        crate::ui::run_on_gtk_thread(|| {
            let pages = empty_pages();
            pages.app.description.set_text(&"line\n".repeat(200));
            let window = gtk::Window::new();
            window.set_default_size(600, 400);
            window.set_child(Some(&pages.stack));
            window.present();
            pages.show_app("explore");
            let adjustment = pages
                .stack
                .visible_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap()
                .vadjustment();
            wait_until("the app page's layout", || {
                adjustment.upper() > adjustment.page_size() + 100.0
            });
            adjustment.set_value(100.0);
            pages.leave_app();
            pages.show_app("explore");
            assert_eq!(adjustment.value(), 0.0);
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn clearing_the_app_page_drops_its_actions() {
        crate::ui::run_on_gtk_thread(|| {
            let pages = empty_pages();
            let app = &pages.app;
            let ran = Rc::new(Cell::new(0));
            let count = ran.clone();
            let install = app.add_action("Install", Some("suggested-action"), move |_| {
                count.set(count.get() + 1);
            });
            let details = app.add_action("Package details", Some("flat"), |_| {});
            install.emit_clicked();
            assert_eq!(ran.get(), 1);
            assert!(install.has_css_class("suggested-action"));
            assert!(!details.has_css_class("suggested-action"));

            app.name.set_text("Paint");
            app.developer.set_text("Example");
            app.summary.set_text("Draw pictures");
            app.description.set_text("Brushes and layers");
            app.description.set_visible(false);
            app.set_links(&[("https://example.org", "Website")]);
            assert!(app.links.is_visible());
            app.set_note("Failed", true);
            assert!(app.note.is_visible());
            assert!(app.note.has_css_class("error"));
            app.set_chip(Some(("Installed", "chip-ok")));
            app.progress.set_visible(true);
            app.progress.set_fraction(0.5);
            app.tiles
                .insert(&tile("text-x-generic-symbolic", "MIT", "License"), -1);
            app.offers.append(&gtk::Label::new(Some("System")));
            app.offers.set_visible(true);
            set_icon_tile(&app.icon, PAGE_ICON, "folder-symbolic");

            app.clear();
            assert!(app.actions.first_child().is_none());
            assert!(app.links.first_child().is_none());
            assert!(!app.links.is_visible());
            assert!(!app.note.is_visible());
            assert!(!app.note.has_css_class("error"));
            assert!(!app.chip.is_visible());
            assert!(!app.progress.is_visible());
            assert!(app.tiles.first_child().is_none());
            assert!(app.offers.first_child().is_none());
            assert!(!app.offers.is_visible());
            for label in [&app.name, &app.developer, &app.summary, &app.description] {
                assert_eq!(label.text(), "");
            }
            assert_eq!(app.progress.fraction(), 0.0);
            assert_eq!(app.icon.width_request(), -1);
            assert_eq!(app.icon.icon_name(), None);
            assert_eq!(app.icon.pixel_size(), PAGE_ICON);
            app.description.set_text("The next app's");
            assert!(app.description.is_visible(), "hidden by the last app");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn clearing_an_icon_tile_leaves_a_plain_image() {
        crate::ui::run_on_gtk_thread(|| {
            let image = gtk::Image::new();
            set_icon_tile(&image, 56, "folder-symbolic");
            assert_eq!(image.pixel_size(), 28);
            assert_eq!((image.width_request(), image.height_request()), (56, 56));

            clear_icon_tile(&image, 56);
            assert_eq!(image.pixel_size(), 56);
            assert_eq!((image.width_request(), image.height_request()), (-1, -1));
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn cards_replace_their_chip_and_tags() {
        crate::ui::run_on_gtk_thread(|| {
            let card = AppCard::new();
            card.set_chip(Some(("Update available", "chip-warn")));
            assert_eq!(card.chip.text(), "Update available");
            assert!(card.chip.has_css_class("chip"));
            assert!(card.chip.has_css_class("chip-warn"));
            assert!(!card.chip.has_css_class("chip-ok"));
            card.set_tags(&["System", "Flatpak"]);
            assert!(card.tags.is_visible());
            card.name.set_text("Paint");
            card.developer.set_text("Example");
            card.summary.set_text("Draw pictures");

            // As a grid finds a card it reuses.
            let found = AppCard::find(&card.root).unwrap();
            assert_eq!(found.icon, card.icon);
            assert_eq!(found.name.text(), "Paint");
            assert_eq!(found.developer.text(), "Example");
            assert_eq!(found.summary.text(), "Draw pictures");
            assert_eq!(found.chip.text(), "Update available");
            let card = found;
            card.set_tags(&["AppImage"]);
            let only = card
                .tags
                .first_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert_eq!(only.text(), "AppImage");
            assert!(only.next_sibling().is_none());
            card.set_tags(&[]);
            assert!(!card.tags.is_visible());
            card.set_chip(None);
            assert!(!card.chip.is_visible());
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn card_grid_fills_and_opens_its_items() {
        crate::ui::run_on_gtk_thread(|| {
            let model = strings(&["one", "two"]);
            let filled = Rc::new(RefCell::new(Vec::new()));
            let opened = Rc::new(RefCell::new(Vec::new()));
            let grid = card_grid(
                &model,
                {
                    let filled = filled.clone();
                    move |card, obj| {
                        card.name.set_text(&text(obj));
                        filled.borrow_mut().push(card.name.text().to_string());
                    }
                },
                {
                    let opened = opened.clone();
                    move |obj| opened.borrow_mut().push(text(obj))
                },
            );
            let window = gtk::Window::new();
            window.set_default_size(800, 400);
            window.set_child(Some(&grid));
            window.present();
            wait_until("both cards", || {
                let filled = filled.borrow();
                ["one", "two"].iter().all(|n| filled.iter().any(|f| f == n))
            });
            grid.emit_by_name::<()>("activate", &[&1u32]);
            assert_eq!(*opened.borrow(), ["two"]);
            window.destroy();
        });
    }

    fn cards_in(widget: &gtk::Widget, found: &mut Vec<AppCard>) {
        if let Some(card) = widget
            .downcast_ref::<gtk::Box>()
            .filter(|root| root.has_css_class("app-card"))
            .and_then(AppCard::find)
        {
            found.push(card);
            return;
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            cards_in(&current, found);
            child = current.next_sibling();
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_reused_card_keeps_nothing_of_its_old_item() {
        crate::ui::run_on_gtk_thread(|| {
            let model = strings(&["marked one", "marked two"]);
            let grid = card_grid(
                &model,
                |card, obj| {
                    let name = text(obj);
                    card.name.set_text(&name);
                    if name.starts_with("marked") {
                        card.set_chip(Some(("Installed", "chip-ok")));
                        card.set_tags(&["System"]);
                        set_icon_tile(&card.icon, CARD_ICON, "folder-symbolic");
                    } else {
                        card.set_chip(None);
                        card.set_tags(&[]);
                        clear_icon_tile(&card.icon, CARD_ICON);
                    }
                },
                |_| {},
            );
            let window = gtk::Window::new();
            window.set_default_size(800, 400);
            window.set_child(Some(&grid));
            window.present();
            let shown = |name: &str| {
                let mut cards = Vec::new();
                cards_in(grid.upcast_ref(), &mut cards);
                cards.into_iter().find(|card| card.name.text() == name)
            };
            wait_until("the first card", || shown("marked one").is_some());
            let old = shown("marked one").unwrap();
            assert!(old.chip.is_visible() && old.tags.is_visible());
            assert_eq!(old.icon.width_request(), CARD_ICON);

            model.splice(0, 2, &["plain one", "plain two"]);
            for name in ["plain one", "plain two"] {
                wait_until("the new cards", || shown(name).is_some());
                let card = shown(name).unwrap();
                assert!(!card.chip.is_visible());
                assert!(!card.chip.has_css_class("chip-ok"));
                assert!(!card.tags.is_visible());
                assert!(card.tags.first_child().is_none());
                assert_eq!(card.icon.width_request(), -1);
                assert_eq!(card.icon.pixel_size(), CARD_ICON);
            }
            window.destroy();
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn card_buttons_and_category_tiles_open_on_click() {
        crate::ui::run_on_gtk_thread(|| {
            let opened = Rc::new(Cell::new(0));
            let open = |by: i32| {
                let opened = opened.clone();
                move || opened.set(opened.get() + by)
            };
            let card = card_button("Paint", |card| card.name.set_text("Paint"), open(1));
            let root = card.child().and_downcast::<gtk::Box>().unwrap();
            assert_eq!(AppCard::find(&root).unwrap().name.text(), "Paint");
            assert!(card.has_css_class("app-card"));
            assert!(!root.has_css_class("app-card"), "one card background");
            card.emit_clicked();
            assert_eq!(opened.get(), 1);
            let tile = category_tile("Games", "folder-symbolic", open(10));
            tile.emit_clicked();
            assert_eq!(opened.get(), 11);
            for button in [&card, &tile] {
                assert!(gtk::test_accessible_has_property(
                    button,
                    gtk::AccessibleProperty::Label
                ));
            }
            assert!(!gtk::test_accessible_has_property(
                &gtk::Button::new(),
                gtk::AccessibleProperty::Label
            ));
        });
    }
}
