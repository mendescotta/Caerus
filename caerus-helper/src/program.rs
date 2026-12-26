// SPDX-License-Identifier: GPL-3.0-or-later
use crate::Error;
use crate::client::Client;
use crate::output::{Output, Piece};
use caerus_core::command::Program;
use std::io::{self, PipeReader};
use std::process::{Child, Command, ExitStatus, Stdio};

/// Runs a program to its end while the client follows its output.
pub fn run(program: &Program, client: &mut Client) -> Result<(), Error> {
    let mut command = Command::new(program.name);
    command.args(&program.arguments).stdin(Stdio::null());
    let status = relay(command, client)?;
    status
        .success()
        .then_some(())
        .ok_or(Error::Failed(program.failure))
}

pub fn relay(command: Command, client: &mut Client) -> Result<ExitStatus, Error> {
    let (mut child, mut output) = start(command)?;
    while let Some(piece) = output.read()? {
        match piece {
            Piece::Line(line) | Piece::Question(line) => client.relay(&line),
        }
    }
    Ok(child.wait()?)
}

/// Starts a program with its messages in English and all its output in one pipe.
pub fn start(mut command: Command) -> Result<(Child, Output<PipeReader>), Error> {
    let (reader, writer) = io::pipe()?;
    command.env("LC_ALL", "C");
    command.stdout(writer.try_clone()?).stderr(writer);
    let child = command.spawn().map_err(|source| Error::Start {
        program: command.get_program().to_string_lossy().into(),
        source,
    })?;
    // The command, dropped here, holds an end of the pipe.
    Ok((child, Output::new(reader)))
}
