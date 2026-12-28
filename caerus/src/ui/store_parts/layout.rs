// SPDX-License-Identifier: GPL-3.0-or-later
//! A page as wide as its text needs, centred.
use gtk::prelude::*;

/// Content stops growing past this width, as in GNOME Software.
pub(crate) const CONTENT_WIDTH: i32 = 980;

pub(crate) fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.add_css_class("title-4");
    label
}

/// A centered column, `CONTENT_WIDTH` wide where the window allows, inside a
/// vertical scroller, so pages keep one width whatever their text. Narrower
/// windows give the column all their width; it never raises the window's
/// minimum width the way a width request would.
pub(crate) fn clamped_page(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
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
pub(crate) fn clamped(child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    frame.set_hexpand(true);
    frame.set_layout_manager(Some(clamp::ClampLayout::new(CONTENT_WIDTH)));
    frame.append(child);
    frame
}

/// Lays out a single child centered and at most `max` pixels wide, never
/// narrower than the child's minimum.
pub(super) mod clamp {
    use gtk::glib;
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
        use gtk::prelude::*;
        use gtk::subclass::prelude::*;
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

pub(crate) fn back_button(label: &str) -> gtk::Button {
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

pub(super) fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_vexpand(true);
    scroller.set_child(Some(child));
    scroller
}
