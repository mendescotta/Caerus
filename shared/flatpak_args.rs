//! The Flatpak command protocol shared by the GUI's unprivileged user-scope
//! session (`backend::flatpak_session`) and caerus-helper's system-scope
//! handler, so both sides parse, validate and build `flatpak` arguments the
//! same way. Line formats:
//!
//! - `FLATPAK_INSTALL <remote> <ref>`
//! - `FLATPAK_UPDATE <ref>`
//! - `FLATPAK_REMOVE <ref>`
//! - `FLATPAK_REMOTE_ADD <name> <url>`
//! - `FLATPAK_REMOTE_REMOVE <name>`
//!
//! `<ref>` is an application ID, optionally with an arch and branch
//! (`org.example.App//stable`). Every positional argument is validated and
//! placed after `--`, so none can ever be read as a `flatpak` option.

#[derive(Debug, PartialEq, Eq)]
pub enum Command<'a> {
    Install { remote: &'a str, app_ref: &'a str },
    Update { app_ref: &'a str },
    Remove { app_ref: &'a str },
    RemoteAdd { name: &'a str, url: &'a str },
    RemoteRemove { name: &'a str },
}

/// Parses one command. `None` means `verb` is not a Flatpak verb at all;
/// `Some(Err(..))` means it is, but its arguments were rejected (the error
/// is a short reason suitable for an `ERROR` reply).
pub fn parse<'a>(verb: &str, rest: &'a str) -> Option<Result<Command<'a>, &'static str>> {
    let checked_ref = |value: &'a str| {
        if valid_ref(value) {
            Ok(value)
        } else {
            Err("invalid flatpak ref")
        }
    };
    let checked_remote = |value: &'a str| {
        if valid_remote_name(value) {
            Ok(value)
        } else {
            Err("invalid flatpak remote name")
        }
    };
    Some(match verb {
        "FLATPAK_INSTALL" => rest
            .split_once(' ')
            .ok_or("expected a remote and a ref")
            .and_then(|(remote, app_ref)| {
                Ok(Command::Install {
                    remote: checked_remote(remote)?,
                    app_ref: checked_ref(app_ref)?,
                })
            }),
        "FLATPAK_UPDATE" => checked_ref(rest).map(|app_ref| Command::Update { app_ref }),
        "FLATPAK_REMOVE" => checked_ref(rest).map(|app_ref| Command::Remove { app_ref }),
        "FLATPAK_REMOTE_ADD" => rest
            .split_once(' ')
            .ok_or("expected a remote name and a URL")
            .and_then(|(name, url)| {
                let name = checked_remote(name)?;
                if !valid_repo_url(url) {
                    return Err("invalid repository URL");
                }
                Ok(Command::RemoteAdd { name, url })
            }),
        "FLATPAK_REMOTE_REMOVE" => checked_remote(rest).map(|name| Command::RemoteRemove { name }),
        _ => return None,
    })
}

/// The `flatpak` arguments (without the program name) for `command` in the
/// installation selected by `scope_flag` (`--user` or `--system`).
/// `progress` asks for the transaction verbs' progress output: it drops
/// `--noninteractive`, which silences it, and adds `-v`. `-y` still answers
/// every question; the caller must give the process no stdin, so a prompt
/// `-y` does not cover fails instead of waiting.
pub fn args<'a>(command: &Command<'a>, scope_flag: &'a str, progress: bool) -> Vec<&'a str> {
    let transaction = |subcommand: &'a str| {
        let mut argv = vec![subcommand, scope_flag];
        if progress {
            argv.extend(["-y", "-v"]);
        } else {
            argv.extend(["--noninteractive", "-y"]);
        }
        argv.push("--");
        argv
    };
    match *command {
        Command::Install { remote, app_ref } => {
            let mut argv = transaction("install");
            argv.extend([remote, app_ref]);
            argv
        }
        Command::Update { app_ref } => {
            let mut argv = transaction("update");
            argv.push(app_ref);
            argv
        }
        Command::Remove { app_ref } => {
            let mut argv = transaction("uninstall");
            argv.push(app_ref);
            argv
        }
        Command::RemoteAdd { name, url } => {
            vec!["remote-add", scope_flag, "--if-not-exists", "--", name, url]
        }
        Command::RemoteRemove { name } => vec!["remote-delete", scope_flag, "--", name],
    }
}

/// A Flatpak application ref or ID: starts with an ASCII alphanumeric, and
/// otherwise restricted to ASCII alphanumerics plus `._-/`, so it can never
/// contain a URL scheme (no `:`), a leading `-` (so flatpak never reads it
/// as an option), or whitespace. Control characters are rejected too.
///
/// This also rules out the arguments `flatpak install` sniffs by content
/// rather than by `--` position: a path ending in `.flatpak` (bundle), a
/// URL ending in `.flatpakref`, or an `oci:`/`oci-archive:`/`docker://`
/// reference. The charset above already excludes all of those via `:`; the
/// suffix checks are kept as defence in depth.
/// Valid: `org.example.App`, `org.example.App//stable`,
/// `app/org.example.App/x86_64/stable`.
pub fn valid_ref(value: &str) -> bool {
    value.len() <= 255
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        && !value.ends_with(".flatpak")
        && !value.ends_with(".flatpakref")
}

