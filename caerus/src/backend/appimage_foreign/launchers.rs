// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading and changing the launchers and handlers of other programs.
use std::path::Path;

/// The absolute program a launcher starts (from `Exec=`, else `TryExec=`).
pub(super) fn launcher_program(contents: &str) -> Option<String> {
    let exec =
        main_group_value(contents, "Exec").and_then(|value| exec_program(&unescape_value(&value)));
    let try_exec = main_group_value(contents, "TryExec").map(|value| unescape_value(&value));
    [exec, try_exec]
        .into_iter()
        .flatten()
        .find(|program| Path::new(program).is_absolute())
}

/// Whether `path` names `old` (a resolved path), even after `old` has been
/// moved away: its folder is resolved instead of the file.
pub(super) fn leads_to(path: &Path, old: &Path) -> bool {
    path == old
        || path.canonicalize().ok().as_deref() == Some(old)
        || match (path.parent().map(Path::canonicalize), path.file_name()) {
            (Some(Ok(dir)), Some(name)) => dir.join(name) == old,
            _ => false,
        }
}

/// `NoDisplay=true` or `Hidden=true`: not shown in menus.
pub(super) fn is_hidden(contents: &str) -> bool {
    ["NoDisplay", "Hidden"]
        .iter()
        .any(|key| main_group_value(contents, key).is_some_and(|v| v.trim() == "true"))
}

/// The program the hidden launcher `handler` names that leads to `old`,
/// read while `old` is still there: the program can be a link to it from
/// a folder the scan does not look in, which stops leading anywhere once
/// `old` is moved.
pub(super) fn handler_program(handler: &Path, old: &Path) -> Result<String, String> {
    let contents = std::fs::read_to_string(handler)
        .map_err(|e| format!("could not read {}: {e}", handler.display()))?;
    launcher_program(&contents)
        .filter(|p| leads_to(Path::new(p), old))
        .ok_or_else(|| {
            format!(
                "left {} alone: it no longer starts {}",
                handler.display(),
                old.display()
            )
        })
}

/// Points the hidden launcher `handler`, which started `program` (from
/// `handler_program`), at `new`: its `Exec=` and `TryExec=` lines name the
/// new file instead. Written to a file beside it and renamed over it.
pub(super) fn repoint_handler(handler: &Path, program: &str, new: &Path) -> Result<(), String> {
    let contents = std::fs::read_to_string(handler)
        .map_err(|e| format!("could not read {}: {e}", handler.display()))?;
    if launcher_program(&contents).as_deref() != Some(program) {
        return Err(format!(
            "left {} alone: it no longer starts {program}",
            handler.display()
        ));
    }
    // Inside double quotes only `"`, `` ` ``, `$` and `\` need escaping;
    // unquoted, the desktop-entry spec reserves more.
    let quoted = contents.contains(&format!("\"{program}\""));
    let reserved: &[char] = if quoted {
        &['"', '`', '$', '\\', '\n']
    } else {
        &[
            '"', '`', '$', '\\', '\n', ' ', '\t', '\'', '>', '<', '~', '|', '&', ';', '*', '?',
            '#', '(', ')',
        ]
    };
    let new_text = new.to_str().filter(|n| !n.contains(reserved));
    let Some(new_text) = new_text else {
        return Err(format!(
            "left {} alone: {} needs quoting",
            handler.display(),
            new.display()
        ));
    };
    let mut changed = false;
    let rewritten: Vec<String> = contents
        .lines()
        .map(|line| {
            let rewritten = line.split_once('=').and_then(|(key, value)| {
                matches!(key.trim(), "Exec" | "TryExec")
                    .then(|| replace_program(value, program, new_text))
                    .flatten()
                    .map(|value| format!("{key}={value}"))
            });
            changed |= rewritten.is_some();
            rewritten.unwrap_or_else(|| line.to_string())
        })
        .collect();
    if !changed {
        return Err(format!(
            "left {} alone: its Exec line could not be rewritten",
            handler.display()
        ));
    }
    let mut text = rewritten.join("\n");
    text.push('\n');
    let name = handler
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("entry");
    let temp = handler.with_file_name(format!(".{name}.caerus-{}", std::process::id()));
    // The new file keeps the handler's permissions (some are executable,
    // which file managers ask for before trusting a launcher).
    let permissions = std::fs::metadata(handler)
        .map_err(|e| format!("could not read {}: {e}", handler.display()))?
        .permissions();
    std::fs::write(&temp, text)
        .and_then(|()| std::fs::set_permissions(&temp, permissions))
        .and_then(|()| std::fs::rename(&temp, handler))
        .map_err(|e| {
            // A left-over file only takes space.
            let _ = std::fs::remove_file(&temp);
            format!("could not update {}: {e}", handler.display())
        })
}

