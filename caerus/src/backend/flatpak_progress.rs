//! Parses Flatpak's own `install`/`update`/`uninstall -v` output into the
//! shared `Event` vocabulary (`backend::progress::Event`), so apply_dialog.rs
//! decodes it with the exact same `Event::parse` it already uses for the
//! native backends. Kept separate from `shared/progress.rs`'s `observe()`
//! (two existing unconditional, backend-specific heuristics with no dispatch
//! tag) so this third vocabulary can't false-positive match against those.
use crate::backend::progress::Event;

// Assumption, unverified on this host (no configured remotes to run a real
// install against): Flatpak's `-v` output logs one line per app shaped like
// "Installing <ref>/<arch>/<branch> from <remote>" (and "Updating"/
// "Uninstalling"), and "Changes complete." on success. Confirm and adjust
// against real `flatpak install/update/uninstall -v` output once a machine
// with configured remotes is available.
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

pub fn parse_line(line: &str) -> Option<Event> {
    let line = line.trim();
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
    if line == "Changes complete." {
        return Some(Event::Finished(true));
    }
    None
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

    #[test]
    fn parse_line_ignores_unrelated_output() {
        assert_eq!(parse_line("some unrelated debug line"), None);
    }
}
