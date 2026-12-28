// SPDX-License-Identifier: GPL-3.0-or-later
//! One load at a time, and only the newest answer counts.
use super::catalogue::Catalogue;
use crate::backend::flatpak_session::FlatpakScope;

/// Tracks exactly when a load request should be sent to the worker thread,
/// so that a scope change or reload arriving while a load is already in
/// flight is remembered instead of silently dropped, and a reply is applied
/// only if it answers the scope currently selected.
///
/// Without this, `set_scope` during an in-flight load would record the new
/// scope but send no request (one was "already running"); the in-flight
/// reply — for the *old* scope — would then be spliced into the list, so
/// the UI showed the new scope selected but the old scope's apps listed,
/// and actions (install/remove) would run against the wrong installation.
#[derive(Default)]
pub(super) struct LoadScheduler {
    pub(super) loading: bool,
    dirty: bool,
}

impl LoadScheduler {
    /// Call when a load is wanted (initial load, scope change, or an
    /// explicit reload). Returns `true` if the caller should now send a
    /// request to the worker; `false` means a load is already in flight
    /// and this request has been remembered as `dirty` instead.
    pub(super) fn request(&mut self) -> bool {
        if self.loading {
            self.dirty = true;
            false
        } else {
            self.loading = true;
            true
        }
    }

    /// Call when a reply arrives. `matches_current_scope` is whether the
    /// reply answers the scope the store is currently set to (a reply for
    /// an old, superseded scope must be discarded, not applied). Returns
    /// `true` if another request should be sent immediately for the
    /// current scope, because one was requested while this reply's load
    /// was in flight.
    pub(super) fn reply(&mut self, matches_current_scope: bool) -> ReplyAction {
        self.loading = false;
        let resend = std::mem::take(&mut self.dirty) || !matches_current_scope;
        if resend {
            self.loading = true;
        }
        ReplyAction {
            apply: matches_current_scope,
            resend,
        }
    }
}

/// What the worker sends back.
pub(super) enum Reply {
    /// A load request's answer.
    Loaded(FlatpakScope, Result<Catalogue, String>),
    /// AppStream data for this scope was refreshed after a load; worth
    /// loading again to pick up the new details.
    Refreshed(FlatpakScope),
}

pub(super) struct ReplyAction {
    /// Whether this reply's results answer the current scope and should be
    /// applied to the list/error state.
    pub(super) apply: bool,
    /// Whether a new request should be sent immediately (for the current
    /// scope) because this reply is stale or another request queued up
    /// while it was in flight.
    pub(super) resend: bool,
}
