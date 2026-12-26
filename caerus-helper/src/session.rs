// SPDX-License-Identifier: GPL-3.0-or-later
use crate::client::Client;
use crate::restarts::{self, Scanner};
use crate::trusted::Root;
use crate::xbps_repositories::Folders;
use crate::{Error, apk_repositories, pending, program, review, sync};
use caerus_core::backend::Backend;
use caerus_core::command::{Action, Request};
use caerus_core::event::Event;
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};

/// What xbps-install returns when it has updated only itself.
const UPDATED_ITSELF: i32 = 16;

/// Answers commands until there are no more or one says `QUIT`.
pub fn serve(backend: Option<Backend>, input: impl BufRead, output: &mut dyn Write) {
    let mut client = Client::new(output);
    let name = backend.map_or("unknown", Backend::name);
    // The GUI checks this before it sends anything.
    client.send(format_args!("READY backend={name} reviewed=1 progress=1"));
    let mut scanner = Scanner::default();
    // A line that cannot be read ends the session, as the GUI's exit does.
    for line in input.lines().map_while(Result::ok) {
        if line.trim_end() == "QUIT" {
            client.send("OK");
            return;
        }
        let result = match (Request::parse(&line), backend) {
            (Err(reason), _) => Err(reason.into()),
            (_, None) => Err(Error::Failed(
                "could not identify the system's package manager; nothing was run",
            )),
            (Ok(request), Some(backend)) => handle(&request, backend, &mut scanner, &mut client),
        };
        client.answer(&result);
    }
}

fn handle(
    request: &Request,
    backend: Backend,
    scanner: &mut Scanner,
    client: &mut Client,
) -> Result<(), Error> {
    client.event(&Event::Command {
        verb: request.verb.into(),
        names: request.names(),
    });
    let action = request.action(backend)?;
    if !request.is_transaction() {
        return execute(&action, backend, client);
    }
    let environment = restarts::Environment::system();
    let before = scanner.record(&environment);
    let result = execute(&action, backend, client);
    // Also after a failure: some packages may have been replaced by then.
    for restart in scanner.compare(&environment, before).restarts() {
        client.event(&Event::Restart(restart));
    }
    result
}

fn execute(action: &Action, backend: Backend, client: &mut Client) -> Result<(), Error> {
    match action {
        Action::Run(program) => program::run(program, client),
        Action::UpgradeXbps => upgrade_xbps(client),
        Action::Review(reviewed) => review::run(backend, reviewed, client),
        Action::SyncTrusting(fingerprint) => sync::run(fingerprint, client),
        Action::Pending(command) => {
            client.log(pending::resolve(&Root::system(), backend, command)?);
            Ok(())
        }
        Action::AddXbpsRepository(url) => Folders::system().add(url),
        Action::ChangeXbpsRepository(url, change) => Folders::system().change(url, *change),
        Action::AddApkRepository(repository, key) => {
            let (repository, key) = (Some(*repository), key.clone());
            publish(
                apk_repositories::Change::add(&Root::system(), repository, key)?,
                client,
            )
        }
        Action::AddApkKey(key) => {
            let key = Some(key.clone());
            publish(
                apk_repositories::Change::add(&Root::system(), None, key)?,
                client,
            )
        }
        Action::RemoveApkRepository(repository) => publish(
            apk_repositories::Change::remove(&Root::system(), *repository)?,
            client,
        ),
    }
}

fn publish(change: apk_repositories::Change, client: &mut Client) -> Result<(), Error> {
    for warning in change.publish()? {
        client.log(format_args!("warning: {warning}"));
    }
    Ok(())
}

fn upgrade_xbps(client: &mut Client) -> Result<(), Error> {
    let mut command = Command::new("xbps-install");
    command.args(["-y", "-u"]).stdin(Stdio::null());
    let status = program::relay(command, client)?;
    match status.code() {
        Some(0) => Ok(()),
        Some(UPDATED_ITSELF) => Err(Error::Failed(
            "xbps updated itself; run Full System Upgrade again to preview the remaining updates",
        )),
        _ => Err(Error::Failed("upgrade failed")),
    }
}
