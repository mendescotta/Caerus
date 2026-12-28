// SPDX-License-Identifier: GPL-3.0-or-later
//! Questions about packages that the worker answers later.
use super::{Cmd, PackageStore};
use crate::backend::package::PackageExtraInfo;
use crate::backend::transaction_preview::{PreviewOp, TransactionError, TransactionPreview};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

impl PackageStore {
    fn request<T: Send + 'static>(
        &self,
        make_cmd: impl FnOnce(mpsc::Sender<T>) -> Cmd,
        on_reply: impl FnOnce(Option<T>) + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        if self.inner.cmd_tx.send(make_cmd(tx)).is_err() {
            on_reply(None);
            return;
        }
        let cb = Cell::new(Some(Box::new(on_reply) as Box<dyn FnOnce(Option<T>)>));
        glib::source::timeout_add_local(Duration::from_millis(15), move || match rx.try_recv() {
            Ok(v) => {
                if let Some(f) = cb.take() {
                    f(Some(v));
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(f) = cb.take() {
                    f(None);
                }
                glib::ControlFlow::Break
            }
        });
    }

    pub fn get_deps_async(&self, pkgname: &str, f: impl FnOnce(Option<Vec<String>>) + 'static) {
        let name = pkgname.to_string();
        self.request(|tx| Cmd::GetDeps(name, tx), move |r| f(r.flatten()));
    }

    pub fn get_rdeps_async(&self, pkgname: &str, f: impl FnOnce(Option<Vec<String>>) + 'static) {
        let name = pkgname.to_string();
        self.request(|tx| Cmd::GetRdeps(name, tx), move |r| f(r.flatten()));
    }

    pub fn get_files_async(&self, pkgname: &str, f: impl FnOnce(Option<Vec<String>>) + 'static) {
        let name = pkgname.to_string();
        self.request(|tx| Cmd::GetFiles(name, tx), move |r| f(r.flatten()));
    }

    pub fn get_extra_info_async(
        &self,
        pkgname: &str,
        f: impl FnOnce(Option<PackageExtraInfo>) + 'static,
    ) {
        let name = pkgname.to_string();
        self.request(|tx| Cmd::GetExtraInfo(name, tx), move |r| f(r.flatten()));
    }

    pub fn get_missing_deps_async(
        &self,
        pkgname: &str,
        f: impl FnOnce(Option<Vec<String>>) + 'static,
    ) {
        let mut snapshot = HashMap::new();
        self.for_each(|o| {
            let p = o.pkg();
            snapshot.insert(p.name.clone(), p.state);
        });
        let name = pkgname.to_string();
        self.request(
            |tx| Cmd::GetMissingDeps(name, snapshot, tx),
            move |r| f(r.flatten()),
        );
    }

    pub fn get_rdeps_transitive_async(
        &self,
        pkgname: &str,
        f: impl FnOnce(Option<Vec<(String, String)>>) + 'static,
    ) {
        self.get_rdeps_transitive_many_async(vec![pkgname.to_string()], f);
    }

    pub fn get_rdeps_transitive_many_async(
        &self,
        pkgnames: Vec<String>,
        f: impl FnOnce(Option<Vec<(String, String)>>) + 'static,
    ) {
        self.request(
            |tx| Cmd::GetRdepsTransitiveMany(pkgnames, tx),
            move |r| f(r.flatten()),
        );
    }

    pub fn preview_transaction_async(
        &self,
        ops: Vec<PreviewOp>,
        f: impl FnOnce(Option<Result<TransactionPreview, TransactionError>>) + 'static,
    ) {
        if ops
            .iter()
            .any(|op| !matches!(op, PreviewOp::Remove(_) | PreviewOp::Purge(_)))
        {
            if let Some(warning) = self.candidate_warning() {
                f(Some(Err(TransactionError::Other(warning))));
                return;
            }
        }
        self.request(|tx| Cmd::PreviewTransaction(ops, tx), f);
    }
}
