// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-AppImage launch options: extra command-line arguments and
//! environment variables, stored in the app's desktop entry (the
//! `X-Caerus-LaunchArgs`/`X-Caerus-LaunchEnv` keys) and written into every
//! `Exec=` line as
//! `env NAME=value ... <appimage> <arguments> <original field codes>`.
//! Everything here is pure string work so it can be tested without a
//! desktop session.

use crate::backend::appimage_desktop::exec_argument;

const MAX_TEXT: usize = 4096;
const MAX_NAME: usize = 256;
const MAX_ENV: usize = 64;

pub const ARGS_KEY: &str = "X-Caerus-LaunchArgs";
pub const ENV_KEY: &str = "X-Caerus-LaunchEnv";

/// What to add to an AppImage's command line. `args` is free text split
/// shell-style at launch composition time (see `split_arguments`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub args: String,
    pub env: Vec<(String, String)>,
}

fn has_line_break_or_nul(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
}

/// `[A-Za-z_][A-Za-z0-9_]*`
pub fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Splits `text` into arguments the way a shell would, without expanding
/// anything: unquoted whitespace separates, `'…'` is literal, `"…"` honours
/// `\"` and `\\`, and a backslash outside quotes escapes the next character.
pub fn split_arguments(text: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => current.push(c),
                        None => return Err("unclosed ' in the arguments".into()),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\')) => current.push(c),
                            Some(c) => {
                                current.push('\\');
                                current.push(c);
                            }
                            None => return Err("unclosed \" in the arguments".into()),
                        },
                        Some(c) => current.push(c),
                        None => return Err("unclosed \" in the arguments".into()),
                    }
                }
            }
            '\\' => {
                started = true;
                match chars.next() {
                    Some(c) => current.push(c),
                    None => return Err("the arguments end with a lone backslash".into()),
                }
            }
            c => {
                started = true;
                current.push(c);
            }
        }
    }
    if started {
        args.push(current);
    }
    Ok(args)
}

/// Whether `args` holds no argument. Judged as `split_arguments` does: only
/// space and tab separate, so other Unicode whitespace (U+00A0, ...) is an
/// argument.
pub fn args_blank(args: &str) -> bool {
    args.trim_matches([' ', '\t']).is_empty()
}

impl LaunchOptions {
    pub fn is_empty(&self) -> bool {
        args_blank(&self.args) && self.env.is_empty()
    }

    /// Checks the options and returns them with the arguments trimmed.
    pub fn validated(&self) -> Result<Self, String> {
        // Judged as typed: trimming first would hide a trailing line break
        // or break an escaped trailing space.
        let args = self.args.clone();
        if has_line_break_or_nul(&args) {
            return Err("the arguments must not contain NUL or line breaks".into());
        }
        if args.len() > MAX_TEXT {
            return Err(format!("the arguments are longer than {MAX_TEXT} bytes"));
        }
        split_arguments(&args)?;
        if self.env.len() > MAX_ENV {
            return Err(format!("at most {MAX_ENV} environment variables"));
        }
        let mut seen = std::collections::HashSet::new();
        for (name, value) in &self.env {
            if !valid_env_name(name) || name.len() > MAX_NAME {
                return Err(format!(
                    "\"{name}\" is not a valid variable name (letters, digits and \
                     underscores, not starting with a digit)"
                ));
            }
            if has_line_break_or_nul(value) {
                return Err(format!(
                    "the value of {name} must not contain NUL or line breaks"
                ));
            }
            if value.len() > MAX_TEXT {
                return Err(format!(
                    "the value of {name} is longer than {MAX_TEXT} bytes"
                ));
            }
            if !seen.insert(name.as_str()) {
                return Err(format!("{name} is set twice"));
            }
        }
        Ok(Self {
            args,
            env: self.env.clone(),
        })
    }
}

