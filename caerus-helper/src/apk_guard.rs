//! APK may change world constraints without asking an interactive question
//! when the solver has no package rows. Its pre-commit hook must see a
//! one-use approval before allowing even that write.
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) struct Guard {
    token: String,
    hook: PathBuf,
    approval: PathBuf,
}

impl Guard {
    pub(super) fn install(cmd: &mut Command) -> io::Result<Self> {
        // Respect installations that have explicitly disabled package
        // scripts/hooks or selected another root. Such a transaction cannot
        // be verified using this system installation's pre-commit hook.
        let config = match fs::read_to_string("/etc/apk/config") {
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::read_to_string("/lib/apk/config"),
            result => result,
        };
        let config = match config {
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            result => result?,
        };
        for line in config.lines() {
            let option = line.split('#').next().unwrap_or("").trim();
            if matches!(
                option.split_whitespace().next(),
                Some(
                    "root"
                        | "initramfs-diskless-boot"
                        | "no-scripts"
                        | "no-commit-hooks"
                        | "rdepends"
                        | "force-broken-world"
                )
            ) || (matches!(
                option.split_whitespace().next(),
                Some("scripts" | "commit-hooks")
            ) && !matches!(option, "scripts yes" | "commit-hooks yes"))
            {
                return Err(io::Error::other("APK configuration prevents verifying the transaction with the system pre-commit hook"));
            }
        }
        let mut random = [0; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let token = format!("{:032x}", u128::from_ne_bytes(random));
        let dir = Path::new("/etc/apk/commit_hooks.d");
        fs::create_dir_all(dir)?;
        let stem = format!("caerus-{token}");
        let staging = dir.join(format!(".{stem}.tmp"));
        let guard = Self {
            hook: dir.join(&stem),
            approval: dir.join(format!(".{stem}.approved")),
            token,
        };
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o755)
            .open(&staging)?;
        // Other APK processes ignore this hook, including after an unclean
        // shutdown. Only its own transaction receives the random token.
        let result = writeln!(file, "#!/bin/sh\n[ \"$1\" = pre-commit ] && [ \"${{CAERUS_REVIEW_ID-}}\" = {} ] || exit 0\nexec /bin/rm -- {}", guard.token, guard.approval.display()).and_then(|()| {
            drop(file);
            fs::hard_link(&staging, &guard.hook)
        });
        let cleanup = fs::remove_file(staging);
        result?;
        cleanup?;
        cmd.env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("CAERUS_REVIEW_ID", &guard.token)
            .args(["--preserve-env", "--scripts=yes", "--commit-hooks=yes"]);
        Ok(guard)
    }

    pub(super) fn approve(&self) -> io::Result<()> {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&self.approval)?;
        Ok(())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.hook);
        let _ = fs::remove_file(&self.approval);
    }
}
