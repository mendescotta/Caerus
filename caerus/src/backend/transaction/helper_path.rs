// SPDX-License-Identifier: GPL-3.0-or-later
//! Finding the helper and `pkexec`, and deciding whether they may be run as root.
use std::path::{Path, PathBuf};

/// Development mode: a checkout or `install.sh --user` run from the build
/// tree, where the helper sits beside the binary instead of in /usr. Debug
/// builds are always in it; a release build must be told with
/// `CAERUS_DEV=1`, so an installed GUI never goes looking for a helper
/// next to itself, in `PATH` or in the environment.
fn dev_mode() -> bool {
    cfg!(debug_assertions) || std::env::var_os("CAERUS_DEV").is_some_and(|v| v == "1")
}

pub(super) fn find_helper_path() -> Option<PathBuf> {
    const INSTALL_PATH: &str = "/usr/libexec/caerus-helper";

    // Development mode (explicit, or a debug build) lets a stated
    // override win, so tests and checkouts can point at their own helper
    // even on a machine that also has one installed. It may be owned by
    // the current user.
    if dev_mode() {
        if let Ok(over) = std::env::var("CAERUS_HELPER_PATH") {
            let p = PathBuf::from(&over);
            if is_executable(&p) && helper_is_trusted(&p, true) {
                return Some(p);
            }
        }
    }

    // The installed helper is the one the polkit action names. It must be
    // root-owned end to end.
    let p = PathBuf::from(INSTALL_PATH);
    if is_executable(&p) && helper_is_trusted(&p, false) {
        return Some(p);
    }
    if !dev_mode() {
        return None;
    }

    if let Ok(self_exe) = std::fs::read_link("/proc/self/exe") {
        if let Some(dir) = self_exe.parent() {
            let candidate = dir.join("caerus-helper");
            if is_executable(&candidate) && helper_is_trusted(&candidate, true) {
                return Some(candidate);
            }
        }
    }

    which("caerus-helper").filter(|p| helper_is_trusted(p, false))
}

/// `pkexec` at its fixed system location. In development mode a `pkexec`
/// found in `PATH` comes first, which is how tests substitute a launcher.
pub(super) fn find_pkexec_path() -> Option<PathBuf> {
    if dev_mode() {
        if let Some(found) = which("pkexec") {
            return Some(found);
        }
    }
    let fixed = PathBuf::from("/usr/bin/pkexec");
    (is_executable(&fixed) && helper_is_trusted(&fixed, false)).then_some(fixed)
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

fn which(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Whether `path` may be run as root through pkexec.
///
/// The file and every ancestor directory must be owned by root (or by the
/// current user when `allow_user_owned`, for development builds) and must not
/// be group/world-writable. A writable directory is tolerated only when it is
/// sticky (e.g. `/tmp`), which stops other users replacing our entries.
pub(super) fn owner_is_trusted(owner: u32, current_user: u32, allow_user_owned: bool) -> bool {
    owner == 0 || (allow_user_owned && owner == current_user)
}

pub(super) fn helper_is_trusted(path: &Path, allow_user_owned: bool) -> bool {
    // Unreadable IDs trust only root-owned helpers.
    let current_user = crate::backend::user::effective_id().unwrap_or(0);
    helper_is_trusted_under(path, Path::new("/"), current_user, allow_user_owned)
}

pub(super) fn helper_is_trusted_under(
    path: &Path,
    root: &Path,
    current_user: u32,
    allow_user_owned: bool,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(resolved) = std::fs::canonicalize(path) else {
        return false;
    };
    if !resolved.starts_with(root) {
        return false;
    }
    let trusted_owner =
        |m: &std::fs::Metadata| owner_is_trusted(m.uid(), current_user, allow_user_owned);
    let Ok(file) = std::fs::metadata(&resolved) else {
        return false;
    };
    if !file.is_file() || !trusted_owner(&file) || file.mode() & 0o022 != 0 {
        return false;
    }
    resolved
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
        .all(|dir| {
            std::fs::metadata(dir).is_ok_and(|m| {
                trusted_owner(&m) && (m.mode() & 0o022 == 0 || m.mode() & 0o1000 != 0)
            })
        })
}