/// `env`, the assignments, the quoted AppImage path, the quoted arguments,
/// then `tail` (tokens kept verbatim: field codes such as `%U`).
pub fn compose_exec(
    appimage_path: &str,
    options: &LaunchOptions,
    tail: &[String],
) -> Result<String, String> {
    let options = options.validated()?;
    let mut parts = Vec::new();
    if !options.env.is_empty() {
        parts.push("env".to_string());
        parts.extend(
            options
                .env
                .iter()
                .map(|(name, value)| exec_argument(&format!("{name}={value}"))),
        );
    }
    parts.push(exec_argument(appimage_path));
    parts.extend(
        split_arguments(&options.args)?
            .iter()
            .map(|a| exec_argument(a)),
    );
    parts.extend(tail.iter().cloned());
    Ok(parts.join(" "))
}

// --- storage in the desktop entry ---

fn escape_value(text: &str, list_item: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &ch) in chars.iter().enumerate() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            ';' if list_item => out.push_str("\\;"),
            ' ' if i == 0 || i + 1 == chars.len() => out.push_str("\\s"),
            c => out.push(c),
        }
    }
    out
}

fn unescape_value(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') | None => out.push('\\'),
            Some('s') => out.push(' '),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(';') => out.push(';'),
            Some(c) => {
                out.push('\\');
                out.push(c);
            }
        }
    }
    out
}

pub fn encode_args(options: &LaunchOptions) -> String {
    escape_value(&options.args, false)
}

/// A desktop-entry string list: `NAME=value` items separated by `;`.
pub fn encode_env(options: &LaunchOptions) -> String {
    options
        .env
        .iter()
        .map(|(name, value)| format!("{};", escape_value(&format!("{name}={value}"), true)))
        .collect()
}

/// Reads the stored keys back. Hand-edited garbage that would not pass
/// validation yields no options rather than a launcher that cannot be built.
pub fn decode(args: Option<&str>, env: Option<&str>) -> LaunchOptions {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut chars = env.unwrap_or("").chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                current.push(ch);
                current.extend(chars.next());
            }
            ';' => items.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        items.push(current);
    }
    let env = items
        .iter()
        .filter(|item| !item.is_empty())
        .filter_map(|item| {
            let item = unescape_value(item);
            let (name, value) = item.split_once('=')?;
            Some((name.to_string(), value.to_string()))
        })
        .collect();
    let options = LaunchOptions {
        args: unescape_value(args.unwrap_or("")),
        env,
    };
    options.validated().unwrap_or_default()
}

// --- rewriting an existing entry ---

/// One whitespace-separated word of an `Exec` value.
struct Word {
    /// Unquoted text (`%%` read as `%`).
    value: String,
    /// Byte offset in the raw (still string-escaped) value where the word
    /// starts, so the rest of a line can be kept verbatim.
    start: usize,
}

/// The characters of a raw `Exec` string value after string-level
/// unescaping (`\\`, `\s`, `\n`, `\t`, `\r`), each with its byte offset in
/// the raw text.
fn unescaped_chars(raw: &str) -> Vec<(char, usize)> {
    let mut out = Vec::with_capacity(raw.len());
    let mut chars = raw.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch != '\\' {
            out.push((ch, at));
            continue;
        }
        let decoded = match chars.peek().map(|&(_, c)| c) {
            Some('\\') => '\\',
            Some('s') => ' ',
            Some('n') => '\n',
            Some('t') => '\t',
            Some('r') => '\r',
            _ => {
                out.push(('\\', at));
                continue;
            }
        };
        chars.next();
        out.push((decoded, at));
    }
    out
}

