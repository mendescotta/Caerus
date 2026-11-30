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
pub fn parse_line(line: &str) -> Option<Event> {
    let line = line.trim();
    for stage in ["Installing", "Updating", "Uninstalling"] {
        let Some(rest) = line.strip_prefix(stage) else {
            continue;
        };
        let rest = rest.strip_prefix(' ')?;
        let reference = rest.split(" from ").next().unwrap_or(rest).trim();
        let name = reference.split('/').next().unwrap_or("").trim();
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
    fn parse_line_ignores_unrelated_output() {
        assert_eq!(parse_line("some unrelated debug line"), None);
    }
}
