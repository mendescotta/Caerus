// SPDX-License-Identifier: GPL-3.0-or-later
//! Generates the libxbps bindings from the headers of the build machine.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

const FUNCTIONS: &str = "xbps_(init|end|cmpver|pkg_name|pkgpattern_name|find_pkg_orphans\
    |rpool_(foreach|release|get_pkg)\
    |pkgdb_(foreach_cb|get_pkg|get_pkg_revdeps|get_pkg_files)\
    |transaction_(install_pkg|remove_pkg|update_packages|prepare)\
    |object_(retain|release)|string_cstring_nocopy|array_(count|get)\
    |dictionary_(all_keys|get|get_keysym|get_bool|get_uint64|keysym_cstring_nocopy))";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rustc-check-cfg=cfg(xbps_has_lock_fd)");
    let library = pkg_config::Config::new()
        .atleast_version("0.59")
        .probe("libxbps")
        .map_err(|error| format!("libxbps not found, install libxbps-devel: {error}"))?;

    // libclang may miss its own stddef.h when several versions are installed.
    let bindings = generate(&library.include_paths, None).or_else(|error| {
        compiler_headers()
            .and_then(|folder| generate(&library.include_paths, Some(&folder)).ok())
            .ok_or(error)
    })?;
    let bindings = bindings.to_string();
    if bindings.contains("pub lock_fd:") {
        println!("cargo:rustc-cfg=xbps_has_lock_fd");
    }
    let target = PathBuf::from(env::var("OUT_DIR")?).join("bindings.rs");
    fs::write(target, bindings)?;
    Ok(())
}

fn generate(
    includes: &[PathBuf],
    system: Option<&Path>,
) -> Result<bindgen::Bindings, bindgen::BindgenError> {
    bindgen::Builder::default()
        .header("wrapper.h")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .clang_arg("-D_GNU_SOURCE")
        .clang_args(includes.iter().map(|path| format!("-I{}", path.display())))
        .clang_args(system.map(|path| format!("-isystem{}", path.display())))
        .allowlist_function(FUNCTIONS)
        .allowlist_var("XBPS_FLAG_BESTMATCH")
        .default_enum_style(bindgen::EnumVariation::Rust {
            non_exhaustive: false,
        })
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
}

fn compiler_headers() -> Option<PathBuf> {
    let output = Command::new("cc")
        .arg("-print-file-name=include")
        .output()
        .ok()?;
    let folder = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    folder.join("stddef.h").is_file().then_some(folder)
}
