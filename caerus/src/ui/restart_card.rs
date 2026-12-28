// SPDX-License-Identifier: GPL-3.0-or-later
//! Report-only "restart recommended" card shown after a successful package
//! transaction. It only names what is affected and may show the command to
//! run; nothing is ever restarted from here.
use caerus_core::event::Restart;
use gtk::prelude::*;
use std::collections::BTreeSet;

/// Programs listed individually before the rest is summarized.
const MAX_SHOWN_PROGRAMS: usize = 12;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ServiceItem {
    pub name: String,
    /// Command to run by hand, when the init system is one we know.
    pub command: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Notice {
    pub services: Vec<ServiceItem>,
    /// `name (pid)`, at most [`MAX_SHOWN_PROGRAMS`].
    pub programs: Vec<String>,
    pub programs_more: usize,
    pub session: u32,
    pub reboot: bool,
    /// The helper ran out of time or memory while scanning.
    pub incomplete: bool,
}

/// `arg` as one shell word: bare if it only has plain path characters,
/// otherwise single-quoted with embedded quotes escaped.
fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// `sv` resolves a bare name through `$SVDIR`/`/var/service`, which may not be
/// the directory the service came from, so the command names its full path.
fn restart_command(dir: &str, name: &str) -> String {
    format!(
        "sv restart {}",
        shell_quote(&format!("{}/{name}", dir.trim_end_matches('/')))
    )
}

/// Groups the helper's restart events; `None` when nothing is affected.
pub(crate) fn describe(events: &[Restart]) -> Option<Notice> {
    let mut notice = Notice::default();
    let mut seen = BTreeSet::new();
    let mut programs = BTreeSet::new();
    for event in events {
        match event {
            Restart::Service {
                manager,
                name,
                folder,
            } => {
                if seen.insert((folder, name)) {
                    notice.services.push(ServiceItem {
                        name: name.clone(),
                        command: (manager == "runit").then(|| restart_command(folder, name)),
                    });
                }
            }
            Restart::Program { name, pid } => {
                programs.insert((name.clone(), *pid));
            }
            Restart::Session(n) => notice.session = notice.session.saturating_add(*n),
            Restart::Reboot => notice.reboot = true,
            Restart::Incomplete => notice.incomplete = true,
        }
    }
    notice.programs_more = programs.len().saturating_sub(MAX_SHOWN_PROGRAMS);
    notice.programs = programs
        .into_iter()
        .take(MAX_SHOWN_PROGRAMS)
        .map(|(name, pid)| format!("{name} ({pid})"))
        .collect();
    let empty = notice.services.is_empty()
        && notice.programs.is_empty()
        && notice.session == 0
        && !notice.reboot
        && !notice.incomplete;
    (!empty).then_some(notice)
}

impl Notice {
    /// The card's text lines, without the per-service commands.
    pub(crate) fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.services.is_empty() {
            let names: BTreeSet<&str> = self.services.iter().map(|s| s.name.as_str()).collect();
            let names: Vec<&str> = names.into_iter().collect();
            lines.push(format!("Services: {}", names.join(", ")));
        }
        if !self.programs.is_empty() {
            let more = if self.programs_more > 0 {
                format!(" and {} more", self.programs_more)
            } else {
                String::new()
            };
            lines.push(format!("Programs: {}{more}", self.programs.join(", ")));
        }
        if self.session > 0 {
            lines.push(format!(
                "Your session: {} running process(es) use updated libraries; log out and back in",
                self.session
            ));
        }
        if self.reboot {
            lines.push("Reboot recommended (kernel updated)".into());
        }
        if self.incomplete {
            lines.push("The restart check could not finish; this list may be incomplete".into());
        }
        lines
    }
}

