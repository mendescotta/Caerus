//! Compare the package manager's own pending transaction at its confirmation
//! prompt. The process that computed this plan also commits it.
use super::{apk_argv_for, argv_for, progress, Backend};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

fn xbps_heading(line: &str) -> Option<(&str, usize)> {
    let (count, rest) = line.split_once(' ')?;
    let count = count.parse().ok()?;
    let (_, action) = rest.split_once(' ')?;
    Some((
        match action {
            "will be installed:" => "install",
            "will be updated:" => "update",
            "will be configured:" => "configure",
            "will be removed:" => "remove",
            "will be downloaded:" => "download",
            "are on hold:" => "hold",
            _ => return None,
        },
        count,
    ))
}

fn apk_heading(line: &str) -> Option<&str> {
    Some(match line {
        "The following packages will be REMOVED:" => "remove",
        "The following packages will be DOWNGRADED:"
        | "The following packages will be upgraded:" => "update",
        "The following NEW packages will be installed:" => "install",
        "The following packages will be reinstalled:" => "reinstall",
        _ => return None,
    })
}

fn read_apk_world() -> Result<String, String> {
    match std::fs::symlink_metadata("/lib/apk/db-uvol/world") {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err("cannot verify an additional APK world layer".into()),
    }
    std::fs::read_to_string("/etc/apk/world")
        .map_err(|e| format!("could not read APK world to verify the removal: {e}"))
}

fn apk_world_removal_matches(world: &str, requested: &[&str], summary: &str) -> bool {
    if summary.contains("not removed due to") {
        return false;
    }
    let removed: BTreeSet<_> = summary
        .lines()
        .map(str::trim)
        .skip_while(|line| apk_heading(line) != Some("remove"))
        .skip(1)
        .filter(|line| !line.is_empty())
        .map_while(|line| line.split_once(" (").map(|(name, _)| name))
        .collect();
    // apk del without --rdepends deletes world dependencies by exact
    // requested name, including negated, tagged and versioned constraints.
    world.split_ascii_whitespace().all(|dep| {
        let name = dep.strip_prefix('!').unwrap_or(dep);
        let name = name.split(['@', '<', '>', '=', '~']).next().unwrap_or("");
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+_.-:".contains(&b))
            && (!requested.contains(&name) || removed.contains(name))
    })
}

fn matches_summary(backend: Backend, expected: &str, summary: &str) -> bool {
    let mut remaining: BTreeSet<&str> = expected.split(',').collect();
    if remaining.contains("") {
        return false;
    }
    let mut action = "";
    let mut count = 0;
    for line in summary.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if backend == Backend::Xbps {
            if let Some((next, n)) = xbps_heading(line) {
                if count != 0 {
                    return false;
                }
                action = next;
                count = n;
                continue;
            }
            if count == 0 {
                // Arbitrary package messages follow the complete native summary.
                if line.starts_with("[*]") && line.ends_with(" message:") {
                    break;
                }
                if line.chars().next().is_some_and(|c| c.is_ascii_digit())
                    && line.contains(" package")
                {
                    return false;
                }
                continue;
            }
            count -= 1;
            // Download rows describe the same installs/updates a second time.
            if action == "download" {
                continue;
            }
        } else if let Some(next) = apk_heading(line) {
            action = next;
            continue;
        } else if line.starts_with("The following") {
            if line == "The following packages are no longer available from a repository:" {
                action = "";
                continue;
            }
            return false;
        } else if line.starts_with("After this operation,") || line.starts_with("Need to download ")
        {
            action = "";
            continue;
        } else if action.is_empty() {
            continue;
        }
        let pkgver = if let Some((name, versions)) = line.split_once(" (") {
            let Some(versions) = versions.strip_suffix(')') else {
                return false;
            };
            let version = versions
                .rsplit_once(" -> ")
                .map_or(versions, |(_, new)| new);
            format!("{name}-{version}")
        } else {
            if backend == Backend::Apk {
                return false;
            }
            line.to_owned()
        };
        if !remaining.remove(format!("{pkgver}:{action}").as_str()) {
            // XBPS groups reinstalls with installs in its interactive summary.
            // Its dry-run output distinguishes them and was checked separately.
            if backend != Backend::Xbps
                || action != "install"
                || !remaining.remove(format!("{pkgver}:reinstall").as_str())
            {
                return false;
            }
        }
    }
    remaining.is_empty() && count == 0
}

