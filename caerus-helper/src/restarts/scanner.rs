// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Environment, Report, Snapshot};
use std::sync::{Arc, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Added to the limit of a scan, which looks at the time only between files.
const GRACE: Duration = Duration::from_secs(1);

/// Runs one scan at a time beside the helper and gives up on slow ones.
pub struct Scanner {
    pub limit: Duration,
    /// Alive as long as a scan is, also one that was given up on.
    running: Weak<()>,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new(Duration::from_secs(4))
    }
}

impl Scanner {
    pub fn new(limit: Duration) -> Self {
        let running = Weak::new();
        Self { limit, running }
    }

    pub fn record(&mut self, environment: &Environment) -> Snapshot {
        let environment = environment.clone();
        let snapshot = self.run(move |deadline| Snapshot::take(&environment, deadline));
        snapshot.unwrap_or_else(Snapshot::incomplete)
    }

    pub fn compare(&mut self, environment: &Environment, before: Snapshot) -> Report {
        let environment = environment.clone();
        let report = self.run(move |deadline| Report::new(&environment, &before, deadline));
        report.unwrap_or_else(Report::incomplete)
    }

    /// `None` if the work was not done in time or an earlier one is stuck.
    pub fn run<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(Instant) -> T + Send + 'static,
    ) -> Option<T> {
        if self.running.upgrade().is_some() {
            return None;
        }
        let running = Arc::new(());
        self.running = Arc::downgrade(&running);
        let limit = self.limit;
        let (sender, receiver) = mpsc::channel();
        let scan = move || {
            let result = work(Instant::now() + limit);
            drop(running);
            // Nobody waits any more if it took too long.
            let _ = sender.send(result);
        };
        let builder = thread::Builder::new().name("restart-scan".into());
        builder.spawn(scan).ok()?;
        receiver.recv_timeout(limit + GRACE).ok()
    }
}
