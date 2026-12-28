// SPDX-License-Identifier: GPL-3.0-or-later
//! Running `fwupdmgr` and showing its output.
use super::{Busy, Inner, Tool};
use crate::backend::firmware_cli::{self, CliEvent};
use crate::ui::dialog_util::run_async;
use gtk::prelude::*;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

const LOG_MAX_LINES: i32 = 2000;
/// Output lines kept for the failure summary.
const OUTPUT_KEEP: usize = 50;

/// Runs once when a `fwupdmgr` run ends.
type DoneHandler = Box<dyn FnOnce(&Rc<Inner>, Result<(), String>)>;

impl Inner {
    /// Starts `fwupdmgr args` and feeds its output to the log. The caller
    /// has already reserved `busy`; looking the program up is cached, and
    /// starting the process (which can block) runs on a worker.
    pub(super) fn run_cli(
        self: &Rc<Self>,
        args: &[String],
        timeout: Option<Duration>,
        busy: Busy,
        working: &str,
        on_done: DoneHandler,
    ) {
        let program = match &self.state.borrow().tool {
            Tool::Found(path) => Some(path.clone()),
            _ => None,
        };
        let Some(program) = program else {
            self.state.borrow_mut().busy = None;
            self.set_status(
                "fwupdmgr was not found. Install the fwupd package to use this.",
                true,
            );
            self.update_busy_ui();
            self.render_detail();
            self.replay_deferred_change();
            return;
        };
        self.state.borrow_mut().busy = Some(busy);
        self.set_status(working, false);
        self.update_busy_ui();
        self.render_detail();
        let args = args.to_vec();
        let weak = Rc::downgrade(self);
        run_async(
            move || firmware_cli::spawn(&program, &args, timeout),
            move |started| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                match started.and_then(|result| result) {
                    Ok(rx) => this.follow_cli(rx, on_done),
                    Err(message) => {
                        this.state.borrow_mut().busy = None;
                        this.set_status(&message, true);
                        this.update_busy_ui();
                        this.render_detail();
                        this.replay_deferred_change();
                    }
                }
            },
        );
    }

    fn follow_cli(self: &Rc<Self>, rx: mpsc::Receiver<CliEvent>, on_done: DoneHandler) {
        self.log.set_text("");
        self.state.borrow_mut().output.clear();
        self.log_expander.set_visible(true);
        self.log_expander.set_expanded(true);
        let weak = Rc::downgrade(self);
        let mut on_done = Some(on_done);
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            loop {
                let result = match rx.try_recv() {
                    Ok(CliEvent::Line(line)) => {
                        this.append_log(&line);
                        continue;
                    }
                    Ok(CliEvent::Done(result)) => result,
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err("fwupdmgr stopped unexpectedly".to_string())
                    }
                };
                if let Some(on_done) = on_done.take() {
                    on_done(&this, result);
                }
                return glib::ControlFlow::Break;
            }
        });
    }

    fn append_log(&self, line: &str) {
        {
            let mut state = self.state.borrow_mut();
            state.output.push(line.to_string());
            if state.output.len() > OUTPUT_KEEP {
                state.output.remove(0);
            }
        }
        let mut end = self.log.end_iter();
        self.log.insert(&mut end, line);
        self.log.insert(&mut end, "\n");
        let excess = self.log.line_count() - LOG_MAX_LINES;
        if excess > 0 {
            let mut start = self.log.start_iter();
            let mut cut = self
                .log
                .iter_at_line(excess)
                .unwrap_or_else(|| self.log.end_iter());
            self.log.delete(&mut start, &mut cut);
        }
    }
}
