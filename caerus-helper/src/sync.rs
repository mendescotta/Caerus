// SPDX-License-Identifier: GPL-3.0-or-later
//! Refreshing the XBPS repositories when a new key was confirmed by the user.
use crate::Error;
use crate::client::Client;
use crate::output::Piece;
use crate::program;
use caerus_core::fingerprint;
use std::io::Write;
use std::process::{Command, Stdio};

const FAILED: Error = Error::Failed("sync failed");

/// Lets xbps-install import keys with this fingerprint and no others.
pub fn run(fingerprint: &str, client: &mut Client) -> Result<(), Error> {
    let mut command = Command::new("xbps-install");
    command.arg("-S");
    run_command(command, fingerprint, client)
}

pub fn run_command(
    mut command: Command,
    fingerprint: &str,
    client: &mut Client,
) -> Result<(), Error> {
    command.stdin(Stdio::piped());
    let (mut child, mut output) = program::start(command)?;
    let mut answers = child.stdin.take().ok_or(FAILED)?;
    let mut shown = None;
    let mut is_refused = false;
    while let Some(piece) = output.read()? {
        match piece {
            Piece::Line(line) => {
                shown = fingerprint::find(&line).or(shown);
                client.log(line);
            }
            Piece::Question(_) => {
                // Taken, so that it does not count for the next question.
                let is_expected = shown.take().as_deref() == Some(fingerprint);
                if !is_expected {
                    is_refused = true;
                    client.log(format_args!(
                        "refusing to import a key whose fingerprint is not {fingerprint}"
                    ));
                }
                let answer = if is_expected { "y\n" } else { "n\n" };
                // If it no longer listens, its exit status tells why.
                let _ = answers.write_all(answer.as_bytes());
            }
        }
    }
    drop(answers);
    let is_success = child.wait()?.success() && !is_refused;
    is_success.then_some(()).ok_or(FAILED)
}
