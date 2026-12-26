// SPDX-License-Identifier: GPL-3.0-or-later
use crate::Error;
use caerus_core::event::Event;
use caerus_core::observe::observe;
use std::fmt::Display;
use std::io::Write;

/// The GUI, which reads one answer per line.
pub struct Client<'a>(&'a mut dyn Write);

impl<'a> Client<'a> {
    pub fn new(output: &'a mut dyn Write) -> Self {
        Self(output)
    }

    pub fn send(&mut self, line: impl Display) {
        // If the GUI is gone, the package manager still has to finish.
        let _ = writeln!(self.0, "{line}").and_then(|()| self.0.flush());
    }

    pub fn event(&mut self, event: &Event) {
        self.send(event.encode());
    }

    pub fn log(&mut self, text: impl Display) {
        self.send(format_args!("LOG {text}"));
    }

    /// Passes on the output of a package manager and the progress in it.
    pub fn relay(&mut self, line: &str) {
        self.log(line);
        if let Some(event) = observe(line) {
            self.event(&event);
        }
    }

    /// The end of every command.
    pub fn answer(&mut self, result: &Result<(), Error>) {
        self.event(&Event::Finished(result.is_ok()));
        match result {
            Ok(()) => self.send("OK"),
            Err(error) => self.send(format_args!("ERROR {error}")),
        }
    }
}
