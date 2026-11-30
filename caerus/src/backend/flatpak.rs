//! Read-only Flatpak catalogue. All CLI queries explicitly select an installation.

/// Columns: application, name, version, branch, origin, size for installed
/// apps; remote-ls omits origin and uses installed-size instead of size.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlatpakApp {
    pub id: String,
    pub name: String,
    pub version: String,
    pub branch: String,
    pub remote: String,
    pub installed: bool,
    pub installed_size: u64,
}

// --columns is available in Flatpak 1.2+. Flags checked against 1.18.6.
// Assumption: non-terminal --columns output is headerless TSV. This host has
// no populated installation to verify a real row. LC_ALL=C fixes size units;
// :full prevents ellipsization. Empty version/name fields must be preserved.
pub fn parse_flatpak_list(output: &str) -> Vec<FlatpakApp> {
    parse_rows(output, None)
}

pub fn parse_remote_ls(remote: &str, output: &str) -> Vec<FlatpakApp> {
    parse_rows(output, Some(remote))
}

fn parse_rows(output: &str, remote: Option<&str>) -> Vec<FlatpakApp> {
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            let expected = if remote.is_some() { 5 } else { 6 };
            if fields.len() != expected || fields[0].is_empty() {
                return None;
            }
            Some(FlatpakApp {
                id: fields[0].into(),
                name: fields[1].into(),
                version: fields[2].into(),
                branch: fields[3].into(),
                remote: remote.unwrap_or(fields[4]).into(),
                installed: remote.is_none(),
                installed_size: parse_size(fields[expected - 1]),
            })
        })
        .collect()
}

fn parse_size(value: &str) -> u64 {
    if let Ok(bytes) = value.trim().parse() {
        return bytes;
    }
    let mut fields = value.split_whitespace();
    let Some(number) = fields.next().and_then(|s| s.parse::<f64>().ok()) else {
        return 0;
    };
    let multiplier = match fields.next() {
        Some("B" | "bytes") => 1.0,
        Some("kB" | "KB") => 1e3,
        Some("MB") => 1e6,
        Some("GB") => 1e9,
        Some("TB") => 1e12,
        Some("KiB") => 1024.0,
        Some("MiB") => 1_048_576.0,
        Some("GiB") => 1_073_741_824.0,
        _ => return 0,
    };
    if number.is_finite() && number >= 0.0 {
        (number * multiplier) as u64
    } else {
        0
    }
}

use crate::backend::flatpak_session::{FlatpakScope, FlatpakScopeExt};
use gio::prelude::*;
use glib::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FlatpakAppObject {
        pub app: RefCell<FlatpakApp>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FlatpakAppObject {
        const NAME: &'static str = "CaerusFlatpakAppObject";
        type Type = super::FlatpakAppObject;
    }
    impl ObjectImpl for FlatpakAppObject {}
}

glib::wrapper! {
    pub struct FlatpakAppObject(ObjectSubclass<imp::FlatpakAppObject>);
}

impl FlatpakAppObject {
    pub fn new(app: FlatpakApp) -> Self {
        let object: Self = glib::Object::new();
        object.imp().app.replace(app);
        object
    }

    pub fn app(&self) -> FlatpakApp {
        self.imp().app.borrow().clone()
    }
}

pub fn flatpak_available() -> bool {
    glib::find_program_in_path("flatpak").is_some()
}

