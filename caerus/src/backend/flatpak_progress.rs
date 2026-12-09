//! Parses Flatpak's own `install`/`update`/`uninstall -v` output into the
//! shared `Event` vocabulary (`backend::progress::Event`), so apply_dialog.rs
//! decodes it with the exact same `Event::parse` it already uses for the
//! native backends. Kept separate from `shared/progress.rs`'s `observe()`
//! (two existing unconditional, backend-specific heuristics with no dispatch
//! tag) so this third vocabulary can't false-positive match against those.
use crate::backend::progress::Event;

/// The application/runtime ID a Flatpak ref names: `org.example.App` for
/// `org.example.App`, `org.example.App//stable` and
/// `app/org.example.App/x86_64/stable` alike. A full ref's ID is the
/// component after its `app`/`runtime` kind prefix, not the prefix itself
/// (every ref would otherwise report as "app"). Progress events and the
/// apply dialog's requested rows both name packages this way, so the two
/// always agree on which row an event belongs to.
pub fn ref_id(reference: &str) -> &str {
    let mut components = reference.split('/');
    let first = components.next().unwrap_or("").trim();
    if first == "app" || first == "runtime" {
        components.next().unwrap_or("").trim()
    } else {
        first
    }
}

// Assumption, unverified on this host (no configured remotes to run a real
// install against): Flatpak's `-v` output logs one line per app shaped like
// "Installing <ref>/<arch>/<branch> from <remote>" (and "Updating"/
// "Uninstalling"), and "Changes complete." on success. Confirm and adjust
// against real `flatpak install/update/uninstall -v` output once a machine
// with configured remotes is available.
pub fn parse_line(line: &str) -> Option<Event> {
    let line = line.trim();
    // `Installing 1/2… 45%` is progress output, not a ref named `1/2…`: no
    // ref contains an ellipsis.
    if line.contains('…') {
        return None;
    }
    for stage in ["Installing", "Updating", "Uninstalling"] {
        let Some(rest) = line.strip_prefix(stage) else {
            continue;
        };
        let rest = rest.strip_prefix(' ')?;
        let reference = rest.split(" from ").next().unwrap_or(rest).trim();
        let name = ref_id(reference);
        if name.is_empty() {
            return None;
        }
        return Some(Event::Package {
            name: name.into(),
            version: String::new(),
            stage: stage.into(),
        });
    }
    if COMPLETE.contains(&line) {
        return Some(Event::Finished(true));
    }
    None
}

/// The lines Flatpak ends a successful transaction with: `-v` output prints
/// the first, the progress output one per verb.
const COMPLETE: [&str; 4] = [
    "Changes complete.",
    "Installation complete.",
    "Updates complete.",
    "Uninstall complete.",
];

/// More operations than one transaction plausibly has: a larger number is
/// not Flatpak's progress output.
const MAX_OPS: usize = 10_000;

/// What one line of Flatpak's progress output means.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Observation {
    pub events: Vec<Event>,
    /// A repeated progress-bar update: worth an event, not a log line.
    pub redraw: bool,
}

/// Reads Flatpak's progress output (a transaction run without
/// `--noninteractive`, with `FLATPAK_FANCY_OUTPUT=1` and its `\r`-separated
/// updates split into lines). It opens with a numbered table of the
/// transaction's refs (`1.  org.example.App  stable  i  flathub  < 1 MB`)
/// and then redraws one line per operation, `Installing 2/3… ▊  45%` (no
/// `k/n` when there is only one). Each redraw becomes the whole
/// transaction's `Progress`, each new operation a `Package` event for its
/// ref, and the end of the previous one that ref's `Completed`.
#[derive(Debug, Default)]
pub struct Tracker {
    /// The table's refs by operation number (index 0 is operation 1).
    refs: Vec<String>,
    /// The operation being reported, numbered from 1.
    op: Option<usize>,
    percent: Option<u8>,
}

