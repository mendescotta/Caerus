// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep GTK on its low-memory Cairo renderer unless the user selects another backend.

pub(crate) fn configure_at_startup() {
    if std::env::var_os("GSK_RENDERER").is_none() {
        // Called at the start of main, before GTK initialization or any
        // worker thread exists, so nothing can be reading the environment
        // concurrently (the hazard that makes this `unsafe` in edition 2024).
        std::env::set_var("GSK_RENDERER", "cairo");
    }
}
