//! Running a loop on an interval in an engine process: the server's loops and the reaper's two
//! clocks.

use std::fmt::Display;
use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// Runs `body` every `period`, first at once, until stopped. A call that overruns pushes the next
/// one back rather than making up for the ticks it missed. A failure or a panic is logged under
/// `what`, and the loop runs again next time, so a periodic loop never dies.
pub(crate) async fn every<F, Fut, E>(period: Duration, stop: CancellationToken, what: &str, mut body: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), E>>,
    E: Display,
{
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            _ = tick.tick() => {
                let ran = crate::guard::guarded_async(what, async { body().await.map_err(|error| format!("{error:#}")) }).await;
                if let Err(error) = ran {
                    tracing::warn!(%error, "{what} failed; it will run again");
                }
            }
        }
    }
}
