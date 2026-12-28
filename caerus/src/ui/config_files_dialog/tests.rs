// SPDX-License-Identifier: GPL-3.0-or-later
use super::describe::{fully_reviewed, preview_lines, MAX_SHOWN_LINES};
use super::*;

#[test]
fn a_line_ending_change_stays_visible() {
    let lines: Vec<String> = preview_lines("-key=value\r\n+key=value\n").collect();
    assert_eq!(lines, ["-key=value\u{240d}", "+key=value"]);
    assert_eq!(preview_lines("a\nb\n").count(), 2);
    assert_eq!(preview_lines("a\n\nb").count(), 3);
}

#[test]
fn replacement_needs_the_whole_content_to_have_been_shown() {
    assert!(fully_reviewed(&Diff::Identical));
    assert!(fully_reviewed(&Diff::Text("-a\n+b\n".into())));
    let long = "+x\n".repeat(MAX_SHOWN_LINES + 1);
    assert!(!fully_reviewed(&Diff::Text(long)));
    let exact = "+x\n".repeat(MAX_SHOWN_LINES);
    assert!(fully_reviewed(&Diff::Text(exact)));
    for diff in [Diff::Binary, Diff::TooLarge, Diff::Changed] {
        assert!(!fully_reviewed(&diff), "{diff:?}");
    }
}
