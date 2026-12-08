#![allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    clippy::all
)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

/// A fresh read-only handle. On headers with a lock descriptor, cleanup
/// treats a nonnegative value as owned, so zero would close stdin.
pub fn read_only_handle() -> xbps_handle {
    xbps_handle {
        #[cfg(xbps_has_lock_fd)]
        lock_fd: -1,
        ..xbps_handle::default()
    }
}
