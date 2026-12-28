// SPDX-License-Identifier: GPL-3.0-or-later
//! Saved column layout of a table (visibility, order, resized widths, sort),
//! one small text file per table under the Caerus config directory.
//!
//! Columns are identified by stable keys, never by title or position, so a
//! renamed title or a reordered column cannot change what a saved line means.
//! Everything here is pure except `load` and `save`; the GTK side lives in
//! `ui::package_list`.
//!
//! File format, one record per line:
//!
//! ```text
//! caerus-table-columns 1
//! column <key> <0|1> [<width>|auto]
//! sort <key> <asc|desc>
//! ```

use std::path::{Path, PathBuf};

const HEADER: &str = "caerus-table-columns 1";
const MIN_WIDTH: i32 = 16;
const MAX_WIDTH: i32 = 4000;
/// GTK's fixed width of -1: sized automatically (what double-clicking a
/// resize handle restores). Saved as the token `auto`.
pub const AUTO_WIDTH: i32 = -1;

/// What the code says a column is by default.
#[derive(Clone, Copy, Debug)]
pub struct ColumnSpec {
    pub key: &'static str,
    pub visible: bool,
    /// Offered in the columns menu; others stay visible whatever the file says.
    pub toggleable: bool,
    /// Default width of a resizable column; `None` for a fixed one.
    pub width: Option<i32>,
    /// Has a sorter, so it may be the saved sort column.
    pub sortable: bool,
}

/// One column's saved state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnChoice {
    pub key: String,
    pub visible: bool,
    /// Only set when the user resized the column away from its default.
    pub width: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SortChoice {
    pub key: String,
    pub descending: bool,
}

/// Column choices in display order, plus the sort, if one was saved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub columns: Vec<ColumnChoice>,
    pub sort: Option<SortChoice>,
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 40
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

pub fn serialize(layout: &Layout) -> String {
    let mut out = format!("{HEADER}\n");
    for column in &layout.columns {
        out.push_str(&format!(
            "column {} {}",
            column.key,
            u8::from(column.visible)
        ));
        match column.width {
            Some(AUTO_WIDTH) => out.push_str(" auto"),
            Some(width) => out.push_str(&format!(" {width}")),
            None => {}
        }
        out.push('\n');
    }
    if let Some(sort) = &layout.sort {
        let dir = if sort.descending { "desc" } else { "asc" };
        out.push_str(&format!("sort {} {dir}\n", sort.key));
    }
    out
}

/// Reads a saved layout. A file without the header (corrupt, or from some
/// other version) yields an empty layout; a malformed line is skipped on its
/// own, and a key listed twice keeps its first line.
pub fn parse(text: &str) -> Layout {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some(HEADER) {
        return Layout::default();
    }
    let mut layout = Layout::default();
    for line in lines {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["column", key, visible, rest @ ..] if valid_key(key) && rest.len() <= 1 => {
                let visible = match *visible {
                    "1" => true,
                    "0" => false,
                    _ => continue,
                };
                let width = match rest.first() {
                    None => None,
                    Some(&"auto") => Some(AUTO_WIDTH),
                    Some(w) => match w.parse::<i32>() {
                        Ok(w) => Some(w),
                        Err(_) => continue,
                    },
                };
                if layout.columns.iter().all(|c| c.key != *key) {
                    layout.columns.push(ColumnChoice {
                        key: (*key).to_string(),
                        visible,
                        width,
                    });
                }
            }
            ["sort", key, dir] if valid_key(key) && layout.sort.is_none() => {
                let descending = match *dir {
                    "asc" => false,
                    "desc" => true,
                    _ => continue,
                };
                layout.sort = Some(SortChoice {
                    key: (*key).to_string(),
                    descending,
                });
            }
            _ => {}
        }
    }
    layout
}

