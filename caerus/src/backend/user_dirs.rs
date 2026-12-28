// SPDX-License-Identifier: GPL-3.0-or-later
//! Where Caerus keeps per-user files, and how it writes them. One place for
//! the XDG base-directory rules, so every settings file resolves the same
//! way, and one writer that never leaves a half-written file behind.

use std::io::Write;
use std::path::{Path, PathBuf};

/// `$XDG_<kind>_HOME`, or `$HOME/<fallback>` when unset. Per the XDG spec a
/// relative or empty value is ignored as if unset, so it can never resolve
/// against the working directory; the same goes for a relative `$HOME`.
pub fn xdg_home(var: &str, fallback: &str) -> Option<PathBuf> {
    absolute_var(var).or_else(|| absolute_var("HOME").map(|home| home.join(fallback)))
}

fn absolute_var(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// `$XDG_CONFIG_HOME/caerus/<name>`.
pub fn config_file(name: &str) -> Option<PathBuf> {
    Some(
        xdg_home("XDG_CONFIG_HOME", ".config")?
            .join("caerus")
            .join(name),
    )
}

/// `$XDG_DATA_HOME/caerus/<name>`.
pub fn data_file(name: &str) -> Option<PathBuf> {
    Some(
        xdg_home("XDG_DATA_HOME", ".local/share")?
            .join("caerus")
            .join(name),
    )
}

/// Replaces `path` with `contents` atomically: written to a temporary file
/// beside it, flushed to disk, then renamed over it, so a crash or a full
/// disk leaves the previous version intact rather than a truncated one.
/// Creates the parent directory if needed.
pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    // A settings file symlinked elsewhere (into a dotfiles repository, say)
    // is updated where it points; renaming over the link would replace it
    // with a plain file.
    let resolved = resolve_symlink(path);
    let path = resolved.as_path();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| std::io::Error::other("path has no parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("path has no file name"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(file_name);
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = parent.join(tmp_name);
    let result = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        // A left-over file only takes space.
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Where `path` leads through any symlinks, even to a target that does
/// not exist yet; `path` itself when it is not a symlink.
fn resolve_symlink(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    // Bounded, so a symlink loop ends instead of spinning.
    for _ in 0..16 {
        match std::fs::read_link(&current) {
            Ok(target) => {
                current = match current.parent() {
                    Some(parent) if target.is_relative() => parent.join(target),
                    _ => target,
                };
            }
            Err(_) => break,
        }
    }
    current
}

/// `write_atomic` for a settings file, reporting a failure on stderr
/// instead of dropping it: losing a setting is not worth interrupting the
/// user over, but it shouldn't vanish without a trace either.
pub fn save_setting(path: Option<PathBuf>, contents: &str) {
    let Some(path) = path else {
        eprintln!("caerus: no home directory; settings are not saved");
        return;
    };
    if let Err(e) = write_atomic(&path, contents.as_bytes()) {
        eprintln!("caerus: could not save {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("caerus-user-dirs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temporary() {
        let dir = scratch("atomic");
        let path = dir.join("nested/settings.conf");
        write_atomic(&path, b"first").unwrap();
        write_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(leftovers, ["settings.conf"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_symlinked_settings_file_is_updated_where_it_points() {
        let dir = scratch("symlink");
        let dotfiles = dir.join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        std::fs::write(dotfiles.join("repo-names.conf"), b"old").unwrap();
        let config = dir.join("config");
        std::fs::create_dir_all(&config).unwrap();
        let link = config.join("repo-names.conf");
        std::os::unix::fs::symlink("../dotfiles/repo-names.conf", &link).unwrap();
        write_atomic(&link, b"new").unwrap();
        assert!(
            std::fs::symlink_metadata(&link).unwrap().is_symlink(),
            "the link survives"
        );
        assert_eq!(
            std::fs::read_to_string(dotfiles.join("repo-names.conf")).unwrap(),
            "new"
        );
        // A dangling link gets its target created.
        let dangling = config.join("window-state.conf");
        std::os::unix::fs::symlink("../dotfiles/window-state.conf", &dangling).unwrap();
        write_atomic(&dangling, b"w").unwrap();
        assert_eq!(
            std::fs::read_to_string(dotfiles.join("window-state.conf")).unwrap(),
            "w"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_write_keeps_the_previous_contents() {
        let dir = scratch("keep");
        let path = dir.join("settings.conf");
        write_atomic(&path, b"good").unwrap();
        // A directory where the temporary file would go makes creating it fail.
        let tmp = dir.join(format!(".settings.conf.{}.tmp", std::process::id()));
        std::fs::create_dir(&tmp).unwrap();
        assert!(write_atomic(&path, b"lost").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "good");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "mutates XDG_CONFIG_HOME/HOME; run with --ignored --test-threads=1"]
    fn relative_or_empty_xdg_values_are_ignored() {
        let saved: Vec<_> = ["XDG_CONFIG_HOME", "HOME"]
            .into_iter()
            .map(|k| (k, std::env::var_os(k)))
            .collect();
        std::env::set_var("HOME", "/home/someone");
        for value in ["", "relative/config"] {
            std::env::set_var("XDG_CONFIG_HOME", value);
            assert_eq!(
                config_file("x.conf"),
                Some(PathBuf::from("/home/someone/.config/caerus/x.conf"))
            );
        }
        std::env::set_var("XDG_CONFIG_HOME", "/cfg");
        assert_eq!(
            config_file("x.conf"),
            Some(PathBuf::from("/cfg/caerus/x.conf"))
        );
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var("HOME", "relative-home");
        assert_eq!(config_file("x.conf"), None, "a relative HOME is not used");
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}