/// A Flatpak remote name: a `valid_ref` with no path separator, since
/// remote names are never hierarchical.
pub fn valid_remote_name(value: &str) -> bool {
    valid_ref(value) && !value.contains('/')
}

/// A repository URL or local path: no whitespace or control characters,
/// and one of the schemes XBPS and Flatpak repositories use.
pub fn valid_repo_url(url: &str) -> bool {
    !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && ["https://", "http://", "ftp://", "file://", "/"]
            .iter()
            .any(|scheme| url.starts_with(scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(line: &str, scope: &'static str) -> Result<Vec<String>, &'static str> {
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        parse(verb, rest).expect("a Flatpak verb").map(|command| {
            args(&command, scope, false)
                .into_iter()
                .map(String::from)
                .collect()
        })
    }

    #[test]
    fn install_names_the_remote_and_the_branch_qualified_ref() {
        assert_eq!(
            argv(
                "FLATPAK_INSTALL flathub-beta org.example.App//beta",
                "--system"
            )
            .unwrap(),
            [
                "install",
                "--system",
                "--noninteractive",
                "-y",
                "--",
                "flathub-beta",
                "org.example.App//beta"
            ]
        );
    }

    #[test]
    fn update_and_remove_take_a_ref() {
        assert_eq!(
            argv("FLATPAK_UPDATE org.example.App//stable", "--user").unwrap(),
            [
                "update",
                "--user",
                "--noninteractive",
                "-y",
                "--",
                "org.example.App//stable"
            ]
        );
        assert_eq!(
            argv("FLATPAK_REMOVE org.example.App//stable", "--user").unwrap(),
            [
                "uninstall",
                "--user",
                "--noninteractive",
                "-y",
                "--",
                "org.example.App//stable"
            ]
        );
    }

    #[test]
    fn progress_output_drops_noninteractive_and_adds_v() {
        let command = parse("FLATPAK_UPDATE", "org.example.App").unwrap().unwrap();
        assert_eq!(
            args(&command, "--user", true),
            ["update", "--user", "-y", "-v", "--", "org.example.App"]
        );
    }

    #[test]
    fn remote_commands_put_positionals_after_the_separator() {
        assert_eq!(
            argv(
                "FLATPAK_REMOTE_ADD flathub https://flathub.org/repo/flathub.flatpakrepo",
                "--user"
            )
            .unwrap(),
            [
                "remote-add",
                "--user",
                "--if-not-exists",
                "--",
                "flathub",
                "https://flathub.org/repo/flathub.flatpakrepo"
            ]
        );
        assert_eq!(
            argv("FLATPAK_REMOTE_REMOVE flathub", "--system").unwrap(),
            ["remote-delete", "--system", "--", "flathub"]
        );
    }

    #[test]
    fn option_like_or_malformed_arguments_are_rejected() {
        for line in [
            "FLATPAK_INSTALL flathub -rf",
            "FLATPAK_INSTALL --from org.example.App",
            "FLATPAK_INSTALL org.example.App",
            "FLATPAK_INSTALL ",
            "FLATPAK_UPDATE -y",
            "FLATPAK_REMOVE --system",
            "FLATPAK_REMOVE ",
            "FLATPAK_REMOTE_REMOVE -rf",
            "FLATPAK_REMOTE_ADD -rf https://flathub.org/x",
            "FLATPAK_REMOTE_ADD --from https://flathub.org/x",
            "FLATPAK_REMOTE_ADD my remote https://flathub.org/x",
            "FLATPAK_REMOTE_ADD flathub javascript:alert(1)",
            "FLATPAK_REMOTE_ADD onlyname",
        ] {
            assert!(argv(line, "--user").is_err(), "{line}");
        }
    }

    #[test]
    fn non_flatpak_verbs_are_not_claimed() {
        assert_eq!(parse("INSTALL", "foo"), None);
    }

    #[test]
    fn ref_validation() {
        assert!(valid_ref("org.example.App"));
        assert!(valid_ref("org.example.App//stable"));
        assert!(valid_ref("app/org.example.App/x86_64/stable"));
        for bad in [
            "/tmp/x.flatpak",
            "x.flatpakref",
            "https://host/x.flatpakref",
            "docker://x",
            "oci:x",
            "oci-archive:x",
            "-x",
            "",
            "../payload",
            "a b",
        ] {
            assert!(!valid_ref(bad), "{bad}");
        }
        assert!(valid_remote_name("flathub"));
        assert!(!valid_remote_name("app/org.example.App"));
        assert!(!valid_remote_name("docker://x"));
        assert!(!valid_remote_name("-x"));
    }

    #[test]
    fn repo_url_validation() {
        assert!(valid_repo_url("https://repo-default.voidlinux.org/current"));
        assert!(valid_repo_url("/var/cache/local-repo"));
        assert!(!valid_repo_url("javascript:alert(1)"));
        assert!(!valid_repo_url("https://a b"));
        assert!(!valid_repo_url(""));
    }
}