fn exec_words(raw: &str) -> Result<Vec<Word>, String> {
    let unclosed = || "an Exec line has an unclosed quote".to_string();
    let mut words = Vec::new();
    let mut unquoted = String::new();
    let mut start = None;
    let mut chars = unescaped_chars(raw).into_iter();
    while let Some((ch, at)) = chars.next() {
        match ch {
            ' ' | '\t' => {
                if let Some(start) = start.take() {
                    words.push(Word {
                        value: std::mem::take(&mut unquoted).replace("%%", "%"),
                        start,
                    });
                }
            }
            '"' => {
                start.get_or_insert(at);
                loop {
                    match chars.next().ok_or_else(unclosed)?.0 {
                        '"' => break,
                        '\\' => match chars.next().ok_or_else(unclosed)?.0 {
                            c @ ('"' | '`' | '$' | '\\') => unquoted.push(c),
                            c => {
                                unquoted.push('\\');
                                unquoted.push(c);
                            }
                        },
                        c => unquoted.push(c),
                    }
                }
            }
            c => {
                start.get_or_insert(at);
                unquoted.push(c);
            }
        }
    }
    if let Some(start) = start {
        words.push(Word {
            value: unquoted.replace("%%", "%"),
            start,
        });
    }
    Ok(words)
}

/// Rebuilds one `Exec` value for the new options: the `env` prefix, the
/// AppImage path and the old arguments are replaced by freshly encoded
/// ones; whatever follows them (field codes, an action's own flags) is kept
/// as the original encoded text, byte for byte.
fn rewrite_exec(
    value: &str,
    appimage_path: &str,
    old: &LaunchOptions,
    new: &LaunchOptions,
) -> Result<String, String> {
    let words = exec_words(value)?;
    let not_ours = || format!("an Exec line does not launch {appimage_path}");
    let at = words
        .iter()
        .position(|w| w.value == appimage_path)
        .ok_or_else(not_ours)?;
    let before = &words[..at];
    let plain_prefix = before.is_empty()
        || (before[0].value == "env"
            && before[1..].iter().all(|w| {
                w.value
                    .split_once('=')
                    .is_some_and(|(name, _)| valid_env_name(name))
            }));
    if !plain_prefix {
        return Err(not_ours());
    }
    let mut rest = &words[at + 1..];
    let old_args = split_arguments(&old.args).unwrap_or_default();
    if rest.len() >= old_args.len() && rest.iter().zip(&old_args).all(|(w, a)| &w.value == a) {
        rest = &rest[old_args.len()..];
    }
    let tail: Vec<String> = rest
        .first()
        .map(|w| value[w.start..].trim_end().to_string())
        .into_iter()
        .collect();
    compose_exec(appimage_path, new, &tail)
}

fn is_launcher_section(header: &str) -> bool {
    header == "[Desktop Entry]" || header.starts_with("[Desktop Action ")
}

