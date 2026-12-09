//! Unifies privileged (`Transaction`, pkexec + `caerus-helper`) and
//! unprivileged (`FlatpakSession`, user-scope `flatpak` subprocess) command
//! execution behind one dyn-safe interface, so UI code (apply dialog, repo
//! manager) doesn't need to know which backend it's driving.
use crate::backend::transaction::DisconnectReason;

pub trait Session {
    fn connect_log(&self, f: Box<dyn Fn(&str)>) -> u64;
    fn disconnect_log(&self, id: u64);
    fn connect_disconnected(&self, f: Box<dyn Fn(DisconnectReason)>) -> u64;
    fn disconnect_disconnected(&self, id: u64);
    fn run_batch(&self, commands: Vec<String>, on_finished: Box<dyn FnOnce(bool)>);
    /// Whether a batch can wait on a polkit prompt before it does anything,
    /// so the apply dialog opens on "Waiting for authorization…".
    fn may_need_authorization(&self) -> bool {
        true
    }
}

/// User vs. system Flatpak installation. Lives here, outside the `flatpak`
/// feature, because its `key()`/`parse()` round-trip through
/// window-state.conf unconditionally: that persisted format must stay
/// identical whether or not the feature is compiled in. Both
/// `backend::flatpak_session` (feature on) and `flatpak_session_stub`
/// (feature off) re-export this type, so callers keep importing it from
/// `backend::flatpak_session` either way.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum FlatpakScope {
    #[default]
    User,
    System,
}

impl FlatpakScope {
    pub const fn key(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "user" => Some(Self::User),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}