impl Tracker {
    pub fn observe(&mut self, line: &str) -> Observation {
        let line = line.trim();
        // The table is numbered from 1 in order and printed before any
        // progress: anything else is not a row of it, and growing `refs` one
        // row at a time bounds it by the output actually read.
        if let Some((index, id)) = table_row(line) {
            if self.op.is_none() && index == self.refs.len() + 1 && index <= MAX_OPS {
                self.refs.push(id.to_owned());
                return Observation::default();
            }
        }
        let Some((stage, op, ops, percent)) = progress_line(line) else {
            return Observation {
                events: parse_line(line).into_iter().collect(),
                redraw: false,
            };
        };
        let mut events = Vec::new();
        let new_op = self.op != Some(op);
        if new_op {
            if let Some(name) = self.op.and_then(|done| self.name(done)) {
                events.push(Event::Package {
                    name,
                    version: String::new(),
                    stage: "Completed".into(),
                });
            }
            if let Some(name) = self.name(op) {
                events.push(Event::Package {
                    name,
                    version: String::new(),
                    stage: stage.into(),
                });
            }
            self.op = Some(op);
        }
        if let Some(percent) = percent {
            // `progress_line` bounds `op <= ops <= MAX_OPS`, so this cannot
            // overflow.
            let overall = ((op - 1) * 100 + usize::from(percent)) / ops;
            let overall = u8::try_from(overall.min(100)).unwrap_or(100);
            if self.percent.is_none_or(|shown| overall > shown) {
                self.percent = Some(overall);
                events.push(Event::Progress(overall));
            }
        }
        Observation {
            events,
            redraw: !new_op,
        }
    }

    fn name(&self, op: usize) -> Option<String> {
        self.refs
            .get(op.checked_sub(1)?)
            .filter(|id| !id.is_empty())
            .cloned()
    }
}

/// `1.  <status>  org.example.App  stable  i  flathub  < 1 MB` → (1, ID).
/// The ID is the first column with a dot: the status column never has one,
/// and the branch (`25.08`) comes after the ID.
fn table_row(line: &str) -> Option<(usize, &str)> {
    let (number, rest) = line.split_once('.')?;
    let index: usize = number.parse().ok()?;
    if index == 0 || !rest.starts_with(['\t', ' ']) {
        return None;
    }
    let id = rest
        .split(['\t', ' '])
        .find(|field| field.contains('.') && !field.is_empty())?;
    Some((index, id))
}

