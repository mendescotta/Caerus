// SPDX-License-Identifier: GPL-3.0-or-later
//! The raw output, behind a toggle.
use crate::backend::history::MAX_TRANSACTION_LOG;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// Output past the log cap keeps its newest `TAIL_LINES` lines (cut to
/// `TAIL_LINE_CHARS`), which fit in the `TAIL_RESERVE` bytes set aside.
const TAIL_LINES: usize = 32;

const TAIL_LINE_CHARS: usize = 400;

const TAIL_RESERVE: usize = TAIL_LINES * (TAIL_LINE_CHARS + 1) + 64;

pub(super) struct LogView {
    pub(super) scroll: gtk::ScrolledWindow,
    pub(super) toggle: gtk::ToggleButton,
    pub(super) copy: gtk::Button,
    text: gtk::TextView,
    kept: Rc<RefCell<String>>,
    /// Once `kept` is full, the newest lines are still kept (see TAIL_*).
    tail: RefCell<VecDeque<String>>,
    omitted: Cell<usize>,
}

impl LogView {
    pub(super) fn new() -> Self {
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_widget_name("transaction-log");
        scroll.set_min_content_height(180);
        scroll.set_vexpand(true);
        scroll.set_visible(false);
        let text = gtk::TextView::new();
        text.set_editable(false);
        text.set_cursor_visible(false);
        // Never focus the read-only console: ibus can dereference an unrooted native surface.
        text.set_focusable(false);
        text.set_monospace(true);
        text.set_wrap_mode(gtk::WrapMode::WordChar);
        scroll.set_child(Some(&text));

        let toggle = gtk::ToggleButton::with_label("Show output");
        toggle.set_halign(gtk::Align::Start);
        toggle.set_hexpand(true);
        let shown = scroll.clone();
        toggle.connect_toggled(move |button| {
            shown.set_visible(button.is_active());
            button.set_label(if button.is_active() {
                "Hide output"
            } else {
                "Show output"
            });
        });
        let kept = Rc::new(RefCell::new(String::new()));
        let copy = gtk::Button::with_label("Copy log");
        let copied = kept.clone();
        copy.connect_clicked(move |b| b.clipboard().set_text(&copied.borrow()));
        Self {
            scroll,
            toggle,
            copy,
            text,
            kept,
            tail: RefCell::default(),
            omitted: Cell::new(0),
        }
    }

    pub(super) fn push(&self, line: &str) {
        // Leave room for the tail kept below, so a failure reported last
        // is never the part that was dropped.
        if self.kept.borrow().len() + line.len() < MAX_TRANSACTION_LOG - TAIL_RESERVE {
            self.append(&format!("{line}\n"));
        } else {
            let mut tail = self.tail.borrow_mut();
            if tail.len() == TAIL_LINES {
                tail.pop_front();
            }
            tail.push_back(line.chars().take(TAIL_LINE_CHARS).collect());
            self.omitted.set(self.omitted.get() + 1);
        }
    }

    /// Adds the newest of the lines that did not fit and returns everything.
    pub(super) fn finish(&self) -> String {
        if self.omitted.get() > 0 {
            let mut shown = format!("[... {} lines omitted ...]\n", self.omitted.get());
            for line in self.tail.borrow().iter() {
                shown.push_str(line);
                shown.push('\n');
            }
            self.append(&shown);
        }
        self.kept.borrow().clone()
    }

    fn append(&self, text: &str) {
        self.kept.borrow_mut().push_str(text);
        let buffer = self.text.buffer();
        buffer.insert(&mut buffer.end_iter(), text);
    }
}