pub(super) fn run(
    backend: Backend,
    verb: &str,
    pkgs: &[String],
    expected: &str,
) -> Result<(), String> {
    if expected == "empty"
        || expected.is_empty()
        || pkgs.iter().any(|name| {
            name.starts_with('-')
                || (backend == Backend::Apk && !super::valid_apk_package_name(name))
        })
    {
        return Err("no verifiable reviewed changes or invalid package name".into());
    }
    let base: &[&str] = match (backend, verb) {
        (Backend::Xbps, "UPGRADE") => &["xbps-install", "-u"],
        (Backend::Xbps, "REMOVE_ORPHANS") => &["xbps-remove", "-o"],
        (Backend::Apk, "UPGRADE") => &["apk", "upgrade"],
        (Backend::Xbps, _) => argv_for(verb)
            .filter(|_| {
                matches!(
                    verb,
                    "INSTALL" | "REMOVE" | "REINSTALL" | "PURGE" | "UPDATE"
                )
            })
            .ok_or("unsupported reviewed command")?,
        (Backend::Apk, _) => apk_argv_for(verb).ok_or("unsupported reviewed command")?,
        _ => return Err("unknown package manager".into()),
    };
    let args: Vec<_> = base[1..]
        .iter()
        .copied()
        .filter(|s| !matches!(*s, "-y" | "--interactive=no"))
        .chain(pkgs.iter().map(String::as_str))
        .collect();
    execute(backend, base[0], &args, expected)
}

