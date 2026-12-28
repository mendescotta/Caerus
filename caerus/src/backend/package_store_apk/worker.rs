// SPDX-License-Identifier: GPL-3.0-or-later
//! The thread that runs `apk`, and what it is asked.
use super::details::{extra, info, installed_reverse_dependencies, transitive_rdeps};
use super::inventory::load;
use super::preview::preview;
use crate::backend::package::{Package, PackageExtraInfo};
use crate::backend::transaction_preview::{PreviewOp, TransactionError, TransactionPreview};
use std::process::Command;
use std::sync::mpsc;

pub(super) enum ResultMsg {
    Packages(Result<Vec<Package>, String>),
}

pub(super) enum Cmd {
    Reload,
    Deps(String, mpsc::Sender<Option<Vec<String>>>),
    Rdeps(String, mpsc::Sender<Option<Vec<String>>>),
    Files(String, mpsc::Sender<Option<Vec<String>>>),
    Extra(String, mpsc::Sender<Option<PackageExtraInfo>>),
    Missing(mpsc::Sender<Option<Vec<String>>>),
    RdepsMany(Vec<String>, mpsc::Sender<Option<Vec<(String, String)>>>),
    Preview(
        Vec<PreviewOp>,
        mpsc::Sender<Result<TransactionPreview, TransactionError>>,
    ),
    Stop,
}

pub(super) fn run(args: &[&str]) -> Result<String, String> {
    let o = Command::new("apk")
        .args(args)
        .output()
        .map_err(|e| format!("could not run apk: {e}"))?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).trim().into());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

pub(super) fn worker(rx: mpsc::Receiver<Cmd>, out: mpsc::Sender<ResultMsg>) {
    while let Ok(c) = rx.recv() {
        match c {
            Cmd::Reload => {
                // The page that asked may be closed.
                let _ = out.send(ResultMsg::Packages(load()));
            }
            Cmd::Deps(n, t) => {
                // The page that asked may be closed.
                let _ = t.send(info(&n, "--depends"));
            }
            Cmd::Rdeps(n, t) => {
                // The page that asked may be closed.
                let _ = t.send(
                    installed_reverse_dependencies()
                        .map(|mut graph| graph.remove(&n).unwrap_or_default()),
                );
            }
            Cmd::Files(n, t) => {
                // The page that asked may be closed.
                let _ = t.send(info(&n, "--contents"));
            }
            Cmd::Extra(n, t) => {
                // The page that asked may be closed.
                let _ = t.send(extra(&n));
            }
            Cmd::Missing(t) => {
                // APK's solver handles dependency closure and reports it in
                // the transaction preview; the XBPS-specific checklist does
                // not apply here.
                let _ = t.send(None);
            }
            Cmd::RdepsMany(ns, t) => {
                // The page that asked may be closed.
                let _ = t.send(
                    installed_reverse_dependencies().map(|graph| transitive_rdeps(&graph, &ns)),
                );
            }
            Cmd::Preview(ops, t) => {
                // The page that asked may be closed.
                let _ = t.send(preview(&ops));
            }
            Cmd::Stop => break,
        }
    }
}
