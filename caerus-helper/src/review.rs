// SPDX-License-Identifier: GPL-3.0-or-later
//! Carrying out a transaction only if it is the one that the user has reviewed.
//!
//! The package manager that asks the question is the one that goes on, so
//! nothing can change between the comparison and the transaction.
use crate::apk_guard::Guard;
use crate::client::Client;
use crate::output::{Output, Piece};
use crate::{Error, trusted};
use caerus_core::backend::Backend;
use caerus_core::command::Reviewed;
use caerus_core::{plan, summary};
use std::fs;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::Duration;

/// How long the package manager may be silent before it asks.
const QUESTION_LIMIT: Duration = Duration::from_secs(60);
const MAX_SUMMARY_BYTES: usize = 8 * 1024 * 1024;
const WORLD: &str = "/etc/apk/world";
/// A second world, which we do not compare.
const WORLD_LAYER: &str = "/lib/apk/db-uvol/world";
/// APK takes the end of its input for a yes, also if the helper crashed. This
/// turns it into a no.
const ANSWERER: &str = "if IFS= read -r answer && [ \"$answer\" = y ]; \
                        then printf 'y\\n'; else printf 'n\\n'; fi";

struct Transaction<'a> {
    backend: Backend,
    reviewed: &'a Reviewed<'a>,
    /// Only for APK.
    guard: Option<Guard>,
    /// Before the transaction, if it can change.
    world: Option<String>,
}

/// The package manager and what answers it.
struct Running {
    child: Child,
    output: Output<UnixStream>,
    answerer: Child,
    answers: Option<ChildStdin>,
}

pub fn run(backend: Backend, reviewed: &Reviewed, client: &mut Client) -> Result<(), Error> {
    let transaction = Transaction {
        backend,
        reviewed,
        world: reviewed.is_apk_removal.then(read_world).transpose()?,
        guard: match backend {
            Backend::Apk => Some(Guard::install()?),
            Backend::Xbps => None,
        },
    };
    let mut running = transaction.start()?;
    let result = transaction
        .approve(&mut running, client)
        .and_then(|()| running.follow(client));
    if result.is_err() {
        // It may have ended by itself.
        let _ = running.child.kill();
    }
    let status = running.end()?;
    result?;
    status.success().then_some(()).ok_or(Error::Exited(status))
}

impl Transaction<'_> {
    fn start(&self) -> Result<Running, Error> {
        let (output, writer) = UnixStream::pair()?;
        output.set_read_timeout(Some(QUESTION_LIMIT))?;
        let mut answerer = Command::new("/bin/sh")
            .args(["-c", ANSWERER])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let answers = answerer.stdin.take();
        let input = answerer.stdout.take().map_or(Stdio::null(), Stdio::from);
        let mut command = self.command(&[]);
        command
            .stdin(input)
            .stdout(OwnedFd::from(writer.try_clone()?))
            .stderr(OwnedFd::from(writer));
        match command.spawn() {
            Ok(child) => Ok(Running {
                child,
                output: Output::new(output),
                answerer,
                answers,
            }),
            Err(source) => {
                drop(answers);
                // It has nothing left to do but to end.
                let _ = answerer.wait();
                let program = self.reviewed.program.into();
                Err(Error::Start { program, source })
            }
        }
    }

    fn command(&self, more_options: &[&str]) -> Command {
        let mut command = Command::new(self.reviewed.program);
        if let Some(guard) = &self.guard {
            guard.prepare(&mut command);
        }
        command
            .args(more_options)
            .args(&self.reviewed.options)
            .args(&self.reviewed.packages)
            .env("LC_ALL", "C");
        command
    }

    /// Reads until the question and says yes if everything is as planned.
    fn approve(&self, running: &mut Running, client: &mut Client) -> Result<(), Error> {
        let mut summary = String::new();
        loop {
            match running.output.read()? {
                None => {
                    return Err(Error::Failed(
                        "transaction ended before confirming the reviewed changes",
                    ));
                }
                Some(Piece::Line(line)) => {
                    client.log(&line);
                    summary.push_str(&line);
                    summary.push('\n');
                }
                Some(Piece::Question(question)) if question == self.question() => break,
                Some(Piece::Question(_)) => {
                    return Err(Error::Failed("the package manager asked something else"));
                }
            }
            if summary.len() > MAX_SUMMARY_BYTES {
                return Err(Error::Failed("transaction summary is too large to verify"));
            }
        }
        self.check(&summary)?;
        if let Some(guard) = &self.guard {
            guard.approve()?;
        }
        let answers = running.answers.take();
        let mut answers = answers.ok_or(Error::Failed("cannot answer the package manager"))?;
        answers.write_all(b"y\n")?;
        // From here on it may take as long as it needs.
        Ok(running.output.source().set_read_timeout(None)?)
    }

    fn question(&self) -> &'static str {
        match self.backend {
            Backend::Xbps => "Do you want to continue? [Y/n]",
            Backend::Apk => "Do you want to continue [Y/n]?",
        }
    }

    /// Compares what is about to happen with the plan. The package manager
    /// holds its lock while it waits, so this stays true.
    fn check(&self, summary: &str) -> Result<(), Error> {
        let Reviewed { packages, plan, .. } = self.reviewed;
        if !summary::is_planned(self.backend, plan, summary) {
            return Err(Error::Failed(
                "transaction differs from the review; review the new plan",
            ));
        }
        if let Some(world) = &self.world {
            let is_kept = summary::is_world_kept(world, packages, summary);
            if !is_kept || read_world()? != *world {
                return Err(Error::Failed(
                    "APK would also change world constraints that were not reviewed",
                ));
            }
        }
        // Its question does not tell reinstalling from installing.
        if self.backend == Backend::Xbps && !self.is_dry_run_planned()? {
            return Err(Error::Failed("transaction differs from the review"));
        }
        Ok(())
    }

    fn is_dry_run_planned(&self) -> Result<bool, Error> {
        let output = self.command(&["-n"]).stdin(Stdio::null()).output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(output.status.success() && plan::is_dry_run(self.reviewed.plan, &text))
    }
}

impl Running {
    fn follow(&mut self, client: &mut Client) -> Result<(), Error> {
        while let Some(piece) = self.output.read()? {
            match piece {
                Piece::Line(line) | Piece::Question(line) => client.relay(&line),
            }
        }
        Ok(())
    }

    fn end(mut self) -> Result<std::process::ExitStatus, Error> {
        // Without an answer by now, it is a no.
        drop(self.answers.take());
        self.answerer.wait()?;
        Ok(self.child.wait()?)
    }
}

fn read_world() -> Result<String, Error> {
    if trusted::regular_file(Path::new(WORLD_LAYER))?.is_some() {
        return Err(Error::Failed("cannot verify an additional APK world layer"));
    }
    fs::read_to_string(WORLD).map_err(Error::file(WORLD))
}