/// The layout to apply: every column in `specs` exactly once, in the saved
/// order with unknown keys dropped and columns the file does not mention
/// appended in default order. Visibility of a column outside the menu and
/// the width of a fixed column come from the spec, widths are clamped, and a
/// sort on a column without a sorter is dropped.
pub fn resolve(saved: &Layout, specs: &[ColumnSpec]) -> Layout {
    let mut columns = Vec::with_capacity(specs.len());
    let known = |key: &str| specs.iter().find(|s| s.key == key);
    let ordered = saved
        .columns
        .iter()
        .filter_map(|c| known(&c.key).map(|spec| (spec, Some(c))))
        .chain(
            specs
                .iter()
                .filter(|s| saved.columns.iter().all(|c| c.key != s.key))
                .map(|spec| (spec, None)),
        );
    for (spec, choice) in ordered {
        let visible = match choice {
            Some(c) if spec.toggleable => c.visible,
            _ => spec.visible,
        };
        let width = choice
            .and_then(|c| c.width)
            .filter(|_| spec.width.is_some())
            .map(|w| {
                if w == AUTO_WIDTH {
                    w
                } else {
                    w.clamp(MIN_WIDTH, MAX_WIDTH)
                }
            });
        columns.push(ColumnChoice {
            key: spec.key.to_string(),
            visible,
            width,
        });
    }
    let sort = saved
        .sort
        .clone()
        .filter(|s| known(&s.key).is_some_and(|spec| spec.sortable));
    Layout { columns, sort }
}

/// The sort to apply after restoring: the saved one, else `default_key`
/// ascending. Always some sort, so a fresh install or a corrupt file still
/// shows rows ordered.
pub fn effective_sort(resolved: &Layout, default_key: &str) -> SortChoice {
    resolved.sort.clone().unwrap_or_else(|| SortChoice {
        key: default_key.to_string(),
        descending: false,
    })
}

/// A column's width worth saving: set only for a resizable column whose
/// current width differs from its default.
pub fn width_override(spec: &ColumnSpec, current: i32) -> Option<i32> {
    spec.width.filter(|default| *default != current)?;
    Some(current)
}

#[cfg(not(test))]
fn path(table: &str) -> Option<PathBuf> {
    crate::backend::user_dirs::config_file(&format!("columns-{table}.conf"))
}

