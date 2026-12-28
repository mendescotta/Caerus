// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[test]
fn icon_falls_back_through_the_candidates() {
    assert_eq!(pick_icon(|_| true), "firmware-symbolic");
    assert_eq!(
        pick_icon(|n| n == "computer-chip-symbolic"),
        "computer-chip-symbolic"
    );
    assert_eq!(
        pick_icon(|n| n == "application-x-firmware-symbolic"),
        "application-x-firmware-symbolic"
    );
    assert_eq!(pick_icon(|_| false), "computer-symbolic");
}

#[test]
#[ignore = "needs a display"]
fn page_builds_and_shows_a_selected_device() {
    crate::ui::run_on_gtk_thread(|| {
        let page = FirmwarePage::new();
        let inner = page.inner.clone();
        assert!(!page.is_installing());
        inner.state.borrow_mut().busy = Some(Busy::Install);
        assert!(page.is_installing());
        inner.state.borrow_mut().busy = None;
        {
            let mut state = inner.state.borrow_mut();
            state.devices = vec![FwDevice {
                id: "abc".into(),
                name: "Dock".into(),
                flags: 2,
                ..FwDevice::default()
            }];
            state.releases.insert(
                "abc".into(),
                vec![FwRelease {
                    version: "2".into(),
                    details_url: "javascript:alert(1)".into(),
                    ..FwRelease::default()
                }],
            );
            state.selected = Some("abc".into());
            state.loaded = true;
        }
        inner.rebuild_list();
        assert_eq!(inner.stack.visible_child_name().as_deref(), Some("content"));
        assert_eq!(inner.state.borrow().selected.as_deref(), Some("abc"));
        // Unsafe release links are shown as text, never as links.
        assert!(inner.detail.first_child().is_some());
        inner.state.borrow_mut().devices.clear();
        inner.rebuild_list();
        assert_eq!(inner.stack.visible_child_name().as_deref(), Some("empty"));
        assert_eq!(inner.state.borrow().selected, None);
    });
}
