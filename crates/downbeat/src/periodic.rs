//! Loops an engine process keeps going: those on an interval, which are the server's and the reaper's
//! two clocks, and a worker's slots, which run until they are done.

use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::store::{ANSWER_WITHIN, answered};

/// Upper bound on backoff between consecutive periodic-loop failures during an outage.
const MAX_ERROR_BACKOFF: Duration = Duration::from_secs(30);

/// Runs `body` every `period`, first at once, until stopped. A call that overruns pushes the next
/// one back rather than making up for the ticks it missed. A call may take as long as the database
/// keeps answering it; one the database leaves in silence fails ([`answered`]). A failure or a
/// panic is logged under `what` and backs off exponentially up to [`MAX_ERROR_BACKOFF`] (resetting
/// on the first success), so a periodic loop never dies or spams logs during an outage.
pub(crate) async fn every<F, Fut>(period: Duration, stop: CancellationToken, what: &str, mut body: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = sqlx::Result<()>>,
{
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let max_backoff = MAX_ERROR_BACKOFF.max(period);
    let mut error_streak: u32 = 0;
    loop {
        if error_streak > 0 {
            let wait = period.saturating_mul(1_u32 << error_streak.saturating_sub(1).min(5)).min(max_backoff);
            tokio::select! {
                biased;
                () = stop.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
            tick.reset();
        } else {
            tokio::select! {
                biased;
                () = stop.cancelled() => return,
                _ = tick.tick() => {}
            }
        }
        let ran = crate::guard::guarded_async(what, async {
            answered(ANSWER_WITHIN, body()).await.map_err(|error| format!("{error:#}"))
        })
        .await;
        match ran {
            Ok(()) => error_streak = 0,
            Err(error) => {
                error_streak = error_streak.saturating_add(1);
                tracing::warn!(%error, "{what} failed; it will run again");
            }
        }
    }
}

/// Runs `body` until it returns, and again after a pause each time it panics, until stopped, so a
/// panic never ends what `what` names for good.
pub(crate) async fn restarted<F, Fut>(pause: Duration, stop: CancellationToken, what: &str, mut body: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    while !stop.is_cancelled() {
        let ran = crate::guard::guarded_async(what, async {
            body().await;
            Ok(())
        });
        let Err(error) = ran.await else { return };
        tracing::error!(%error, "{what} stopped and starts again");
        tokio::select! {
            biased;
            () = stop.cancelled() => return,
            () = tokio::time::sleep(pause) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn every_stops_immediately_when_cancelled_after_overrunning_period() {
        let (runs, stop) = (AtomicU32::new(0), CancellationToken::new());
        every(Duration::from_secs(1), stop.clone(), "a test", || {
            let runs = &runs;
            let stop = stop.clone();
            async move {
                runs.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(5)).await;
                stop.cancel();
                Ok(())
            }
        })
        .await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn every_does_not_run_when_already_cancelled() {
        let (runs, stop) = (AtomicU32::new(0), CancellationToken::new());
        stop.cancel();
        every(Duration::from_secs(1), stop, "a test", || async {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await;
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicking_body_starts_again_until_it_returns() {
        let runs = AtomicU32::new(0);
        restarted(Duration::from_secs(1), CancellationToken::new(), "a test", || async {
            assert!(runs.fetch_add(1, Ordering::SeqCst) == 2, "the first two runs panic");
        })
        .await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicking_body_does_not_start_again_once_stopped() {
        let (runs, stop) = (AtomicU32::new(0), CancellationToken::new());
        restarted(Duration::from_secs(1), stop.clone(), "a test", || async {
            runs.fetch_add(1, Ordering::SeqCst);
            stop.cancel();
            panic!("as it stops");
        })
        .await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }
}
