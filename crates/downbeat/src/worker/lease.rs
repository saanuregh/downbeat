//! Keeping a run's lease: a heartbeat every few seconds, carrying the latest progress and
//! checkpoint, and noticing when the run should stop; and storing what is still pending before the
//! run goes back to the queue.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::store::claim::{self, Held};

/// Why a held run must stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StopReason {
    /// A person asked; their name.
    CancelRequested(String),
    /// The fence moved: another worker or the reaper has the run now.
    Lost,
    /// No heartbeat has succeeded for a whole lease; the database may think the run is lost.
    Unreachable,
}

#[derive(Default)]
struct Pending {
    progress: Option<String>,
    checkpoint: Option<Value>,
    /// Counts every change, so a heartbeat clears only what it sent.
    changes: u64,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.progress.is_none() && self.checkpoint.is_none()
    }

    /// What is pending, and the change it was read at.
    fn read(&self) -> (Option<String>, Option<Value>, u64) {
        (self.progress.clone(), self.checkpoint.clone(), self.changes)
    }

    /// Clears what was sent, unless it changed since it was read.
    fn sent(&mut self, read_at: u64) {
        if self.changes == read_at {
            self.progress = None;
            self.checkpoint = None;
        }
    }
}

/// The lease keeper for one run.
pub(crate) struct Lease {
    pending: Arc<Mutex<Pending>>,
    pub(crate) stop: watch::Receiver<Option<StopReason>>,
    task: JoinHandle<()>,
    pool: PgPool,
    held: Held,
    length: Duration,
}

impl Lease {
    pub(crate) fn keep(pool: &PgPool, held: Held, heartbeat: Duration, length: Duration) -> Lease {
        let pending: Arc<Mutex<Pending>> = Arc::default();
        let (signal, stop) = watch::channel(None);
        let task = tokio::spawn(beat(pool.clone(), held, heartbeat, length, Arc::clone(&pending), signal));
        Lease { pending, stop, task, pool: pool.clone(), held, length }
    }

    /// Saved with the next heartbeat, or by `store_pending`.
    pub(crate) fn progress(&self, text: String) {
        let mut pending = self.pending.lock().expect("lease state");
        pending.progress = Some(text);
        pending.changes += 1;
    }

    /// Saved with the next heartbeat, or by `store_pending`.
    pub(crate) fn checkpoint(&self, state: Value) {
        let mut pending = self.pending.lock().expect("lease state");
        pending.checkpoint = Some(state);
        pending.changes += 1;
    }

    /// Stops the heartbeats and stores the progress and checkpoint still waiting for one, so what a
    /// call left just before it ended reaches the next call. Called before the run goes back to the
    /// queue, because that raises the fence and no later write of this hold can land. Nothing is
    /// written once the run is lost or the database unreachable.
    pub(crate) async fn store_pending(&mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
        if matches!(self.stopped(), Some(StopReason::Lost | StopReason::Unreachable)) {
            return;
        }
        let (progress, checkpoint, _) = {
            let pending = self.pending.lock().expect("lease state");
            if pending.is_empty() {
                return;
            }
            pending.read()
        };
        let stored = tokio::time::timeout(
            self.length,
            claim::heartbeat(&self.pool, self.held, self.length, progress.as_deref(), checkpoint.as_ref()),
        )
        .await;
        match stored {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(run_id = %self.held.run_id, %error, "storing the last progress and checkpoint failed");
            }
            Err(_) => {
                tracing::warn!(run_id = %self.held.run_id, "storing the last progress and checkpoint took longer than the lease");
            }
        }
    }

    /// Saves a checkpoint now. False when the run is no longer held.
    pub(crate) async fn checkpoint_now(&self, state: Value) -> sqlx::Result<bool> {
        Ok(claim::heartbeat(&self.pool, self.held, self.length, None, Some(&state)).await?.is_some())
    }

    pub(crate) fn stopped(&self) -> Option<StopReason> {
        self.stop.borrow().clone()
    }
}

impl Drop for Lease {
    /// A lease is never renewed by a slot that has gone, whatever way it went.
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn beat(
    pool: PgPool,
    held: Held,
    heartbeat: Duration,
    length: Duration,
    pending: Arc<Mutex<Pending>>,
    signal: watch::Sender<Option<StopReason>>,
) {
    // Timed from when a heartbeat that succeeded was sent, not from its reply, so the worker never
    // believes it holds the run for longer than the database does.
    let mut last_good_send = Instant::now();
    let mut next_beat = Instant::now() + heartbeat;
    loop {
        // Wake for the next beat, or when the lease would run out without one, whichever is first,
        // so any `heartbeat`, including one under a second, is kept exactly.
        tokio::time::sleep_until(next_beat.min(last_good_send + length)).await;
        if last_good_send.elapsed() >= length {
            let _ = signal.send(Some(StopReason::Unreachable));
            return;
        }
        if Instant::now() < next_beat {
            continue;
        }
        next_beat = Instant::now() + heartbeat;
        // Read, not taken: what a failed or cut-short heartbeat sent is still pending.
        let (progress, checkpoint, read_at) = pending.lock().expect("lease state").read();
        let sent = Instant::now();
        // A heartbeat that hangs (a half-open connection) must not outlast the lease.
        let within = length.saturating_sub(last_good_send.elapsed());
        let sent_heartbeat = tokio::time::timeout(
            within,
            claim::heartbeat(&pool, held, length, progress.as_deref(), checkpoint.as_ref()),
        )
        .await;
        match sent_heartbeat {
            Ok(Ok(Some(cancel))) => {
                last_good_send = sent;
                pending.lock().expect("lease state").sent(read_at);
                if let Some(by) = cancel {
                    let _ = signal.send(Some(StopReason::CancelRequested(by)));
                }
            }
            Ok(Ok(None)) => {
                let _ = signal.send(Some(StopReason::Lost));
                return;
            }
            Ok(Err(error)) => {
                tracing::warn!(run_id = %held.run_id, %error, "a heartbeat failed; trying again");
            }
            Err(_) => {
                tracing::warn!(run_id = %held.run_id, within = ?within, "a heartbeat got no answer within the lease; trying again");
            }
        }
    }
}
