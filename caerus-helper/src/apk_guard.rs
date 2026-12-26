// SPDX-License-Identifier: GPL-3.0-or-later
//! Holds APK back until a transaction was approved.
//!
//! APK changes `/etc/apk/world` without a question if no package is affected.
//! A hook that it runs before any change fails unless it finds, and removes,
//! our approval.
use crate::Error;
use crate::files::Temporary;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;

const HOOKS: &str = "/etc/apk/commit_hooks.d";
const CONFIGS: [&str; 2] = ["/etc/apk/config", "/lib/apk/config"];
const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const TOKEN: &str = "CAERUS_REVIEW_ID";
/// Options with which APK may skip the hook or change something else.
const UNSAFE_OPTIONS: [&str; 6] = [
    "root",
    "initramfs-diskless-boot",
    "no-scripts",
    "no-commit-hooks",
    "rdepends",
    "force-broken-world",
];

/// The hook and its approval, both removed at the end.
pub struct Guard {
    token: String,
    _hook: Temporary,
    approval: Temporary,
}

impl Guard {
    pub fn install() -> Result<Self, Error> {
        if !is_config_safe(&read_config()?) {
            return Err(Error::Failed(
                "APK configuration prevents verifying the transaction with the system pre-commit hook",
            ));
        }
        let folder = Path::new(HOOKS);
        fs::create_dir_all(folder).map_err(Error::file(folder))?;
        let token = new_token()?;
        let name = format!("caerus-{token}");
        let approval = folder.join(format!(".{name}.approved"));
        let text = hook(&token, &approval);
        // Under its final name only when it is complete.
        let staged = Temporary::new(folder.join(format!(".{name}.tmp")));
        write_new(staged.path(), 0o755, &text)?;
        let path = folder.join(name);
        fs::hard_link(staged.path(), &path).map_err(Error::file(&path))?;
        Ok(Self {
            token,
            _hook: Temporary::new(path),
            approval: Temporary::new(approval),
        })
    }

    /// Tells the hook that this is the transaction to watch.
    pub fn prepare(&self, command: &mut Command) {
        command
            .env_clear()
            .env("PATH", PATH)
            .env(TOKEN, &self.token);
    }

    pub fn approve(&self) -> Result<(), Error> {
        write_new(self.approval.path(), 0o600, "")
    }
}

/// Other transactions, which have no token, are none of its business, also if
/// it is left behind by a crash.
pub fn hook(token: &str, approval: &Path) -> String {
    let approval = approval.display();
    format!(
        "#!/bin/sh\n\
         [ \"$1\" = pre-commit ] && [ \"${{{TOKEN}-}}\" = {token} ] || exit 0\n\
         exec /bin/rm -- {approval}\n"
    )
}

pub fn is_config_safe(config: &str) -> bool {
    config.lines().all(|line| {
        let option = line.split('#').next().unwrap_or("").trim();
        match option.split_whitespace().next() {
            Some("scripts" | "commit-hooks") => {
                ["scripts yes", "commit-hooks yes"].contains(&option)
            }
            Some(name) => !UNSAFE_OPTIONS.contains(&name),
            None => true,
        }
    })
}

/// The first configuration that exists is the only one APK reads.
fn read_config() -> Result<String, Error> {
    for path in CONFIGS {
        match fs::read_to_string(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            text => return text.map_err(Error::file(path)),
        }
    }
    Ok(String::new())
}

fn new_token() -> io::Result<String> {
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(format!("{:032x}", u128::from_ne_bytes(random)))
}

fn write_new(path: &Path, mode: u32, text: &str) -> Result<(), Error> {
    let mut options = OpenOptions::new();
    let file = options.write(true).create_new(true).mode(mode).open(path);
    let written = file.and_then(|mut file| file.write_all(text.as_bytes()));
    written.map_err(Error::file(path))
}