/// `value` (an `Exec=` or `TryExec=` value) with its first whole argument
/// that is `program`, bare or in double quotes, replaced by `new`: that is
/// the program it starts, since `env` options and `NAME=value` assignments
/// before it are not whole arguments equal to an absolute path. Later
/// arguments that contain the same text (`--profile=/a/app-profile`, or
/// `/a/app` passed again) stay as they are.
pub(super) fn replace_program(value: &str, program: &str, new: &str) -> Option<String> {
    let at_start = |i: usize| {
        value[..i]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace)
    };
    let at_end = |i: usize| value[i..].chars().next().is_none_or(char::is_whitespace);
    value.match_indices(program).find_map(|(start, _)| {
        let end = start + program.len();
        let whole = (at_start(start) && at_end(end))
            || (start > 0
                && value[..start].ends_with('"')
                && at_start(start - 1)
                && value[end..].starts_with('"')
                && at_end(end + 1));
        whole.then(|| format!("{}{new}{}", &value[..start], &value[end..]))
    })
}

/// A key's raw value in the `[Desktop Entry]` group (not localized).
pub(super) fn main_group_value(contents: &str, key: &str) -> Option<String> {
    let mut in_main = false;
    for line in contents.lines() {
        let line = line.trim_start();
        if line.starts_with('[') {
            in_main = line.trim_end() == "[Desktop Entry]";
            continue;
        }
        if !in_main || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim_end() == key {
                return Some(v.trim_start().to_string());
            }
        }
    }
    None
}

/// Undoes the desktop-entry string escapes (`\s`, `\n`, `\t`, `\r`, `\\`).
pub(super) fn unescape_value(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Splits an `Exec=` value (string escapes already undone) into arguments,
/// following its quoting rules.
fn exec_args(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                started = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => current.extend(chars.next()),
                        other => current.push(other),
                    }
                }
            }
            ' ' | '\t' => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            other => {
                started = true;
                current.push(other);
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

/// The program an `Exec=` line starts, looking through `env` and its
/// `NAME=value` assignments (Gear Lever writes `env DESKTOPINTEGRATION=1
/// /path/App.appimage %F`).
pub(super) fn exec_program(exec: &str) -> Option<String> {
    let args = exec_args(exec);
    let mut rest = args.iter().peekable();
    if rest
        .peek()
        .is_some_and(|first| matches!(first.as_str(), "env" | "/usr/bin/env" | "/bin/env"))
    {
        rest.next();
        while let Some(arg) = rest.peek() {
            if arg.as_str() == "--" {
                rest.next();
                break;
            }
            if matches!(arg.as_str(), "-u" | "--unset" | "-C" | "--chdir") {
                // These take the next argument as their value.
                rest.next();
                rest.next();
            } else if arg.starts_with('-') || (arg.contains('=') && !arg.starts_with('/')) {
                rest.next();
            } else {
                break;
            }
        }
    }
    rest.next().cloned()
}

/// Whether a `mimeapps.list` text names `launcher` (a file name).
pub(super) fn names_launcher(mimeapps: &str, launcher: &str) -> bool {
    mimeapps.lines().any(|line| {
        line.split_once('=')
            .is_some_and(|(_, values)| values.split(';').any(|value| value.trim() == launcher))
    })
}
