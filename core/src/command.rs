// SPDX-License-Identifier: GPL-3.0-or-later
//! The commands that the helper takes from the GUI, one per line.
use crate::apk::key::Key;
use crate::apk::repository::{Format, Repository};
use crate::backend::Backend;
use crate::xbps_conf::Change;
use crate::{Invalid, fingerprint, flatpak, pending};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Separates a command from the plan that the user has reviewed.
const PLAN_MARK: &str = " @EXPECT";
const NOT_FOR_APK: Invalid = Invalid("operation is not supported by the APK backend");
const UNKNOWN: Invalid = Invalid("unknown command");

/// A command line, taken apart but not judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request<'a> {
    pub verb: &'a str,
    pub arguments: &'a str,
    pub plan: Option<&'a str>,
}

/// What to do for a request. Everything in it has been checked.
#[derive(Debug, PartialEq, Eq)]
pub enum Action<'a> {
    Run(Program<'a>),
    /// XBPS updates only itself if it can, and then has to be run again.
    UpgradeXbps,
    Review(Reviewed<'a>),
    /// Refresh the repositories and accept keys with this fingerprint only.
    SyncTrusting(String),
    Pending(pending::Command<'a>),
    AddXbpsRepository(&'a str),
    ChangeXbpsRepository(&'a str, Change),
    AddApkRepository(Repository<'a>, Option<Key>),
    RemoveApkRepository(Repository<'a>),
    AddApkKey(Key),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Program<'a> {
    pub name: &'static str,
    pub arguments: Vec<&'a str>,
    /// What to say if it fails.
    pub failure: &'static str,
}

/// A transaction to carry out only if it is the planned one.
#[derive(Debug, PartialEq, Eq)]
pub struct Reviewed<'a> {
    pub program: &'static str,
    pub options: Vec<&'a str>,
    pub packages: Vec<&'a str>,
    pub plan: &'a str,
    /// Whether it deletes entries of `/etc/apk/world`.
    pub is_apk_removal: bool,
}

/// Verb, program, options and failure.
type PackageVerb = (
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static str,
);

const XBPS_VERBS: [PackageVerb; 15] = [
    ("INSTALL", "xbps-install", &[], "install failed"),
    ("REMOVE", "xbps-remove", &[], "remove failed"),
    ("PURGE", "xbps-remove", &["-R"], "purge failed"),
    ("REINSTALL", "xbps-install", &["-f"], "reinstall failed"),
    (
        "INSTALL_FORCE",
        "xbps-install",
        &["-I"],
        "forced install failed",
    ),
    (
        "REMOVE_FORCE",
        "xbps-remove",
        &["-F"],
        "forced remove failed",
    ),
    (
        "PURGE_FORCE",
        "xbps-remove",
        &["-R", "-F"],
        "forced purge failed",
    ),
    ("DOWNLOAD", "xbps-install", &["-D"], "download failed"),
    ("HOLD", "xbps-pkgdb", &["-m", "hold"], "hold failed"),
    ("UNHOLD", "xbps-pkgdb", &["-m", "unhold"], "unhold failed"),
    (
        "REPOLOCK",
        "xbps-pkgdb",
        &["-m", "repolock"],
        "repo-lock failed",
    ),
    (
        "REPOUNLOCK",
        "xbps-pkgdb",
        &["-m", "repounlock"],
        "repo-unlock failed",
    ),
    (
        "MARKAUTO",
        "xbps-pkgdb",
        &["-m", "auto"],
        "marking automatic failed",
    ),
    (
        "MARKMANUAL",
        "xbps-pkgdb",
        &["-m", "manual"],
        "marking manual failed",
    ),
    (
        "RECONFIGURE",
        "xbps-reconfigure",
        &["-f"],
        "reconfigure failed",
    ),
];
const REVIEWED_XBPS_VERBS: [&str; 4] = ["INSTALL", "REMOVE", "PURGE", "REINSTALL"];
/// Commands without arguments.
const XBPS_TASKS: [PackageVerb; 4] = [
    ("SYNC", "xbps-install", &["-S"], "sync failed"),
    ("CLEANCACHE", "xbps-remove", &["-O"], "cache cleanup failed"),
    (
        "RECONFIGURE_ALL",
        "xbps-reconfigure",
        &["-f", "-a"],
        "reconfigure-all failed",
    ),
    (
        "VERIFY",
        "xbps-pkgdb",
        &["-a", "--checks", "files,dependencies,alternatives,pkgdb"],
        "verification failed",
    ),
];
/// Verb, command and failure.
const APK_VERBS: [(&str, &str, &str); 3] = [
    ("INSTALL", "add", "install failed"),
    ("UPDATE", "upgrade", "package upgrade failed"),
    ("REMOVE", "del", "remove failed"),
];
const REVIEWED_APK_OPTIONS: [&str; 6] = [
    "--interactive=yes",
    "--verbose",
    "--no-progress",
    "--preserve-env",
    "--scripts=yes",
    "--commit-hooks=yes",
];

impl<'a> Request<'a> {
    pub fn parse(line: &'a str) -> Result<Self, Invalid> {
        // A pending file could really end in a space, and must not be taken
        // for another; it is refused later.
        let line = match line.starts_with("CONFNEW_") {
            true => line,
            false => line.trim_end(),
        };
        if line.contains(char::is_control) {
            return Err(Invalid("command contains control characters"));
        }
        let (command, plan) = match line.split_once(PLAN_MARK) {
            Some((command, plan)) => (command, Some(plan.trim_start())),
            None => (line, None),
        };
        let (verb, arguments) = command.split_once(' ').unwrap_or((command, ""));
        Ok(Self {
            verb,
            arguments,
            plan,
        })
    }

    /// What the command is about, without the content of a key.
    pub fn names(&self) -> Vec<String> {
        let shown = match self.verb {
            "APK_ADDKEY" => 1,
            "APK_ADDREPO" => 3,
            _ => usize::MAX,
        };
        let words = self.arguments.split_whitespace();
        words.take(shown).map(String::from).collect()
    }

    /// Whether files of installed packages may be replaced or removed.
    pub fn is_transaction(&self) -> bool {
        let verb = self.verb.strip_suffix("_FORCE").unwrap_or(self.verb);
        let verbs = [
            "INSTALL",
            "UPGRADE",
            "UPDATE",
            "REINSTALL",
            "REMOVE",
            "PURGE",
        ];
        verbs.contains(&verb) || verb == "REMOVE_ORPHANS"
    }

    pub fn action(&self, backend: Backend) -> Result<Action<'a>, Invalid> {
        if let Some(plan) = self.plan {
            return self.review(backend, plan).map(Action::Review);
        }
        if let Some(command) = flatpak::Command::parse(self.verb, self.arguments) {
            let arguments = command?.arguments(flatpak::Scope::System, flatpak::Output::Plain);
            return Ok(run("flatpak", arguments, "flatpak operation failed"));
        }
        if let Some(command) = pending::Command::parse(self.verb, self.arguments) {
            return command.map(Action::Pending);
        }
        match backend {
            Backend::Xbps => self.xbps_action(),
            Backend::Apk => self.apk_action(),
        }
    }

    fn packages(&self) -> Vec<&'a str> {
        self.arguments.split_whitespace().collect()
    }

    fn xbps_action(&self) -> Result<Action<'a>, Invalid> {
        let is_verb = |entry: &&PackageVerb| entry.0 == self.verb;
        if let Some((_, name, options, failure)) = XBPS_TASKS.iter().find(is_verb)
            && self.arguments.is_empty()
        {
            return Ok(run(name, options.to_vec(), failure));
        }
        if let Some((_, name, options, failure)) = XBPS_VERBS.iter().find(is_verb) {
            let packages = self.packages();
            if packages.is_empty() {
                return Err(Invalid("no packages specified"));
            }
            let asks = ["xbps-install", "xbps-remove"].contains(name);
            let yes: &[&str] = if asks { &["-y"] } else { &[] };
            let arguments = [yes, options, &["--"], &packages].concat();
            return Ok(run(name, arguments, failure));
        }
        match self.verb {
            "UPGRADE" if self.arguments.is_empty() => Ok(Action::UpgradeXbps),
            "VKPURGE" => self.purge_kernels(),
            "ALTERNATIVE" => self.set_alternative(),
            "SYNC_TRUST" => fingerprint::parse(self.arguments)
                .map(Action::SyncTrusting)
                .ok_or(Invalid("invalid key fingerprint")),
            "APK_ADDREPO" | "APK_ADDKEY" => {
                Err(Invalid("operation is only supported by the APK backend"))
            }
            _ => self.xbps_repository_action(),
        }
    }

    fn purge_kernels(&self) -> Result<Action<'a>, Invalid> {
        let versions = self.packages();
        if versions.is_empty() {
            return Err(Invalid("no kernel versions specified"));
        }
        if versions.iter().any(|version| version.starts_with('-')) {
            return Err(Invalid("kernel version must not start with '-'"));
        }
        let arguments = [&["rm"], &versions[..]].concat();
        Ok(run("vkpurge", arguments, "kernel purge failed"))
    }

    fn set_alternative(&self) -> Result<Action<'a>, Invalid> {
        let [group, package] = self.packages()[..] else {
            return Err(Invalid("expected: ALTERNATIVE <group> <pkgname>"));
        };
        if group.starts_with('-') || package.starts_with('-') {
            return Err(Invalid("group/pkgname must not start with '-'"));
        }
        let arguments = vec!["-g", group, "-s", package];
        Ok(run(
            "xbps-alternatives",
            arguments,
            "setting alternative failed",
        ))
    }

    fn xbps_repository_action(&self) -> Result<Action<'a>, Invalid> {
        let url = self.arguments.trim();
        let change = match self.verb {
            "ADDREPO" => None,
            "REMOVEREPO" => Some(Change::Remove),
            "ENABLEREPO" => Some(Change::Enable),
            "DISABLEREPO" => Some(Change::Disable),
            _ => return Err(UNKNOWN),
        };
        match change {
            _ if url.is_empty() => Err(Invalid("no url specified")),
            Some(change) => Ok(Action::ChangeXbpsRepository(url, change)),
            None if flatpak::is_repository_url(url) => Ok(Action::AddXbpsRepository(url)),
            None => Err(Invalid(
                "repository must be an http(s)/ftp/file URL or an absolute path",
            )),
        }
    }

    fn apk_action(&self) -> Result<Action<'a>, Invalid> {
        if let Some((_, command, failure)) = APK_VERBS.iter().find(|(verb, ..)| *verb == self.verb)
        {
            let packages = self.packages();
            check_apk_packages(&packages)?;
            let arguments = [&[*command, "--interactive=no", "--"], &packages[..]].concat();
            return Ok(run("apk", arguments, failure));
        }
        match (self.verb, self.arguments) {
            ("UPGRADE", "") => {
                let arguments = vec!["upgrade", "--interactive=no"];
                Ok(run("apk", arguments, "system upgrade failed"))
            }
            ("SYNC", "") => Ok(run("apk", vec!["update"], "repository update failed")),
            ("ADDREPO", line) => {
                apk_repository(line).map(|new| Action::AddApkRepository(new, None))
            }
            ("REMOVEREPO", line) => apk_repository(line).map(Action::RemoveApkRepository),
            ("APK_ADDREPO", _) => self.add_apk_repository(),
            ("APK_ADDKEY", _) => match self.packages()[..] {
                [name, file] => Key::decode(name, file).map(Action::AddApkKey),
                _ => Err(Invalid("expected: APK_ADDKEY <filename> <base64-content>")),
            },
            _ if self.is_xbps_only() => Err(NOT_FOR_APK),
            _ => Err(UNKNOWN),
        }
    }

    fn add_apk_repository(&self) -> Result<Action<'a>, Invalid> {
        let words = self.packages();
        let (format, url, key) = match words[..] {
            [format, url] => (format, url, None),
            [format, url, name, file] => (format, url, Some((name, file))),
            _ => {
                return Err(Invalid(
                    "expected: APK_ADDREPO <v2|v3> <url> [<filename> <base64-content>]",
                ));
            }
        };
        let format = Format::parse(format).ok_or(Invalid("repository format must be v2 or v3"))?;
        let repository = Repository::new(format, url)?;
        let key = key
            .map(|(name, file)| Key::decode(name, file))
            .transpose()?;
        Ok(Action::AddApkRepository(repository, key))
    }

    fn is_xbps_only(&self) -> bool {
        let others = [
            "VKPURGE",
            "ALTERNATIVE",
            "SYNC_TRUST",
            "ENABLEREPO",
            "DISABLEREPO",
        ];
        let mut verbs = XBPS_VERBS.iter().chain(&XBPS_TASKS);
        verbs.any(|entry| entry.0 == self.verb) || others.contains(&self.verb)
    }

    fn review(&self, backend: Backend, plan: &'a str) -> Result<Reviewed<'a>, Invalid> {
        let packages = self.packages();
        let is_option = |name: &&str| name.starts_with('-');
        if plan.is_empty() || plan == "empty" || packages.iter().any(is_option) {
            return Err(Invalid(
                "no verifiable reviewed changes or invalid package name",
            ));
        }
        let (program, options) = match backend {
            Backend::Xbps => self.reviewed_xbps(&packages)?,
            Backend::Apk => ("apk", self.reviewed_apk(&packages)?),
        };
        Ok(Reviewed {
            program,
            options,
            packages,
            plan,
            is_apk_removal: backend == Backend::Apk && self.verb == "REMOVE",
        })
    }

    fn reviewed_xbps(&self, packages: &[&str]) -> Result<(&'static str, Vec<&'a str>), Invalid> {
        match self.verb {
            "UPGRADE" => return Ok(("xbps-install", vec!["-u"])),
            "REMOVE_ORPHANS" => return Ok(("xbps-remove", vec!["-o"])),
            _ => {}
        }
        let is_verb = |entry: &&PackageVerb| entry.0 == self.verb;
        let (_, name, options, _) = XBPS_VERBS
            .iter()
            .find(is_verb)
            .filter(|_| REVIEWED_XBPS_VERBS.contains(&self.verb))
            .ok_or(Invalid("unsupported reviewed command"))?;
        if packages.is_empty() {
            return Err(Invalid("no packages specified"));
        }
        Ok((*name, [*options, &["--"]].concat()))
    }

    fn reviewed_apk(&self, packages: &[&str]) -> Result<Vec<&'a str>, Invalid> {
        let command: &[&str] = match self.verb {
            "UPGRADE" => &["--no-self-upgrade", "upgrade"],
            "UPDATE" => &["--no-self-upgrade", "upgrade", "--"],
            "INSTALL" => &["add", "--"],
            "REMOVE" => &["del", "--"],
            _ => return Err(Invalid("unsupported reviewed command")),
        };
        if self.verb != "UPGRADE" || !packages.is_empty() {
            check_apk_packages(packages)?;
        }
        Ok([&REVIEWED_APK_OPTIONS[..], command].concat())
    }
}

fn run<'a>(name: &'static str, arguments: Vec<&'a str>, failure: &'static str) -> Action<'a> {
    Action::Run(Program {
        name,
        arguments,
        failure,
    })
}

fn apk_repository(line: &str) -> Result<Repository<'_>, Invalid> {
    Repository::parse(line).ok_or(Invalid(
        "expected a repository URL, optionally prefixed with v3",
    ))
}

/// APK would also take package files.
fn check_apk_packages(names: &[&str]) -> Result<(), Invalid> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"+_.-".contains(&b);
    let is_name = |name: &&str| {
        !name.starts_with('-')
            && ![".", ".."].contains(name)
            && !name.ends_with(".apk")
            && name.bytes().all(is_plain)
    };
    if names.is_empty() {
        return Err(Invalid("no packages specified"));
    }
    let are_names = names.iter().all(is_name);
    are_names
        .then_some(())
        .ok_or(Invalid("invalid APK package name"))
}
