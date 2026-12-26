// SPDX-License-Identifier: GPL-3.0-or-later
//! What the helper reports besides the output of the programs it runs.
//!
//! An event is a line of fields between tabs. A reader ignores the kinds it
//! does not know, so new ones need no new version; changed fields do.
use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

const PREFIX: &str = "EVENT 1\t";
const MAX_SERVICE_BYTES: usize = 64;
const MAX_FOLDER_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Command {
        verb: String,
        names: Vec<String>,
    },
    Phase(String),
    /// What is happening to a package. Only "Completed" means it is done.
    Package {
        name: String,
        version: String,
        stage: String,
    },
    Finished(bool),
    /// How much of the whole transaction is done, in percent.
    Progress(u8),
    Restart(Restart),
}

/// Something that still uses what the transaction replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restart {
    Service {
        /// `runit`, or `runit-inactive` for a folder that is not supervised.
        manager: String,
        name: String,
        folder: String,
    },
    Program {
        name: String,
        pid: u32,
    },
    /// This many processes of the user's session.
    Session(u32),
    Reboot,
    /// There may be more than was reported.
    Incomplete,
}

impl Event {
    pub fn encode(&self) -> String {
        let is_plain = |c: &char| !c.is_control();
        let fields = self.fields().into_iter();
        let fields: Vec<String> = fields
            .map(|field| field.chars().filter(is_plain).collect())
            .collect();
        format!("{PREFIX}{}", fields.join("\t"))
    }

    fn fields(&self) -> Vec<String> {
        let own = |fields: &[&str]| fields.iter().map(ToString::to_string).collect();
        match self {
            Self::Command { verb, names } => vec!["command".into(), verb.clone(), names.join(" ")],
            Self::Phase(stage) => own(&["phase", stage]),
            Self::Package {
                name,
                version,
                stage,
            } => own(&["package", name, version, stage]),
            Self::Finished(true) => own(&["finished", "ok"]),
            Self::Finished(false) => own(&["finished", "error"]),
            Self::Progress(percent) => own(&["progress", &percent.min(&100).to_string()]),
            Self::Restart(restart) => restart.fields(),
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        let fields: Vec<_> = line.strip_prefix(PREFIX)?.split('\t').collect();
        if fields.iter().any(|field| field.contains(char::is_control)) {
            return None;
        }
        Some(match fields.as_slice() {
            ["command", verb, names] => Self::Command {
                verb: (*verb).to_owned(),
                names: names.split_whitespace().map(str::to_owned).collect(),
            },
            ["phase", stage] => Self::Phase((*stage).to_owned()),
            ["package", name, version, stage] if !name.is_empty() => Self::Package {
                name: (*name).to_owned(),
                version: (*version).to_owned(),
                stage: (*stage).to_owned(),
            },
            ["finished", "ok"] => Self::Finished(true),
            ["finished", "error"] => Self::Finished(false),
            ["progress", percent] => {
                let percent = percent.parse().ok().filter(|&percent| percent <= 100);
                Self::Progress(percent?)
            }
            ["restart", restart @ ..] => Self::Restart(Restart::parse(restart)?),
            _ => return None,
        })
    }
}

impl Restart {
    fn fields(&self) -> Vec<String> {
        let own = |fields: &[&str]| fields.iter().map(ToString::to_string).collect();
        match self {
            Self::Service {
                manager,
                name,
                folder,
            } => own(&["restart", "service", manager, name, folder]),
            Self::Program { name, pid } => own(&["restart", "program", name, &pid.to_string()]),
            Self::Session(count) => own(&["restart", "session", &count.to_string()]),
            Self::Reboot => own(&["restart", "reboot"]),
            Self::Incomplete => own(&["restart", "incomplete"]),
        }
    }

    fn parse(fields: &[&str]) -> Option<Self> {
        Some(match fields {
            ["service", manager, name, folder]
                if is_service(manager) && is_service(name) && is_service_folder(folder) =>
            {
                Self::Service {
                    manager: (*manager).to_owned(),
                    name: (*name).to_owned(),
                    folder: (*folder).to_owned(),
                }
            }
            ["program", name, pid] if !name.trim().is_empty() => Self::Program {
                name: (*name).to_owned(),
                pid: pid.parse().ok()?,
            },
            ["session", count] => Self::Session(count.parse().ok()?),
            ["reboot"] => Self::Reboot,
            ["incomplete"] => Self::Incomplete,
            _ => return None,
        })
    }
}

/// The name of a service, which becomes part of a command to copy.
pub fn is_service(name: &str) -> bool {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._@+-".contains(c);
    !name.is_empty()
        && name.len() <= MAX_SERVICE_BYTES
        && !name.starts_with(['-', '.'])
        && name.chars().all(is_plain)
}

pub fn is_service_folder(folder: &str) -> bool {
    folder.starts_with('/')
        && folder.len() <= MAX_FOLDER_BYTES
        && !folder.contains(char::is_control)
        && folder.split('/').all(|part| part != "..")
}
