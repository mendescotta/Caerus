//! Stand-in for `backend::flatpak_session` when the `flatpak` feature is
//! off. `FlatpakScope` still needs to round-trip through window-state.conf
//! unconditionally, so it keeps its real shape; `FlatpakSession` is never
//! constructed at runtime (nothing calls `flatpak_available()` true), so
//! its `Session` impl is unreachable scaffolding only.
use crate::backend::session::Session;
use crate::backend::transaction::DisconnectReason;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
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

#[allow(dead_code)]
pub struct FlatpakSession;

impl FlatpakSession {
    #[allow(dead_code)]
    pub fn new(_scope: FlatpakScope) -> Self {
        Self
    }
}

impl Session for FlatpakSession {
    fn connect_log(&self, _f: Box<dyn Fn(&str)>) -> u64 {
        0
    }
    fn disconnect_log(&self, _id: u64) {}
    fn connect_disconnected(&self, _f: Box<dyn Fn(DisconnectReason)>) -> u64 {
        0
    }
    fn disconnect_disconnected(&self, _id: u64) {}
    fn run_batch(&self, _commands: Vec<String>, _on_finished: Box<dyn FnOnce(bool)>) {}
}
