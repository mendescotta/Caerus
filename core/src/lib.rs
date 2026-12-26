// SPDX-License-Identifier: GPL-3.0-or-later
//! What Caerus and its root helper have to agree on: the lines they exchange,
//! and which names, addresses and files are acceptable.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod apk;
pub mod backend;
mod base64;
pub mod command;
mod der;
pub mod event;
pub mod fingerprint;
pub mod flatpak;
mod invalid;
pub mod observe;
pub mod pending;
pub mod plan;
pub mod process;
pub mod summary;
pub mod xbps_conf;

pub use invalid::Invalid;
