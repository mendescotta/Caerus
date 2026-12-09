//! Versioned, tab-delimited helper events. Raw tool output always stays LOG data.
//! Package observations describe a stage; only explicit success text or a
//! successful command establishes completion.
//!
//! Compatibility: the leading `EVENT 1` names the framing, not the kind list.
//! New kinds may be added under version 1 as long as a reader that does not
//! know one just ignores it (`parse` returns `None` for unknown kinds). A
//! change to existing fields needs a new version number.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Command {
        verb: String,
        names: Vec<String>,
    },
    Phase(String),
    Package {
        name: String,
        version: String,
        stage: String,
    },
    Finished(bool),
    /// How much of the whole transaction is done, in percent (0–100), when
    /// the tool reports it.
    Progress(u8),
    /// Report-only: something needs a restart after the transaction.
    Restart(Restart),
}

/// One thing that needs a restart. Never acted on automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restart {
    /// A supervised service; `manager` is `runit` (its `sv restart` applies) or
    /// `runit-inactive` (found in a service directory runsvdir does not use).
    Service {
        manager: String,
        name: String,
        /// Absolute directory it was found in (`sv` takes `<dir>/<name>`).
        dir: String,
    },
    /// A process outside any known service (`comm`, pid).
    Program { name: String, pid: u32 },
    /// This many processes of the graphical session (uid >= 1000).
    Session(u32),
    /// The running kernel was replaced.
    Reboot,
    /// The check ran out of time or memory; the list may be incomplete.
    Incomplete,
}

/// Service names and init-system names reach the GUI as selectable shell
/// command text, so only plain characters pass.
pub fn valid_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['-', '.'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '+' | '-'))
}

/// The absolute service directory sent with a service event: no control
/// characters (so no tab or newline), no `..`, bounded. Anything else is
/// quoted by the GUI before it is shown as a command.
pub fn valid_service_dir(dir: &str) -> bool {
    dir.starts_with('/')
        && dir.len() <= 1024
        && !dir.chars().any(char::is_control)
        && !dir.split('/').any(|part| part == "..")
}

impl Event {
    pub fn encode(&self) -> String {
        let fields = match self {
            Self::Command { verb, names } => vec!["command".into(), verb.clone(), names.join(" ")],
            Self::Phase(stage) => vec!["phase".into(), stage.clone()],
            Self::Package {
                name,
                version,
                stage,
            } => vec![
                "package".into(),
                name.clone(),
                version.clone(),
                stage.clone(),
            ],
            Self::Finished(ok) => vec!["finished".into(), if *ok { "ok" } else { "error" }.into()],
            Self::Progress(percent) => vec!["progress".into(), (*percent).min(100).to_string()],
            Self::Restart(Restart::Service { manager, name, dir }) => vec![
                "restart".into(),
                "service".into(),
                manager.clone(),
                name.clone(),
                dir.clone(),
            ],
            Self::Restart(Restart::Program { name, pid }) => {
                vec![
                    "restart".into(),
                    "program".into(),
                    name.clone(),
                    pid.to_string(),
                ]
            }
            Self::Restart(Restart::Session(n)) => {
                vec!["restart".into(), "session".into(), n.to_string()]
            }
            Self::Restart(Restart::Reboot) => vec!["restart".into(), "reboot".into()],
            Self::Restart(Restart::Incomplete) => vec!["restart".into(), "incomplete".into()],
        };
        format!(
            "EVENT 1\t{}",
            fields
                .iter()
                .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\t")
        )
    }

    pub fn parse(line: &str) -> Option<Self> {
        let fields: Vec<_> = line.strip_prefix("EVENT 1\t")?.split('\t').collect();
        if fields.iter().any(|s| s.chars().any(char::is_control)) {
            return None;
        }
        Some(match fields.as_slice() {
            ["command", verb, names] => Self::Command {
                verb: (*verb).into(),
                names: names.split_whitespace().map(str::to_owned).collect(),
            },
            ["phase", stage] => Self::Phase((*stage).into()),
            ["package", name, version, stage] if !name.is_empty() => Self::Package {
                name: (*name).into(),
                version: (*version).into(),
                stage: (*stage).into(),
            },
            ["finished", "ok"] => Self::Finished(true),
            ["finished", "error"] => Self::Finished(false),
            ["progress", percent] => match percent.parse::<u8>() {
                Ok(percent) if percent <= 100 => Self::Progress(percent),
                _ => return None,
            },
            ["restart", "service", manager, name, dir]
                if valid_service_name(manager)
                    && valid_service_name(name)
                    && valid_service_dir(dir) =>
            {
                Self::Restart(Restart::Service {
                    manager: (*manager).into(),
                    name: (*name).into(),
                    dir: (*dir).into(),
                })
            }
            ["restart", "program", name, pid] if !name.trim().is_empty() => {
                Self::Restart(Restart::Program {
                    name: (*name).into(),
                    pid: pid.parse().ok()?,
                })
            }
            ["restart", "session", n] => Self::Restart(Restart::Session(n.parse().ok()?)),
            ["restart", "reboot"] => Self::Restart(Restart::Reboot),
            ["restart", "incomplete"] => Self::Restart(Restart::Incomplete),
            _ => return None,
        })
    }
}