/// Rewrites every `Exec=` line of the entry's `[Desktop Entry]` and
/// `[Desktop Action …]` sections for `new`, and stores `new` in the vendor
/// keys. Nothing else in `contents` changes. Fails (changing nothing) if an
/// `Exec=` line does not launch `appimage_path`.
pub fn apply_to_entry(
    contents: &str,
    appimage_path: &str,
    old: &LaunchOptions,
    new: &LaunchOptions,
) -> Result<String, String> {
    let new = new.validated()?;
    let mut lines: Vec<String> = Vec::new();
    let mut in_launcher = false;
    let mut in_main = false;
    let mut main_found = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_launcher = is_launcher_section(trimmed);
            in_main = trimmed == "[Desktop Entry]";
            main_found |= in_main;
            lines.push(line.to_string());
            continue;
        }
        if in_main {
            if let Some((key, _)) = trimmed.split_once('=') {
                if matches!(key.trim(), ARGS_KEY | ENV_KEY) {
                    continue;
                }
            }
        }
        if in_launcher {
            if let Some((key, value)) = trimmed.split_once('=') {
                if key.trim() == "Exec" {
                    let exec = rewrite_exec(value.trim(), appimage_path, old, &new)?;
                    lines.push(format!("Exec={exec}"));
                    continue;
                }
            }
        }
        lines.push(line.to_string());
    }
    if !main_found {
        return Err("the desktop entry has no [Desktop Entry] section".into());
    }
    let mut extra = Vec::new();
    if !args_blank(&new.args) {
        extra.push(format!("{ARGS_KEY}={}", encode_args(&new)));
    }
    if !new.env.is_empty() {
        extra.push(format!("{ENV_KEY}={}", encode_env(&new)));
    }
    if !extra.is_empty() {
        let start = lines
            .iter()
            .position(|l| l.trim() == "[Desktop Entry]")
            .map_or(0, |i| i + 1);
        let end = lines[start..]
            .iter()
            .position(|l| l.trim().starts_with('['))
            .map_or(lines.len(), |i| start + i);
        let at = lines[start..end]
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .map_or(start, |i| start + i + 1);
        for (i, line) in extra.into_iter().enumerate() {
            lines.insert(at + i, line);
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(args: &str, env: &[(&str, &str)]) -> LaunchOptions {
        LaunchOptions {
            args: args.into(),
            env: env
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn env_names_follow_the_identifier_rule() {
        for ok in ["A", "_x", "FOO_BAR9", "a1"] {
            assert!(valid_env_name(ok), "{ok}");
        }
        for bad in ["", "1A", "A-B", "A B", "A=", "ä", "A.B"] {
            assert!(!valid_env_name(bad), "{bad}");
        }
    }

    #[test]
    fn validation_rejects_bad_names_values_and_arguments() {
        assert!(opts("--x", &[("A", "b c")]).validated().is_ok());
        assert!(opts("", &[("1A", "b")]).validated().is_err());
        assert!(opts("", &[("A", "b\nc")]).validated().is_err());
        assert!(opts("", &[("A", "b\rc")]).validated().is_err());
        assert!(opts("", &[("A", "b\0c")]).validated().is_err());
        assert!(opts("--x\n--y", &[]).validated().is_err());
        assert!(opts("a\0b", &[]).validated().is_err());
        assert!(opts("--x 'oops", &[]).validated().is_err());
        assert!(opts("", &[("A", "1"), ("A", "2")]).validated().is_err());
        assert!(opts(&"x".repeat(MAX_TEXT + 1), &[]).validated().is_err());
        assert!(opts("--flag\r\n", &[]).validated().is_err());
        assert!(opts("--flag \n", &[]).validated().is_err());
        assert!(opts("foo\\ ", &[]).validated().is_ok());
        assert!(opts("  --x  ", &[]).validated().is_ok());
        assert_eq!(split_arguments("  --x  ").unwrap(), ["--x"]);
        assert_eq!(split_arguments("foo\\ ").unwrap(), ["foo "]);
    }

    #[test]
    fn unicode_whitespace_is_an_argument_not_blank() {
        assert!(args_blank("") && args_blank(" \t "));
        assert!(!args_blank("\u{a0}"));
        assert!(!opts("\u{a0}", &[]).is_empty());
        let out = apply_to_entry(
            "[Desktop Entry]\nExec=/a/x.AppImage\n",
            "/a/x.AppImage",
            &opts("", &[]),
            &opts("\u{a0}", &[]),
        )
        .unwrap();
        assert!(out.contains("X-Caerus-LaunchArgs=\u{a0}"), "{out}");
    }

    #[test]
    fn arguments_split_like_a_shell_without_expanding() {
        assert_eq!(
            split_arguments(r#"--a  "b c" 'd "e"' f\ g "" h\"i"#).unwrap(),
            ["--a", "b c", "d \"e\"", "f g", "", "h\"i"]
        );
        assert_eq!(split_arguments("  ").unwrap(), Vec::<String>::new());
        assert_eq!(split_arguments("$HOME `x`").unwrap(), ["$HOME", "`x`"]);
        assert!(split_arguments("a\\").is_err());
        assert!(split_arguments("\"a").is_err());
    }

    #[test]
    fn exec_is_composed_with_env_arguments_and_field_codes() {
        let exec = compose_exec(
            "/home/u/Applications/app.AppImage",
            &opts("--flag \"two words\"", &[("A", "1"), ("B", "x y")]),
            &["%U".into()],
        )
        .unwrap();
        assert_eq!(
            exec,
            r#"env "A=1" "B=x y" "/home/u/Applications/app.AppImage" "--flag" "two words" %U"#
        );
        assert_eq!(
            compose_exec("/a b/app", &LaunchOptions::default(), &["%U".into()]).unwrap(),
            r#""/a b/app" %U"#
        );
    }

    #[test]
    fn user_text_is_escaped_for_the_exec_key() {
        let exec = compose_exec(
            "/p/app",
            &opts("100% '\"q\"' '\\b' $x", &[("V", "50%\\`\"")]),
            &["%f".into()],
        )
        .unwrap();
        assert!(exec.contains(r#" "100%%" "#));
        assert!(exec.ends_with(" %f"));
        // And it reads back to the same words.
        let words = exec_words(&exec).unwrap();
        let values: Vec<_> = words.iter().map(|w| w.value.as_str()).collect();
        assert_eq!(
            values,
            [
                "env",
                "V=50%\\`\"",
                "/p/app",
                "100%",
                "\"q\"",
                "\\b",
                "$x",
                "%f"
            ]
        );
    }

    #[test]
    fn invalid_options_never_compose() {
        assert!(compose_exec("/p", &opts("", &[("1", "x")]), &[]).is_err());
    }

    #[test]
    fn storage_round_trips_awkward_text() {
        let o = opts(
            "--a \"b;c\" back\\slash",
            &[
                ("A", "x;y"),
                ("B", " lead and trail "),
                ("C", "t\tab\\;"),
                ("D", ""),
            ],
        );
        let args = encode_args(&o);
        let env = encode_env(&o);
        assert!(!env.contains('\n'));
        assert_eq!(decode(Some(&args), Some(&env)), o);
        assert_eq!(decode(None, None), LaunchOptions::default());
        // Garbage from a hand edit gives no options, not an error.
        assert_eq!(decode(None, Some("1x=y;")), LaunchOptions::default());
    }

    const ENTRY: &str = "[Desktop Entry]\nType=Application\nName=App\n\
        Exec=\"/home/u/Applications/app.AppImage\" %U\n\
        X-Caerus-AppImagePath=/home/u/Applications/app.AppImage\n\
        X-Caerus-Version=1\n\n\
        [Desktop Action New]\nName=New\n\
        Exec=\"/home/u/Applications/app.AppImage\" --new-window %U\n\
        \n[Desktop Action Other]\nName=Odd\nExec=\"/home/u/Applications/app.AppImage\"\n\
        \n[X-Other]\nExec=keep-me\n";
    const PATH: &str = "/home/u/Applications/app.AppImage";

    #[test]
    fn every_exec_line_is_rewritten_and_other_lines_kept() {
        let new = opts("--ozone-platform=wayland", &[("GDK_BACKEND", "x11")]);
        let out = apply_to_entry(ENTRY, PATH, &LaunchOptions::default(), &new).unwrap();
        let p = format!("\"{PATH}\"");
        let prefix = format!("env \"GDK_BACKEND=x11\" {p} \"--ozone-platform=wayland\"");
        assert!(out.contains(&format!("\nExec={prefix} %U\n")));
        assert!(out.contains(&format!("\nExec={prefix} --new-window %U\n")));
        assert!(out.contains(&format!("\nExec={prefix}\n")));
        assert_eq!(out.matches("Exec=env").count(), 3);
        assert!(out.contains("[X-Other]\nExec=keep-me\n"));
        assert!(out.contains("X-Caerus-LaunchArgs=--ozone-platform=wayland\n"));
        assert!(out.contains("X-Caerus-LaunchEnv=GDK_BACKEND=x11;\n"));
        // The vendor keys stay inside [Desktop Entry].
        let main_end = out.find("[Desktop Action New]").unwrap();
        assert!(out[..main_end].contains("X-Caerus-LaunchEnv"));
        assert!(out[..main_end].contains("X-Caerus-Version=1\nX-Caerus-Launch"));
    }

    #[test]
    fn rewriting_replaces_previous_options_and_can_clear_them() {
        let first = opts("--a \"b c\"", &[("A", "1")]);
        let once = apply_to_entry(ENTRY, PATH, &LaunchOptions::default(), &first).unwrap();
        let second = opts("--c", &[("B", "2")]);
        let twice = apply_to_entry(&once, PATH, &first, &second).unwrap();
        assert!(!twice.contains("A=1") && !twice.contains("b c"));
        assert!(twice.contains(&format!("env \"B=2\" \"{PATH}\" \"--c\" --new-window %U")));
        assert_eq!(twice.matches("X-Caerus-LaunchArgs").count(), 1);
        let cleared = apply_to_entry(&twice, PATH, &second, &LaunchOptions::default()).unwrap();
        assert_eq!(cleared, ENTRY);
    }

    #[test]
    fn a_line_that_does_not_launch_the_appimage_is_an_error() {
        let entry = "[Desktop Entry]\nName=A\nExec=sh -c something\n";
        assert!(apply_to_entry(entry, PATH, &LaunchOptions::default(), &opts("x", &[])).is_err());
        assert!(
            apply_to_entry("Name=A\n", PATH, &LaunchOptions::default(), &opts("x", &[])).is_err()
        );
    }

    #[test]
    fn paths_with_special_characters_survive_a_rewrite() {
        let path = "/home/u/Applications/a b\"c$d%e\\f.AppImage";
        let entry = format!("[Desktop Entry]\nName=A\nExec={} %U\n", exec_argument(path));
        let new = opts("--x", &[("K", "v")]);
        let out = apply_to_entry(&entry, path, &LaunchOptions::default(), &new).unwrap();
        let exec = out.lines().find_map(|l| l.strip_prefix("Exec=")).unwrap();
        let words = exec_words(exec).unwrap();
        let values: Vec<_> = words.iter().map(|w| w.value.as_str()).collect();
        assert_eq!(values, ["env", "K=v", path, "--x", "%U"]);
    }

    #[test]
    fn a_kept_tail_keeps_its_original_encoding() {
        // A quoted argument with an escaped newline, as another tool wrote it.
        let entry = format!("[Desktop Entry]\nName=A\nExec=\"{PATH}\" \"two\\nlines\" %U\n");
        let new = opts("--x", &[]);
        let out = apply_to_entry(&entry, PATH, &LaunchOptions::default(), &new).unwrap();
        assert!(out.contains(" \"two\\nlines\" %U\n"), "{out}");
        assert_eq!(out.lines().count(), 4);
        let file = glib::KeyFile::new();
        file.load_from_data(&out, glib::KeyFileFlags::NONE).unwrap();
        assert_eq!(
            file.string("Desktop Entry", "Exec").unwrap().as_str(),
            format!("\"{PATH}\" \"--x\" \"two\nlines\" %U")
        );
    }

    #[test]
    fn exec_keys_are_recognized_as_the_spec_does() {
        let entry = format!(
            "[Desktop Entry]\nName=A\nExec[de] = \"{PATH}\" --de\nExecFoo=keep\nExec = \"{PATH}\" %U\n"
        );
        let out =
            apply_to_entry(&entry, PATH, &LaunchOptions::default(), &opts("--x", &[])).unwrap();
        assert!(out.contains(&format!("Exec=\"{PATH}\" \"--x\" %U\n")));
        assert!(out.contains("Exec[de] = "));
        assert!(out.contains("ExecFoo=keep\n"));
        assert!(!out.contains("Exec = "));
    }

    #[test]
    fn a_rewritten_entry_parses_in_glib_with_the_expected_exec() {
        let new = opts("a 'b c' \"d\\\\e\"", &[("K", "v w%")]);
        let out = apply_to_entry(ENTRY, PATH, &LaunchOptions::default(), &new).unwrap();
        let file = glib::KeyFile::new();
        file.load_from_data(&out, glib::KeyFileFlags::NONE).unwrap();
        let exec = file.string("Desktop Entry", "Exec").unwrap();
        assert_eq!(
            exec.as_str(),
            format!("env \"K=v w%%\" \"{PATH}\" \"a\" \"b c\" \"d\\\\e\" %U")
        );
        assert!(file
            .string("Desktop Action New", "Exec")
            .unwrap()
            .ends_with("--new-window %U"));
    }
}