/// `Installing 2/3… ▊  45%  9.4 MB/s  00:12` → ("Installing", 2, 3, Some(45)).
/// The percentage is missing from the first draw of an operation.
fn progress_line(line: &str) -> Option<(&'static str, usize, usize, Option<u8>)> {
    let (stage, rest) = ["Installing", "Updating", "Uninstalling"]
        .into_iter()
        .find_map(|stage| Some((stage, line.strip_prefix(stage)?)))?;
    let (counts, rest) = rest.split_once('…')?;
    let (op, ops) = match counts.trim() {
        "" => (1, 1),
        counts => {
            let (op, ops) = counts.split_once('/')?;
            (op.parse().ok()?, ops.parse().ok()?)
        }
    };
    if op == 0 || op > ops || ops > MAX_OPS {
        return None;
    }
    let percent = rest
        .split_whitespace()
        .find_map(|token| token.strip_suffix('%')?.parse::<u8>().ok())
        .filter(|percent| *percent <= 100);
    Some((stage, op, ops, percent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_line_recognizes_install_progress() {
        let line = "Installing org.example.App/x86_64/stable from flathub";
        assert!(matches!(parse_line(line), Some(Event::Package { .. })));
    }

    #[test]
    fn parse_line_uses_the_id_after_the_app_kind_prefix() {
        let line = "Installing app/org.example.App/x86_64/stable from flathub";
        match parse_line(line) {
            Some(Event::Package { name, .. }) => assert_eq!(name, "org.example.App"),
            other => panic!("expected Package, got {other:?}"),
        }
    }

    #[test]
    fn parse_line_uses_the_id_after_the_runtime_kind_prefix() {
        let line = "Updating runtime/org.example.Platform/x86_64/1.0 from flathub";
        match parse_line(line) {
            Some(Event::Package { name, .. }) => assert_eq!(name, "org.example.Platform"),
            other => panic!("expected Package, got {other:?}"),
        }
    }

    /// `flatpak install --user -y` of one app with `FLATPAK_FANCY_OUTPUT=1`,
    /// output piped (Flatpak 1.18.6), split at `\r` and `\n`.
    const ONE_APP: &[&str] = &[
        "Looking for matches…",
        "io.gitlab.stone_kingdoms.StoneKingdoms permissions:",
        "    ipc\tnetwork\tfallback-x11\tpulseaudio\twayland",
        " 1.\t   \tio.gitlab.stone_kingdoms.StoneKingdoms\tstable\ti\tflathub\t< 299.7\u{a0}MB",
        "Installing…",
        "Installing…                        0%  0 bytes/s",
        "Installing… ██▌                     8%",
        "Installing… ██▌                     8%",
        "Installing… ███▏                   11%  11.4\u{a0}MB/s",
        "Installing… ████████████████████ 100%  9.2\u{a0}MB/s  00:00",
        "Installation complete.",
    ];

    fn observe_all(tracker: &mut Tracker, lines: &[&str]) -> Vec<Observation> {
        lines.iter().map(|line| tracker.observe(line)).collect()
    }

    #[test]
    fn a_single_operation_reports_its_percentage() {
        let mut tracker = Tracker::default();
        let seen = observe_all(&mut tracker, ONE_APP);
        let events: Vec<_> = seen.iter().flat_map(|o| o.events.clone()).collect();
        assert_eq!(
            events,
            [
                Event::Package {
                    name: "io.gitlab.stone_kingdoms.StoneKingdoms".into(),
                    version: String::new(),
                    stage: "Installing".into(),
                },
                Event::Progress(0),
                Event::Progress(8),
                Event::Progress(11),
                Event::Progress(100),
                Event::Finished(true),
            ]
        );
        // The table, the first draw and the end are logged; redraws are not.
        let logged: Vec<_> = ONE_APP
            .iter()
            .zip(&seen)
            .filter(|(_, o)| !o.redraw)
            .map(|(line, _)| *line)
            .collect();
        assert_eq!(&logged[..4], &ONE_APP[..4]);
        assert_eq!(logged[4], "Installing…");
        assert_eq!(logged[5], "Installation complete.");
    }

    #[test]
    fn several_operations_share_the_bar_and_complete_in_turn() {
        let mut tracker = Tracker::default();
        let seen = observe_all(
            &mut tracker,
            &[
                " 1.\t   \torg.example.Platform\t25.08\ti\tflathub\t< 200 MB",
                " 2.\t   \torg.example.App\tstable\ti\tflathub\t< 10 MB",
                "Installing 1/2…  50%",
                "Installing 2/2…   0%",
                "Installing 2/2… 100%",
                "Installation complete.",
            ],
        );
        let events: Vec<_> = seen.into_iter().flat_map(|o| o.events).collect();
        let package = |name: &str, stage: &str| Event::Package {
            name: name.into(),
            version: String::new(),
            stage: stage.into(),
        };
        assert_eq!(
            events,
            [
                package("org.example.Platform", "Installing"),
                Event::Progress(25),
                package("org.example.Platform", "Completed"),
                package("org.example.App", "Installing"),
                Event::Progress(50),
                Event::Progress(100),
                Event::Finished(true),
            ]
        );
    }

    #[test]
    fn progress_never_moves_backward_and_counts_are_checked() {
        let mut tracker = Tracker::default();
        assert_eq!(
            tracker.observe("Updating…  40%").events,
            [Event::Progress(40)]
        );
        assert!(tracker.observe("Updating…  30%").events.is_empty());
        assert_eq!(progress_line("Installing 3/2…  10%"), None);
        assert_eq!(progress_line("Installing 0/2…  10%"), None);
        assert_eq!(
            progress_line("Uninstalling…"),
            Some(("Uninstalling", 1, 1, None))
        );
    }

    #[test]
    fn out_of_order_or_huge_numbers_are_not_table_rows_or_progress() {
        let mut tracker = Tracker::default();
        tracker.observe(" 99999999999.\t   \torg.example.Huge\tstable\ti\tflathub");
        tracker.observe(" 2.\t   \torg.example.Skipped\tstable\ti\tflathub");
        assert!(tracker.refs.is_empty());
        assert_eq!(
            progress_line("Installing 1/99999999999999999999…  10%"),
            None
        );
        assert_eq!(progress_line("Installing 1/10001…  10%"), None);
        assert!(tracker
            .observe("Installing 18446744073709551615/18446744073709551615…  50%")
            .events
            .is_empty());
    }

    #[test]
    fn progress_lines_are_not_mistaken_for_refs() {
        assert_eq!(parse_line("Installing 1/2… ▊  45%"), None);
        assert_eq!(parse_line("Installing…"), None);
    }

    #[test]
    fn every_completion_line_finishes_the_transaction() {
        for line in COMPLETE {
            assert_eq!(parse_line(line), Some(Event::Finished(true)));
        }
    }

    #[test]
    fn parse_line_ignores_unrelated_output() {
        assert_eq!(parse_line("some unrelated debug line"), None);
    }
}