fn query(args: &[&str]) -> Result<String, String> {
    let output = Command::new("flatpak")
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| format!("Could not run flatpak: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "flatpak {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("Invalid Flatpak output: {error}"))
}

fn merge_apps(installed: Vec<FlatpakApp>, available: Vec<FlatpakApp>) -> Vec<FlatpakApp> {
    let mut apps = BTreeMap::new();
    for app in installed.into_iter().chain(available) {
        apps.entry(app.id.clone()).or_insert(app);
    }
    apps.into_values().collect()
}

fn load_apps(scope: FlatpakScope) -> Result<Vec<FlatpakApp>, String> {
    let scope_flag = scope.flag();
    let installed = parse_flatpak_list(&query(&[
        "list",
        scope_flag,
        "--app",
        "--columns=application:full,name:full,version:full,branch:full,origin:full,size",
    ])?);
    let remotes = query(&["remotes", scope_flag, "--columns=name:full"])?;
    let mut available = Vec::new();
    for remote in remotes.lines().filter(|name| !name.is_empty()) {
        available.extend(parse_remote_ls(
            remote,
            &query(&[
                "remote-ls",
                scope_flag,
                "--app",
                "--cached",
                "--columns=application:full,name:full,version:full,branch:full,installed-size",
                "--",
                remote,
            ])?,
        ));
    }
    Ok(merge_apps(installed, available))
}

struct Inner {
    list: gio::ListStore,
    loading: Cell<bool>,
    error: RefCell<Option<String>>,
    scope: Cell<FlatpakScope>,
    reload: mpsc::Sender<FlatpakScope>,
}

/// A single read-only worker owns CLI queries. Only the main loop updates the
/// GObject model. Dropping the last store closes the request channel and stops
/// its worker; the polling source retains only a weak reference.
#[derive(Clone)]
pub struct FlatpakStore {
    inner: Rc<Inner>,
}

impl FlatpakStore {
    pub fn new() -> Self {
        let (reload, requests) = mpsc::channel::<FlatpakScope>();
        let (results, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("caerus-flatpak-worker".into())
            .spawn(move || {
                while let Ok(scope) = requests.recv() {
                    if results.send(load_apps(scope)).is_err() {
                        break;
                    }
                }
            })
            .expect("failed to spawn Flatpak worker");
        let inner = Rc::new(Inner {
            list: gio::ListStore::new::<FlatpakAppObject>(),
            loading: Cell::new(false),
            error: RefCell::new(None),
            scope: Cell::new(FlatpakScope::default()),
            reload,
        });
        let weak = Rc::downgrade(&inner);
        glib::source::timeout_add_local(Duration::from_millis(30), move || {
            let Some(inner) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            while let Ok(result) = replies.try_recv() {
                inner.loading.set(false);
                match result {
                    Ok(apps) => {
                        inner.error.replace(None);
                        let objects: Vec<_> = apps.into_iter().map(FlatpakAppObject::new).collect();
                        inner.list.splice(0, inner.list.n_items(), &objects);
                    }
                    Err(error) => {
                        eprintln!("caerus: {error}");
                        inner.error.replace(Some(error));
                    }
                }
            }
            glib::ControlFlow::Continue
        });
        let store = Self { inner };
        store.load_async();
        store
    }

    pub fn list(&self) -> gio::ListStore {
        self.inner.list.clone()
    }

    /// Switches which installation (user vs. system) subsequent loads query,
    /// and reloads immediately against the new scope.
    pub fn set_scope(&self, scope: FlatpakScope) {
        self.inner.scope.set(scope);
        self.load_async();
    }

    pub fn load_async(&self) {
        if !self.inner.loading.replace(true)
            && self.inner.reload.send(self.inner.scope.get()).is_err()
        {
            self.inner.loading.set(false);
            self.inner
                .error
                .replace(Some("Flatpak worker stopped".into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_sizes_empty_versions_and_malformed_rows() {
        let apps =
            parse_flatpak_list("org.example.App\tExample\t\tstable\tflathub\t45.0 MB\ninvalid\n");
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].version, "");
        assert_eq!(apps[0].installed_size, 45_000_000);
        assert_eq!(parse_size("1.5 MiB"), 1_572_864);
        for value in ["", "unknown", "-1 MB", "NaN MB", "1 widgets"] {
            assert_eq!(parse_size(value), 0, "{value}");
        }
    }

    #[test]
    fn installed_apps_win_deduplication() {
        let installed = parse_flatpak_list("org.example.App\tInstalled\t1\tstable\tlocal\t1\n");
        let available = parse_remote_ls(
            "flathub",
            "org.example.App\tAvailable\t2\tstable\t2\norg.example.Other\tOther\t1\tstable\t3\n",
        );
        let apps = merge_apps(installed, available);
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "Installed");
        assert!(apps[0].installed);
        assert!(!apps[1].installed);
        let object = FlatpakAppObject::new(apps[0].clone());
        assert_eq!(object.app(), apps[0]);
    }

    #[test]
    fn parse_flatpak_list_reads_installed_apps() {
        let apps =
            parse_flatpak_list("org.example.App\tExample App\t1.2.3\tstable\tflathub\t45000000\n");
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "org.example.App");
        assert!(apps[0].installed);
        assert_eq!(apps[0].installed_size, 45000000);
    }

    #[test]
    fn empty_outputs_are_empty() {
        assert!(parse_flatpak_list("").is_empty());
        assert!(parse_remote_ls("flathub", "").is_empty());
    }

    #[test]
    fn parse_remote_ls_marks_apps_not_installed() {
        let apps = parse_remote_ls(
            "flathub",
            "org.example.Other\tOther App\t2.0\tstable\t10000000\n",
        );
        assert_eq!(apps.len(), 1);
        assert!(!apps[0].installed);
        assert_eq!(apps[0].remote, "flathub");
    }
}
