// SPDX-License-Identifier: GPL-3.0-or-later

pub(crate) mod compact;
#[cfg(feature = "xbps")]
pub(crate) mod review;
mod startup;

use gtk::prelude::*;

/// Runs what is ready on the main context, with a limit so a source that
/// keeps it busy fails a test instead of hanging it.
fn drain_events() {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while context.pending() {
        assert!(
            std::time::Instant::now() < deadline,
            "the main context never became idle"
        );
        context.iteration(false);
    }
}

#[cfg(feature = "xbps")]
fn button_named(widget: &gtk::Widget, name: &str) -> Option<gtk::Button> {
    if let Some(button) = widget.downcast_ref::<gtk::Button>() {
        if button.label().as_deref() == Some(name) {
            return Some(button.clone());
        }
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(button) = button_named(&current, name) {
            return Some(button);
        }
        child = current.next_sibling();
    }
    None
}

fn settle() {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(160);
    while std::time::Instant::now() < deadline {
        drain_events();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// For changes that take several frames, whose length depends on the machine.
fn settle_until(condition: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    settle();
    while !condition() && std::time::Instant::now() < deadline {
        settle();
    }
}

fn capture(window: &gtk::ApplicationWindow, name: &str) {
    let Some(directory) = std::env::var_os("CAERUS_SCREENSHOT_DIR") else {
        return;
    };
    let directory = std::path::PathBuf::from(directory);
    std::fs::create_dir_all(&directory).expect("create requested screenshot directory");
    let snapshot = gtk::Snapshot::new();
    let paintable = gtk::WidgetPaintable::new(Some(window));
    window.queue_draw();
    settle();
    paintable.snapshot(
        &snapshot,
        f64::from(window.width()),
        f64::from(window.height()),
    );
    let node = snapshot
        .to_node()
        .expect("mapped fixture window has a render node");
    window
        .renderer()
        .expect("mapped window has a renderer")
        .render_texture(&node, None)
        .save_to_png(directory.join(format!("{name}.png")))
        .expect("write fixture screenshot");
}