pub fn observe(line: &str) -> Option<Event> {
    let line = line.trim();
    for (text, stage) in [
        ("Downloading packages", "Downloading"),
        ("Verifying package", "Verifying"),
        ("Checking package", "Checking"),
        ("Configuring unpacked", "Configuring"),
    ] {
        if line.contains(text) {
            return Some(Event::Phase(stage.into()));
        }
    }
    if let Some((pkgver, message)) = line.split_once(": ") {
        if !pkgver.contains(char::is_whitespace) {
            let (name, version) = pkgver.rsplit_once('-')?;
            let stage = if message.contains("installed successfully")
                || message.contains("updated successfully")
                || message.contains("removed successfully")
            {
                "Completed"
            } else if message.contains("configuring") {
                "Configuring"
            } else if message.contains("unpacking") {
                "Installing"
            } else if message.contains("removing") {
                "Removing"
            } else if message.contains("Downloading") {
                "Downloading"
            } else {
                return None;
            };
            if !name.is_empty() && version.starts_with(|c: char| c.is_ascii_digit()) {
                return Some(Event::Package {
                    name: name.into(),
                    version: version.into(),
                    stage: stage.into(),
                });
            }
        }
    }
    // APK prints '(n/total) Installing name (version)'. A stage is not success.
    if line.starts_with('(') {
        let (_, rest) = line.split_once(") ")?;
        let mut words = rest.split_whitespace();
        let stage = words.next()?;
        if [
            "Installing",
            "Upgrading",
            "Downgrading",
            "Reinstalling",
            "Purging",
        ]
        .contains(&stage)
        {
            let name = words.next()?;
            let version = words.collect::<Vec<_>>().join(" ");
            return Some(Event::Package {
                name: name.into(),
                version,
                stage: stage.into(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_and_reject_malformed_events() {
        for event in [
            Event::Command {
                verb: "INSTALL".into(),
                names: vec!["foo".into(), "bar".into()],
            },
            Event::Phase("Downloading".into()),
            Event::Package {
                name: "foo-bar".into(),
                version: "1.2_1".into(),
                stage: "Installing".into(),
            },
            Event::Finished(false),
            Event::Progress(0),
            Event::Progress(45),
            Event::Progress(100),
            Event::Restart(Restart::Service {
                manager: "runit".into(),
                name: "dbus".into(),
                dir: "/run/runit/runsvdir/current".into(),
            }),
            Event::Restart(Restart::Program {
                name: "my prog".into(),
                pid: 42,
            }),
            Event::Restart(Restart::Session(3)),
            Event::Restart(Restart::Reboot),
            Event::Restart(Restart::Incomplete),
        ] {
            assert_eq!(Event::parse(&event.encode()), Some(event));
        }
        assert!(Event::parse("LOG EVENT 1\tfinished\tok").is_none());
        assert!(Event::parse("EVENT 1\tfinished\tperhaps").is_none());
        assert!(Event::parse("EVENT 1\tprogress\t101").is_none());
        assert!(Event::parse("EVENT 1\tprogress\t-1").is_none());
        assert!(Event::parse("EVENT 1\tprogress\thalf").is_none());
        assert!(Event::parse("EVENT 1\tpackage\tfoo\t1\tbad\nvalue").is_none());
    }
    #[test]
    fn restart_events_reject_unsafe_or_malformed_fields() {
        for line in [
            "EVENT 1\trestart\tservice\trunit\tbad name\t/var/service",
            "EVENT 1\trestart\tservice\trunit\t$(reboot)\t/var/service",
            "EVENT 1\trestart\tservice\trunit\t-x\t/var/service",
            "EVENT 1\trestart\tservice\trunit\t\t/var/service",
            "EVENT 1\trestart\tservice\trunit\ta\tb\t/var/service",
            "EVENT 1\trestart\tservice\trunit\ta",
            "EVENT 1\trestart\tservice\trunit\ta\trelative/dir",
            "EVENT 1\trestart\tservice\trunit\ta\t/var/../etc",
            "EVENT 1\trestart\tservice\trunit\ta\t",
            "EVENT 1\trestart\tprogram\t\t5",
            "EVENT 1\trestart\tprogram\tfoo\tx",
            "EVENT 1\trestart\tsession\t-1",
            "EVENT 1\trestart\tsession",
            "EVENT 1\trestart\treboot\tnow",
            "EVENT 1\trestart\tother",
        ] {
            assert!(Event::parse(line).is_none(), "{line:?}");
        }
        // Control characters cannot survive encoding, so a name can never add a field.
        let line = Event::Restart(Restart::Program {
            name: "a\tb\nEVENT 1".into(),
            pid: 1,
        })
        .encode();
        assert_eq!(line.matches('\t').count(), 4);
        assert!(!line.contains('\n'));
        // Tool output stays LOG data.
        assert!(Event::parse("LOG EVENT 1\trestart\treboot").is_none());
        assert!(observe("EVENT 1\trestart\treboot").is_none());
    }
    #[test]
    fn observations_do_not_claim_premature_completion() {
        assert_eq!(
            observe("foo-bar-1.2_1: unpacking ..."),
            Some(Event::Package {
                name: "foo-bar".into(),
                version: "1.2_1".into(),
                stage: "Installing".into()
            })
        );
        assert!(
            matches!(observe("(1/3) Installing foo (1.0-r0)"), Some(Event::Package { stage, .. }) if stage == "Installing")
        );
        assert!(observe("some words: installed successfully.").is_none());
        assert!(observe("EVENT 1\tfinished\tok").is_none());
    }
}
