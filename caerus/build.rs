// SPDX-License-Identifier: GPL-3.0-or-later
#![expect(clippy::expect_used, reason = "a failed build must stop")]
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=data/icons.gresource.xml");
    println!("cargo:rerun-if-changed=data/icons");
    let target = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo did not set OUT_DIR"))
        .join("caerus-icons.gresource");
    let status = Command::new("glib-compile-resources")
        .args(["--sourcedir=data/icons/hicolor", "--target"])
        .arg(target)
        .arg("data/icons.gresource.xml")
        .status()
        .expect("glib-compile-resources is required to build the embedded Caerus icons");
    assert!(
        status.success(),
        "could not compile the embedded Caerus icons"
    );
}
