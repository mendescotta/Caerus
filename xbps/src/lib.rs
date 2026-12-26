// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe access to the parts of libxbps that Caerus uses.
#![deny(unsafe_code)]

mod object;
#[expect(unsafe_code, reason = "calls into libxbps")]
mod sys;
mod turn;

pub use sys::{
    Handle, Location, Object, Repository, compare_versions, dependency_name, package_name,
};
