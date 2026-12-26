// SPDX-License-Identifier: GPL-3.0-or-later
//! The output of a program that may stop to ask something.
use std::io::{self, BufRead, BufReader, Read};

/// A longer line is passed on in parts.
const MAX_LINE_BYTES: usize = 64 * 1024;

pub struct Output<R>(BufReader<R>);

#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Line(String),
    /// The program waits for an answer.
    Question(String),
}

impl<R: Read> Output<R> {
    pub fn new(source: R) -> Self {
        Self(BufReader::new(source))
    }

    pub fn source(&self) -> &R {
        self.0.get_ref()
    }

    /// The next piece, or `None` at the end. Text that is not UTF-8 is
    /// replaced, so that nothing after it is lost.
    pub fn read(&mut self) -> io::Result<Option<Piece>> {
        let mut text = Vec::new();
        loop {
            let available = self.0.fill_buf()?;
            let newline = available.iter().position(|&byte| byte == b'\n');
            let length = newline.map_or(available.len(), |index| index + 1);
            let length = length.min(MAX_LINE_BYTES - text.len());
            text.extend_from_slice(&available[..length]);
            self.0.consume(length);
            let is_whole = text.ends_with(b"\n") || text.len() == MAX_LINE_BYTES;
            if is_whole || (length == 0 && !text.is_empty()) {
                return Ok(Some(Piece::Line(to_string(&text))));
            }
            if length == 0 {
                return Ok(None);
            }
            if is_question(&text) {
                return Ok(Some(Piece::Question(to_string(&text))));
            }
        }
    }
}

/// XBPS asks "...? [Y/n]", APK "... [Y/n]?". Without its question mark, the
/// rest is still to come.
fn is_question(text: &[u8]) -> bool {
    let text = text.trim_ascii_end();
    text.ends_with(b"? [Y/n]") || text.ends_with(b" [Y/n]?")
}

fn to_string(text: &[u8]) -> String {
    String::from_utf8_lossy(text).trim_end().into()
}