fn execute(backend: Backend, program: &str, args: &[&str], expected: &str) -> Result<(), String> {
    let err = |e: std::io::Error| e.to_string();
    let (output, writer) = UnixStream::pair().map_err(err)?;
    output
        .set_read_timeout(Some(Duration::from_secs(60)))
        .map_err(err)?;
    if backend == Backend::Apk && args.first() == Some(&"del") && args.get(1) != Some(&"--") {
        return Err("cannot verify APK removal arguments".into());
    }
    let world_before = (backend == Backend::Apk && args.first() == Some(&"del"))
        .then(read_apk_world)
        .transpose()?;
    let mut cmd = Command::new(program);
    let guard = if backend == Backend::Apk {
        cmd.args(["--interactive=yes", "--verbose", "--no-progress"]);
        if args.first() == Some(&"upgrade") {
            cmd.arg("--no-self-upgrade");
        }
        Some(super::apk_guard::Guard::install(&mut cmd).map_err(err)?)
    } else {
        None
    };
    // APK treats an EOF as yes. The feeder explicitly rejects on EOF even
    // if this helper terminates while the package manager awaits consent.
    let mut feeder = Command::new("/bin/sh").args(["-c", "if IFS= read -r answer && [ \"$answer\" = y ]; then printf 'y\\n'; else printf 'n\\n'; fi"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(err)?;
    let mut decision = feeder.stdin.take();
    let child = cmd
        .args(args)
        .env("LC_ALL", "C")
        .stdin(feeder.stdout.take().unwrap())
        .stdout(OwnedFd::from(writer.try_clone().map_err(err)?))
        .stderr(OwnedFd::from(writer))
        .spawn();
    drop(cmd);
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            drop(decision);
            let _ = feeder.wait();
            return Err(e.to_string());
        }
    };
    let mut accepted = false;
    let result = (|| {
        let mut reader = BufReader::new(output);
        let mut line = Vec::new();
        let mut summary = String::new();
        let prompt: &[u8] = if backend == Backend::Apk {
            b"Do you want to continue [Y/n]? "
        } else {
            b"Do you want to continue? [Y/n] "
        };
        while !accepted {
            let buf = reader.fill_buf().map_err(err)?;
            if buf.is_empty() {
                return Err("transaction ended before confirming the reviewed changes".to_owned());
            }
            let consumed = buf
                .iter()
                .position(|&b| b == b'\n')
                .map_or(buf.len(), |n| n + 1);
            line.extend_from_slice(&buf[..consumed]);
            reader.consume(consumed);
            if line.len() + summary.len() > 8 * 1024 * 1024 {
                return Err("transaction summary is too large to verify".into());
            }
            if line.ends_with(b"\n") {
                let text = std::str::from_utf8(&line).map_err(|_| "invalid transaction summary")?;
                summary.push_str(text);
                println!("LOG {}", text.trim_end());
                line.clear();
            } else if line == prompt {
                if !matches_summary(backend, expected, &summary) {
                    return Err("transaction differs from the review; review the new plan".into());
                }
                if let Some(world_before) = &world_before {
                    // APK has loaded world and holds the database lock at this
                    // prompt. Verify its input and rule out any requested world
                    // removal without a corresponding actual package removal.
                    if read_apk_world()? != *world_before
                        || !apk_world_removal_matches(world_before, &args[2..], &summary)
                    {
                        return Err(
                            "APK would also change world constraints that were not reviewed".into(),
                        );
                    }
                }
                if backend == Backend::Xbps {
                    // The running process holds the pkgdb lock. Check the
                    // install/reinstall distinction its display combines.
                    let dry = Command::new(program)
                        .arg("-n")
                        .args(args)
                        .env("LC_ALL", "C")
                        .stdin(Stdio::null())
                        .output()
                        .map_err(err)?;
                    if !dry.status.success()
                        || !super::same_plan(expected, &String::from_utf8_lossy(&dry.stdout))
                    {
                        return Err("transaction differs from the review".into());
                    }
                }
                if let Some(guard) = &guard {
                    guard.approve().map_err(err)?;
                }
                decision.take().unwrap().write_all(b"y\n").map_err(err)?;
                accepted = true;
            }
        }
        reader.get_ref().set_read_timeout(None).map_err(err)?;
        super::for_each_line_lossy(reader, |line| {
            println!("LOG {line}");
            if let Some(event) = progress::observe(&line) {
                super::reply(&event.encode());
            }
            true
        });
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    drop(decision);
    let _ = feeder.wait();
    let status = child.wait().map_err(err)?;
    result?;
    if !status.success() {
        return Err(format!(
            "package manager exited with {status}; reload and review the remaining changes"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires xbps-create, xbps-rindex and xbps-install; uses an isolated package root"]
    fn real_xbps_checks_and_commits_the_same_transaction() {
        let fixture = super::super::tests::RepoFixture::new();
        let dir = fixture.etc();
        let root = dir.join("root");
        let files = dir.join("files");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&files).unwrap();
        std::fs::write(files.join("caerus-review-test"), "fixture").unwrap();
        assert!(Command::new("xbps-create")
            .current_dir(&dir)
            .args([
                "-A",
                "noarch",
                "-n",
                "caerus-review-test-1_1",
                "-s",
                "fixture",
                "files"
            ])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("xbps-rindex")
            .current_dir(&dir)
            .args(["-a", "caerus-review-test-1_1.noarch.xbps"])
            .status()
            .unwrap()
            .success());
        let args = [
            "-r",
            root.to_str().unwrap(),
            "-i",
            "--repository",
            dir.to_str().unwrap(),
            "--",
            "caerus-review-test",
        ];
        assert!(execute(
            Backend::Xbps,
            "xbps-install",
            &args,
            "caerus-review-test-2_1:install"
        )
        .is_err());
        assert!(!root.join("caerus-review-test").exists());
        execute(
            Backend::Xbps,
            "xbps-install",
            &args,
            "caerus-review-test-1_1:install",
        )
        .unwrap();
        assert!(root.join("caerus-review-test").is_file());
    }

    #[test]
    fn identical_apk_package_rows_do_not_approve_an_extra_world_removal() {
        let summary = "The following packages will be REMOVED:\n  a (2-r0)\n";
        let requested = ["a", "dependency"];
        assert!(matches_summary(Backend::Apk, "a-2-r0:remove", summary));
        assert!(apk_world_removal_matches(
            "a@testing=2-r0\ncmd:other\n",
            &requested,
            summary
        ));
        assert!(!apk_world_removal_matches(
            "a@testing=2-r0\n!dependency\ncmd:other\n",
            &requested,
            summary
        ));
    }

    #[test]
    fn actual_transaction_must_match_every_reviewed_row() {
        let xbps = "1 package will be downloaded:\n  a-2_1\n1 package will be updated:\n  a (1_1 -> 2_1)\n1 package will be removed:\n  b-1_1\n";
        assert!(matches_summary(
            Backend::Xbps,
            "a-2_1:update,b-1_1:remove",
            xbps
        ));
        assert!(!matches_summary(Backend::Xbps, "a-2_1:update", xbps));
        let apk = "The following NEW packages will be installed:\n  a (2-r0)\nThe following packages will be upgraded:\n  b (1-r0 -> 2-r0)\n";
        assert!(matches_summary(
            Backend::Apk,
            "a-2-r0:install,b-2-r0:update",
            apk
        ));
        assert!(!matches_summary(
            Backend::Apk,
            "a-2-r0:install,b-1-r0:update",
            apk
        ));
    }
}
