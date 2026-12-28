// SPDX-License-Identifier: GPL-3.0-or-later
use super::run::SystemActionGuard;
use super::*;

#[test]
fn unhooked_guard_lets_actions_start() {
    assert!(SystemActionGuard::default().begin());
}

#[test]
fn blocked_window_refuses_system_actions_and_never_ends_them() {
    let guard = SystemActionGuard::default();
    let ended = Rc::new(Cell::new(false));
    {
        let ended = ended.clone();
        guard.install(|| false, move || ended.set(true));
    }
    assert!(!guard.begin());
    assert!(!ended.get());
}

#[test]
fn started_system_action_marks_the_window_busy_until_it_ends() {
    let guard = SystemActionGuard::default();
    let busy = Rc::new(Cell::new(false));
    {
        let begin_busy = busy.clone();
        let end_busy = busy.clone();
        guard.install(
            move || {
                begin_busy.set(true);
                true
            },
            move || end_busy.set(false),
        );
    }
    assert!(guard.begin());
    assert!(busy.get());
    guard.end();
    assert!(!busy.get());
}

#[test]
fn an_app_without_details_still_reads_sensibly() {
    let bare = entry(&FlatpakApp {
        id: "org.example.Bare".into(),
        remote: "flathub".into(),
        ..FlatpakApp::default()
    });
    assert_eq!(bare.name, "org.example.Bare");
    assert_eq!(bare.summary, "org.example.Bare");
    assert_eq!(bare.developer, "flathub");
    assert_eq!(bare.category, "Uncategorized");
}
