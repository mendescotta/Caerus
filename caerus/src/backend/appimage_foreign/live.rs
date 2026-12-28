// SPDX-License-Identifier: GPL-3.0-or-later
/// Prints what the scan finds in this account (reads only).
#[test]
#[ignore = "reads the real home directory; run with --ignored --nocapture"]
fn print_user_scan() {
    // Test builds count `#!` scripts as AppImages; leave them out here.
    let real = |app: &super::ForeignAppImage| {
        std::fs::read(&app.path).is_ok_and(|b| b.starts_with(b"\x7fELF"))
    };
    for app in super::scan_user().unwrap().into_iter().filter(real) {
        println!("{} — {}", app.name, app.path.display());
        for line in app.plan() {
            println!("    {line}");
        }
    }
}
