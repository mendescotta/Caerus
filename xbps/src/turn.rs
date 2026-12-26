// SPDX-License-Identifier: GPL-3.0-or-later
//! libxbps keeps one repository pool per process, without a lock. Handles may
//! therefore exist in one thread at a time.

use std::marker::PhantomData;
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::{self, ThreadId};

static USER: Mutex<Option<(ThreadId, usize)>> = Mutex::new(None);
static FREE: Condvar = Condvar::new();

/// The right of this thread to use libxbps handles.
pub(crate) struct Turn(PhantomData<*const ()>);

impl Turn {
    /// Waits until no other thread has a handle.
    pub(crate) fn wait() -> Self {
        let thread = thread::current().id();
        let user = USER.lock().unwrap_or_else(PoisonError::into_inner);
        let mut user = FREE
            .wait_while(user, |user| user.is_some_and(|(id, _)| id != thread))
            .unwrap_or_else(PoisonError::into_inner);
        let handles = user.map_or(0, |(_, handles)| handles);
        *user = Some((thread, handles + 1));
        Self(PhantomData)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut user = USER.lock().unwrap_or_else(PoisonError::into_inner);
        *user = user
            .filter(|(_, handles)| *handles > 1)
            .map(|(thread, handles)| (thread, handles - 1));
        FREE.notify_all();
    }
}
