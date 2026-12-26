// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use caerus_helper::{session, system};
use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    if !system::is_root() {
        eprintln!("caerus-helper: must run as root");
        return ExitCode::FAILURE;
    }
    session::serve(system::backend(), io::stdin().lock(), &mut io::stdout());
    ExitCode::SUCCESS
}
