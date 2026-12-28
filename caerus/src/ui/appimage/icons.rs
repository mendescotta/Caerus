// SPDX-License-Identifier: GPL-3.0-or-later
//! The catalogue's icons, downloaded and decoded off the GTK thread.
use crate::backend::appimage_hub::cached_icon;
use crate::ui::dialog_util::run_async;
use crate::ui::store_parts::clear_icon_tile;
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Icons downloaded at the same time.
const ICON_FETCHES: usize = 4;
/// Loaded icons kept in memory; past this the cache starts over.
const ICON_CACHE: usize = 400;

/// Icon downloads: each icon fetched once however many rows show it, at
/// most `limit` at a time, in the order asked (rows are built top-down, so
/// the top results first), and none for rows that
/// are gone by the time a slot frees up. `W` is how a waiting row is held.
struct IconQueue<W> {
    limit: usize,
    running: usize,
    pending: std::collections::VecDeque<String>,
    waiting: HashMap<String, Vec<W>>,
}

impl<W> IconQueue<W> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            running: 0,
            pending: std::collections::VecDeque::new(),
            waiting: HashMap::new(),
        }
    }

    /// Adds a waiter for `key`; true when this is the first, so the icon
    /// was queued.
    fn request(&mut self, key: String, waiter: W) -> bool {
        let waiters = self.waiting.entry(key.clone()).or_default();
        waiters.push(waiter);
        if waiters.len() > 1 {
            return false;
        }
        self.pending.push_back(key);
        true
    }

    /// The next icon to fetch, if a slot is free; marks it running. `live`
    /// says whether a waiter still wants the icon.
    fn next(&mut self, live: impl Fn(&str, &W) -> bool) -> Option<String> {
        while self.running < self.limit {
            let key = self.pending.pop_front()?;
            let waiters = self.waiting.get_mut(&key)?;
            waiters.retain(|w| live(&key, w));
            if waiters.is_empty() {
                self.waiting.remove(&key);
                continue;
            }
            self.running += 1;
            return Some(key);
        }
        None
    }

    /// Ends `key`'s fetch, handing back its waiters.
    fn done(&mut self, key: &str) -> Vec<W> {
        self.running = self.running.saturating_sub(1);
        self.waiting.remove(key).unwrap_or_default()
    }
}

/// An image waiting for its icon, and the size to show that at.
type Waiter = (glib::WeakRef<gtk::Image>, i32);

struct Icons {
    queue: IconQueue<Waiter>,
    /// Icons already loaded, by feed icon path.
    textures: HashMap<String, gtk::gdk::Texture>,
    /// Icons that could not be loaded, not tried again this session.
    failed: HashSet<String>,
}

thread_local! {
    static ICONS: RefCell<Icons> = RefCell::new(Icons {
        queue: IconQueue::new(ICON_FETCHES),
        textures: HashMap::new(),
        failed: HashSet::new(),
    });
}

/// Shows the icon `key` in `image`: at once when loaded before, otherwise
/// once the queue gets to it. Cards are reused for other apps, so the image
/// is tagged with the icon it waits for (its widget name, which
/// `clear_icon_tile` resets), and a late icon only lands where it is awaited.
pub(crate) fn show(image: &gtk::Image, size: i32, key: &str) {
    let texture = ICONS.with_borrow_mut(|icons| {
        let texture = icons.textures.get(key).cloned();
        if texture.is_none() && !icons.failed.contains(key) {
            image.set_widget_name(key);
            icons
                .queue
                .request(key.to_string(), (image.downgrade(), size));
        }
        texture
    });
    match texture {
        Some(texture) => set(image, size, &texture),
        None => pump(),
    }
}

fn set(image: &gtk::Image, size: i32, texture: &gtk::gdk::Texture) {
    clear_icon_tile(image, size);
    image.set_paintable(Some(texture));
}

fn waiting(waiter: &Waiter, key: &str) -> Option<gtk::Image> {
    waiter
        .0
        .upgrade()
        .filter(|image| image.widget_name() == key)
}

/// Starts downloads while the queue has free slots.
fn pump() {
    while let Some(key) = ICONS.with_borrow_mut(|icons| {
        icons
            .queue
            .next(|key, waiter| waiting(waiter, key).is_some())
    }) {
        let icon = key.clone();
        run_async(
            move || {
                gtk::gdk::Texture::from_filename(cached_icon(&icon)?)
                    .map_err(|e| format!("could not load the icon: {e}"))
            },
            move |result| {
                let waiters = ICONS.with_borrow_mut(|icons| icons.queue.done(&key));
                if let Ok(texture) = result.and_then(|r| r) {
                    for waiter in &waiters {
                        if let Some(image) = waiting(waiter, &key) {
                            set(&image, waiter.1, &texture);
                        }
                    }
                    ICONS.with_borrow_mut(|icons| {
                        if icons.textures.len() >= ICON_CACHE {
                            icons.textures.clear();
                        }
                        icons.textures.insert(key, texture);
                    });
                } else {
                    ICONS.with_borrow_mut(|icons| icons.failed.insert(key));
                }
                pump();
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::{Rc, Weak};

    #[test]
    fn the_icon_queue_fetches_each_icon_once_and_skips_gone_rows() {
        let mut queue: IconQueue<Weak<()>> = IconQueue::new(2);
        let alive = Rc::new(());
        let gone = Rc::new(());
        assert!(queue.request("a".into(), Rc::downgrade(&alive)));
        // Already waited for: no second fetch.
        assert!(!queue.request("a".into(), Rc::downgrade(&alive)));
        assert!(queue.request("b".into(), Rc::downgrade(&gone)));
        assert!(queue.request("c".into(), Rc::downgrade(&alive)));
        drop(gone);
        let live = |_: &str, w: &Weak<()>| w.strong_count() > 0;
        assert_eq!(queue.next(live), Some("a".to_string()));
        // "b"'s only row is gone: skipped and forgotten.
        assert_eq!(queue.next(live), Some("c".to_string()));
        // Two running: no more until one finishes.
        assert!(queue.request("d".into(), Rc::downgrade(&alive)));
        assert_eq!(queue.next(live), None);
        assert_eq!(queue.done("a").len(), 2);
        assert_eq!(queue.next(live), Some("d".to_string()));
        assert!(queue.request("b".into(), Rc::downgrade(&alive)));
    }
}