/// The card widget, or `None` when nothing needs a restart.
pub(crate) fn build(events: &[Restart]) -> Option<gtk::Box> {
    let notice = describe(events)?;
    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    card.add_css_class("card");
    card.set_widget_name("restart-recommended");
    card.set_margin_top(4);
    let heading = gtk::Label::new(Some("Restart recommended"));
    heading.set_xalign(0.0);
    heading.add_css_class("heading");
    card.append(&heading);
    // Dozens of stale services add dozens of command rows: keep them in a
    // bounded scroller so the dialog's action row stays on screen.
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let label = |text: &str, focusable: bool| {
        let l = gtk::Label::new(Some(text));
        l.set_xalign(0.0);
        l.set_wrap(true);
        l.set_selectable(true);
        l.set_focusable(focusable);
        l
    };
    for line in notice.lines() {
        content.append(&label(&line, false));
        if line.starts_with("Services:") {
            for command in notice.services.iter().filter_map(|s| s.command.as_deref()) {
                // Focusable, so keyboard users can reach and copy a command.
                let row = label(command, true);
                row.set_margin_start(12);
                row.add_css_class("monospace");
                content.append(&row);
            }
        }
    }
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_child(Some(&content));
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_propagate_natural_height(true);
    scroller.set_max_content_height(220);
    card.append(&scroller);
    Some(card)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(name: &str) -> Restart {
        Restart::Service {
            manager: "runit".into(),
            name: name.into(),
            folder: "/run/runit/runsvdir/current".into(),
        }
    }

    #[test]
    fn nothing_affected_shows_nothing() {
        assert_eq!(describe(&[]), None);
        assert_eq!(describe(&[Restart::Session(0)]), None);
    }

    #[test]
    fn events_are_grouped_deduplicated_and_commands_offered_for_runit() {
        let notice = describe(&[
            svc("dbus"),
            svc("dbus"),
            Restart::Service {
                manager: "dinit".into(),
                name: "sshd".into(),
                folder: "/etc/dinit.d".into(),
            },
            Restart::Program {
                name: "Xorg".into(),
                pid: 9,
            },
            Restart::Session(2),
            Restart::Reboot,
        ])
        .unwrap();
        assert_eq!(
            notice.services,
            vec![
                ServiceItem {
                    name: "dbus".into(),
                    command: Some("sv restart /run/runit/runsvdir/current/dbus".into())
                },
                ServiceItem {
                    name: "sshd".into(),
                    command: None
                },
            ]
        );
        assert_eq!(
            notice.lines(),
            vec![
                "Services: dbus, sshd",
                "Programs: Xorg (9)",
                "Your session: 2 running process(es) use updated libraries; log out and back in",
                "Reboot recommended (kernel updated)",
            ]
        );
    }

    #[test]
    fn commands_name_the_directory_and_quote_it_safely() {
        assert_eq!(
            restart_command("/run/runit/runsvdir/current", "sshd"),
            "sv restart /run/runit/runsvdir/current/sshd"
        );
        assert_eq!(
            restart_command("/srv/it's a dir/", "a"),
            "sv restart '/srv/it'\\''s a dir/a'"
        );
        assert_eq!(
            restart_command("/x;reboot $(id)", "a"),
            "sv restart '/x;reboot $(id)/a'"
        );
        // Same name in two directories: two distinct commands.
        let other = Restart::Service {
            manager: "runit".into(),
            name: "dbus".into(),
            folder: "/var/service".into(),
        };
        let notice = describe(&[svc("dbus"), other]).unwrap();
        assert_eq!(notice.services.len(), 2);
        assert_eq!(notice.lines()[0], "Services: dbus");
    }

    #[test]
    fn inactive_runit_services_have_no_command_and_incomplete_is_noted() {
        let notice = describe(&[
            Restart::Service {
                manager: "runit-inactive".into(),
                name: "x".into(),
                folder: "/var/service".into(),
            },
            Restart::Incomplete,
        ])
        .unwrap();
        assert_eq!(notice.services[0].command, None);
        assert!(notice.lines().last().unwrap().contains("incomplete"));
        assert!(describe(&[Restart::Incomplete]).is_some());
    }

    #[test]
    fn long_program_lists_are_summarized() {
        let events: Vec<Restart> = (1..=20)
            .map(|pid| Restart::Program {
                name: "p".into(),
                pid,
            })
            .collect();
        let notice = describe(&events).unwrap();
        assert_eq!(notice.programs.len(), MAX_SHOWN_PROGRAMS);
        assert!(notice.lines()[0].ends_with("and 8 more"));
    }
}
