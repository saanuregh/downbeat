//! Keeping a run's lease: a heartbeat every few seconds, carrying the latest progress, and noticing
//! when the run should stop; and storing a checkpoint, fenced.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::store::claim::{self, Held};
use crate::store::{LEASE_ANSWER_WITHIN, answered};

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

/// The lease keeper for one run.
pub(crate) struct Lease {
    /// The latest progress no heartbeat has saved yet.
    progress: Arc<Mutex<Option<String>>>,
    pub(crate) stop: watch::Receiver<Option<StopReason>>,
    heartbeat_loop: JoinHandle<()>,
    /// Separate from the heartbeat pool so rapid `run.checkpoint()` traffic cannot starve heartbeats
    /// across healthy slots.
    checkpoints: PgPool,
    held: Held,
}

impl Lease {
    /// Keeps the lease the claim sent at `claimed` took, for `length` from then.
    pub(crate) fn keep(
        leases: &PgPool,
        checkpoints: &PgPool,
        held: Held,
        heartbeat: Duration,
        length: Duration,
        claimed: Instant,
    ) -> Lease {
        let progress: Arc<Mutex<Option<String>>> = Arc::default();
        let (signal, stop) = watch::channel(None);
        let beating = Beating { pool: leases.clone(), held, heartbeat, length, claimed };
        let heartbeat_loop = tokio::spawn(beat(beating, Arc::clone(&progress), signal));
        Lease { progress, stop, heartbeat_loop, checkpoints: checkpoints.clone(), held }
    }

    /// Saved with the next heartbeat. Progress left when the call ends is not saved.
    pub(crate) fn progress(&self, text: String) {
        *self.progress.lock().expect("lease progress") = Some(text);
    }

    /// Stores a checkpoint now. False when the run is no longer held, so nothing was stored.
    pub(crate) async fn checkpoint(&self, state: &Value) -> sqlx::Result<bool> {
        claim::store_checkpoint(&self.checkpoints, self.held, state).await
    }
}

impl Drop for Lease {
    /// A lease is never renewed by a slot that has gone, whatever way it went.
    fn drop(&mut self) {
        self.heartbeat_loop.abort();
    }
}

/// What the heartbeats of one run need.
struct Beating {
    pool: PgPool,
    held: Held,
    heartbeat: Duration,
    length: Duration,
    /// When the claim that took the lease was sent.
    claimed: Instant,
}

/// How quickly a failed heartbeat retries: fast enough that even at the minimum valid lease
/// (`lease == 2 * heartbeat`), a transient database blip gets retries before the lease runs out,
/// without busy-spinning in the final milliseconds of the lease.
fn retry_delay(heartbeat: Duration, remaining: Duration) -> Duration {
    const MIN_RETRY: Duration = Duration::from_millis(50);
    const MAX_RETRY: Duration = Duration::from_secs(2);
    (heartbeat / 4).clamp(MIN_RETRY, MAX_RETRY).min(remaining / 2).max(MIN_RETRY)
}

/// Sends heartbeats until the run is lost or the database unreachable.
async fn beat(beating: Beating, progress: Arc<Mutex<Option<String>>>, signal: watch::Sender<Option<StopReason>>) {
    let Beating { pool, held, heartbeat, length, claimed } = beating;
    // Timed from when the claim or a heartbeat that succeeded was sent, not from its reply, so the
    // worker never believes it holds the run for longer than the database does.
    let mut last_good_send = claimed;
    let mut next_beat = claimed + heartbeat;
    let mut cancel_sent = false;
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
        let sending = progress.lock().expect("lease progress").take();
        let sent = Instant::now();
        // Given up after a silence far shorter than the default lease, so others can still be sent, and
        // never outlasting the lease, which a short one may spend on a single silent heartbeat.
        let within = length.saturating_sub(last_good_send.elapsed());
        let heartbeat_sent = claim::heartbeat(&pool, held, length, sending.as_deref());
        let sent_heartbeat = tokio::time::timeout(within, answered(LEASE_ANSWER_WITHIN, heartbeat_sent)).await;
        match sent_heartbeat {
            Ok(Ok(Some(cancel))) => {
                last_good_send = sent;
                next_beat = sent + heartbeat;
                if let Some(by) = cancel
                    && !cancel_sent
                {
                    cancel_sent = true;
                    let _ = signal.send(Some(StopReason::CancelRequested(by)));
                }
                continue;
            }
            Ok(Ok(None)) => {
                let _ = signal.send(Some(StopReason::Lost));
                return;
            }
            Ok(Err(error)) => {
                let remaining = length.saturating_sub(last_good_send.elapsed());
                next_beat = Instant::now() + retry_delay(heartbeat, remaining);
                tracing::warn!(run_id = %held.run_id, %error, "a heartbeat failed; trying again");
            }
            Err(_) => {
                tracing::warn!(run_id = %held.run_id, within = ?within, "a heartbeat got no answer within the lease");
                let _ = signal.send(Some(StopReason::Unreachable));
                return;
            }
        }
        // Not saved: the next heartbeat sends it, unless the function reported newer progress.
        if let Some(text) = sending {
            progress.lock().expect("lease progress").get_or_insert(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_heartbeat_retries_before_minimum_valid_lease_runs_out() {
        // At `lease == 2 * heartbeat`, a failure at the first beat leaves `heartbeat` remaining;
        // retry delay must be well below `remaining` so transient blips get multiple retries.
        let delay = retry_delay(Duration::from_secs(15), Duration::from_secs(15));
        assert_eq!(delay, Duration::from_secs(2));
        assert!(retry_delay(Duration::from_millis(200), Duration::from_millis(200)) <= Duration::from_millis(50));
        assert_eq!(retry_delay(Duration::from_secs(15), Duration::from_millis(20)), Duration::from_millis(50));
    }
}