#[cfg(test)]
thread_local! {
    static TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Tests never touch the real config: persistence is off unless a test
/// points this thread at a scratch directory.
#[cfg(test)]
pub fn set_test_dir(dir: Option<PathBuf>) {
    TEST_DIR.with(|d| *d.borrow_mut() = dir);
}

#[cfg(test)]
fn path(table: &str) -> Option<PathBuf> {
    TEST_DIR.with(|d| {
        d.borrow()
            .as_ref()
            .map(|d| d.join(format!("columns-{table}.conf")))
    })
}

fn load_from(path: &Path) -> Layout {
    std::fs::read_to_string(path)
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// The saved layout of `table`; empty if none, unreadable or corrupt.
pub fn load(table: &str) -> Layout {
    path(table).map(|p| load_from(&p)).unwrap_or_default()
}

/// A write for the background writer; the sender, if any, is told when the
/// write is done.
type Job = (Option<PathBuf>, String, Option<std::sync::mpsc::Sender<()>>);

/// What the writer thread is asked to do, in queue order.
enum Msg {
    Write(Job),
    /// Reached only after every earlier write finished.
    Barrier(std::sync::mpsc::Sender<()>),
}

/// Tests only: makes the writer stop before its next write. It sends on the
/// first channel when it gets there and continues once the second one
/// receives a message or its sender is dropped.
#[cfg(test)]
type WriteGate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

#[cfg(test)]
static TEST_WRITE_GATE: std::sync::Mutex<Option<WriteGate>> = std::sync::Mutex::new(None);

/// Arms a one-shot gate for the writer's next write. Returns the receiver
/// that signals "the writer reached the gate" and the sender that releases it.
#[cfg(test)]
pub(crate) fn arm_write_gate() -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (reached_tx, reached_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    *TEST_WRITE_GATE.lock().unwrap() = Some((reached_tx, release_rx));
    (reached_rx, release_tx)
}

/// Tests only: `flush` sends on this once, right after its barrier is queued
/// and just before it starts waiting.
#[cfg(test)]
static TEST_FLUSH_SIGNAL: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> =
    std::sync::Mutex::new(None);

/// Arms a one-shot signal for the next `flush`; the receiver fires when that
/// flush has queued its barrier and is about to wait for it.
#[cfg(test)]
pub(crate) fn arm_flush_signal() -> std::sync::mpsc::Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    *TEST_FLUSH_SIGNAL.lock().unwrap() = Some(tx);
    rx
}

fn write_job((path, contents, done): Job) {
    #[cfg(test)]
    {
        let gate = TEST_WRITE_GATE.lock().unwrap().take();
        if let Some((reached, release)) = gate {
            let _ = reached.send(());
            let _ = release.recv();
        }
    }
    crate::backend::user_dirs::save_setting(path, &contents);
    if let Some(done) = done {
        let _ = done.send(());
    }
}

fn handle(msg: Msg) {
    match msg {
        Msg::Write(job) => write_job(job),
        Msg::Barrier(done) => {
            let _ = done.send(());
        }
    }
}

/// One writer thread for every save, so writes land in the order they were
/// queued. `None` if the thread cannot be started; callers then write inline.
fn writer() -> Option<&'static std::sync::mpsc::Sender<Msg>> {
    static WRITER: std::sync::OnceLock<Option<std::sync::mpsc::Sender<Msg>>> =
        std::sync::OnceLock::new();
    WRITER
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Msg>();
            std::thread::Builder::new()
                .name("caerus-columns-writer".into())
                .spawn(move || rx.into_iter().for_each(handle))
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

fn submit(table: &str, layout: &Layout, wait: bool) {
    #[cfg(test)]
    if path(table).is_none() {
        return;
    }
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let job: Job = (path(table), serialize(layout), wait.then_some(done_tx));
    match writer().map(|w| w.send(Msg::Write(job))) {
        Some(Ok(())) => {
            if wait {
                let _ = done_rx.recv();
            }
        }
        // No writer thread: write here rather than lose the setting.
        Some(Err(std::sync::mpsc::SendError(Msg::Write(job)))) => write_job(job),
        Some(Err(_)) => {}
        None => write_job((path(table), serialize(layout), None)),
    }
}

/// Saves without blocking the caller: the layout is captured now and written
/// by a background thread, in order with every other save.
pub fn save_queued(table: &str, layout: &Layout) {
    submit(table, layout, false);
}

/// Returns once every save queued so far has been written. For window
/// close: a debounced save may already have been handed to the writer.
pub fn flush() {
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(Ok(())) = writer().map(|w| w.send(Msg::Barrier(tx))) {
        #[cfg(test)]
        if let Some(signal) = TEST_FLUSH_SIGNAL.lock().unwrap().take() {
            let _ = signal.send(());
        }
        let _ = rx.recv();
    }
}

/// Saves and returns once the file is written, after any queued saves. For
/// window close, where the process may exit right after.
pub fn save(table: &str, layout: &Layout) {
    submit(table, layout, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(key: &'static str, visible: bool, toggleable: bool, width: Option<i32>) -> ColumnSpec {
        ColumnSpec {
            key,
            visible,
            toggleable,
            width,
            sortable: true,
        }
    }

    fn specs() -> Vec<ColumnSpec> {
        vec![
            spec("check", true, false, None),
            spec("name", true, false, Some(200)),
            spec("desc", true, true, Some(320)),
            spec("state", false, true, Some(116)),
        ]
    }

    fn choice(key: &str, visible: bool, width: Option<i32>) -> ColumnChoice {
        ColumnChoice {
            key: key.to_string(),
            visible,
            width,
        }
    }

    fn keys(layout: &Layout) -> Vec<&str> {
        layout.columns.iter().map(|c| c.key.as_str()).collect()
    }

    #[test]
    fn serialization_round_trips() {
        let layout = Layout {
            columns: vec![
                choice("name", true, Some(250)),
                choice("state", true, None),
                choice("desc", false, Some(90)),
            ],
            sort: Some(SortChoice {
                key: "state".into(),
                descending: true,
            }),
        };
        assert_eq!(parse(&serialize(&layout)), layout);
    }

    #[test]
    fn corrupt_input_yields_defaults() {
        for text in [
            "",
            "garbage",
            "column name 1\n",
            "caerus-table-columns 2\ncolumn name 1\n",
            "\0\u{1}\u{2}\n\n",
        ] {
            assert_eq!(parse(text), Layout::default(), "{text:?}");
        }
        let resolved = resolve(&parse("garbage"), &specs());
        assert_eq!(keys(&resolved), ["check", "name", "desc", "state"]);
        assert!(!resolved.columns[3].visible);
        assert!(resolved.sort.is_none());
    }

    #[test]
    fn malformed_lines_are_skipped_individually() {
        let layout = parse(
            "caerus-table-columns 1\n\
             column name 1 abc\n\
             column Bad-Key 1\n\
             column desc 2\n\
             column state 0 99\n\
             column state 1\n\
             column desc 1 1 1\n\
             sort name sideways\n\
             sort name desc\n\
             sort desc asc\n\
             future thing\n",
        );
        assert_eq!(layout.columns, [choice("state", false, Some(99))]);
        assert_eq!(
            layout.sort,
            Some(SortChoice {
                key: "name".into(),
                descending: true
            })
        );
    }

    #[test]
    fn unknown_keys_are_ignored_and_missing_columns_appended() {
        let saved = Layout {
            columns: vec![
                choice("state", true, None),
                choice("removed-later", true, None),
                choice("name", true, None),
            ],
            sort: None,
        };
        let resolved = resolve(&saved, &specs());
        assert_eq!(keys(&resolved), ["state", "name", "check", "desc"]);
        assert!(resolved.columns[0].visible);
        assert!(
            resolved.columns[3].visible,
            "a new column keeps its default"
        );
    }

    #[test]
    fn fixed_and_always_visible_columns_ignore_the_file() {
        let saved = Layout {
            columns: vec![
                choice("check", false, Some(500)),
                choice("name", false, Some(1)),
                choice("desc", false, Some(100_000)),
            ],
            sort: None,
        };
        let resolved = resolve(&saved, &specs());
        let get = |k: &str| resolved.columns.iter().find(|c| c.key == k).unwrap();
        assert!(get("check").visible);
        assert_eq!(get("check").width, None, "a fixed column has no width");
        assert!(get("name").visible, "a column outside the menu stays on");
        assert_eq!(get("name").width, Some(MIN_WIDTH));
        assert!(!get("desc").visible);
        assert_eq!(get("desc").width, Some(MAX_WIDTH));
    }

    #[test]
    fn sort_survives_only_on_a_sortable_known_column() {
        let mut specs = specs();
        specs[0].sortable = false;
        for (key, kept) in [("name", true), ("check", false), ("nope", false)] {
            let saved = Layout {
                columns: vec![],
                sort: Some(SortChoice {
                    key: key.into(),
                    descending: true,
                }),
            };
            assert_eq!(resolve(&saved, &specs).sort.is_some(), kept, "{key}");
        }
    }

    #[test]
    fn auto_width_round_trips_and_old_files_still_parse() {
        let layout = Layout {
            columns: vec![choice("desc", true, Some(AUTO_WIDTH))],
            sort: None,
        };
        let text = serialize(&layout);
        assert!(text.contains("column desc 1 auto\n"));
        assert_eq!(parse(&text), layout);
        let resolved = resolve(&layout, &specs());
        assert_eq!(resolved.columns[0].width, Some(AUTO_WIDTH));
        assert_eq!(width_override(&specs()[2], AUTO_WIDTH), Some(AUTO_WIDTH));
        assert_eq!(
            parse("caerus-table-columns 1\ncolumn desc 0 300\n").columns,
            [choice("desc", false, Some(300))]
        );
    }

    #[test]
    fn default_sort_applies_when_the_file_is_missing_or_corrupt() {
        let dir = std::env::temp_dir().join(format!("caerus-table-sort-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("c.conf");
        let sort_of = |l: Layout| effective_sort(&resolve(&l, &specs()), "name");
        let default = SortChoice {
            key: "name".into(),
            descending: false,
        };
        assert_eq!(sort_of(load_from(&file)), default);
        std::fs::write(&file, "junk\x00").unwrap();
        assert_eq!(sort_of(load_from(&file)), default);
        std::fs::write(&file, "caerus-table-columns 1\nsort desc desc\n").unwrap();
        assert_eq!(sort_of(load_from(&file)).key, "desc");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn queued_saves_land_in_order_before_a_waiting_save() {
        let dir = std::env::temp_dir().join(format!("caerus-table-q-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        set_test_dir(Some(dir.clone()));
        let layout = |visible| Layout {
            columns: vec![choice("name", visible, None)],
            sort: None,
        };
        for _ in 0..20 {
            save_queued("q", &layout(false));
        }
        save("q", &layout(true));
        assert_eq!(load("q"), layout(true));
        set_test_dir(None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flush_waits_for_a_queued_write_that_is_still_in_flight() {
        let dir = std::env::temp_dir().join(format!("caerus-table-f-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        set_test_dir(Some(dir.clone()));
        let layout = Layout {
            columns: vec![choice("name", false, None)],
            sort: None,
        };
        let (reached, release) = arm_write_gate();
        save_queued("f", &layout);
        reached
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the writer reaches the gate");
        // The worker is held at the gate: nothing has landed yet.
        assert_eq!(load("f"), Layout::default());
        let waiting = arm_flush_signal();
        let returned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = returned.clone();
        let releaser = std::thread::spawn(move || {
            // Dropping `release` on a timeout also lets the writer go.
            let started = waiting
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_ok();
            let still_waiting = !seen.load(std::sync::atomic::Ordering::SeqCst);
            let _ = release.send(());
            started && still_waiting
        });
        flush();
        returned.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            releaser.join().unwrap(),
            "flush must still be waiting while the writer is held"
        );
        assert_eq!(load("f"), layout);
        set_test_dir(None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tests_persist_nowhere_unless_pointed_at_a_scratch_dir() {
        let layout = Layout {
            columns: vec![choice("name", false, None)],
            sort: None,
        };
        save("t", &layout);
        assert_eq!(load("t"), Layout::default());
        let dir = std::env::temp_dir().join(format!("caerus-table-dir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        set_test_dir(Some(dir.clone()));
        save("t", &layout);
        assert_eq!(load("t"), layout);
        set_test_dir(None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_changed_resizable_width_is_worth_saving() {
        let specs = specs();
        assert_eq!(width_override(&specs[1], 200), None);
        assert_eq!(width_override(&specs[1], 260), Some(260));
        assert_eq!(width_override(&specs[0], 40), None);
    }

    #[test]
    fn files_load_back_and_a_missing_or_corrupt_file_is_empty() {
        let dir = std::env::temp_dir().join(format!("caerus-table-columns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("columns-test.conf");
        assert_eq!(load_from(&file), Layout::default());
        let layout = Layout {
            columns: vec![choice("name", true, Some(250))],
            sort: None,
        };
        crate::backend::user_dirs::write_atomic(&file, serialize(&layout).as_bytes()).unwrap();
        assert_eq!(load_from(&file), layout);
        std::fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(load_from(&file), Layout::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
