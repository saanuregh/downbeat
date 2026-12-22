//! Giving up on a database that has gone silent. A host that vanishes, as in a failover, closes no
//! connection, so an answer that will never come would be awaited for good: Postgres's own
//! `statement_timeout` ends a statement, but its error cannot arrive either. The limit is on the
//! silence, not on the work, so work that keeps being answered may take as long as it needs.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use futures_util::task::AtomicWaker;
use tokio::time::Instant;

/// Runs `work`, giving up once nothing it waits for has moved it on for `limit`. A statement given
/// up may still have taken effect.
pub(crate) async fn answered<T>(limit: Duration, work: impl Future<Output = sqlx::Result<T>>) -> sqlx::Result<T> {
    let mut work = pin!(work);
    let mut silence = pin!(tokio::time::sleep(limit));
    let answer = Arc::new(Answer { arrived: AtomicBool::new(true), caller: AtomicWaker::new() });
    let waker = Waker::from(Arc::clone(&answer));
    poll_fn(|context| {
        // Registered before the flag is read, so an answer between the two still wakes the caller.
        answer.caller.register(context.waker());
        if answer.arrived.swap(false, Ordering::AcqRel) {
            if let Poll::Ready(done) = work.as_mut().poll(&mut Context::from_waker(&waker)) {
                return Poll::Ready(done);
            }
            // From the end of the poll, which may have run the product's code for a while.
            silence.as_mut().reset(Instant::now() + limit);
        }
        silence.as_mut().poll(context).map(|()| Err(silent_for(limit)))
    })
    .await
}

/// Wakes the caller for the work, and remembers that it was the work: the caller is also polled for
/// others beside it, such as the other side of a `join!`, which say nothing about this work.
struct Answer {
    arrived: AtomicBool,
    caller: AtomicWaker,
}

impl Wake for Answer {
    fn wake(self: Arc<Self>) {
        self.arrived.store(true, Ordering::Release);
        self.caller.wake();
    }
}

fn silent_for(limit: Duration) -> sqlx::Error {
    sqlx::Error::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("the database sent nothing for {limit:?}; the statement may still have taken effect"),
    ))
}

#[cfg(test)]
mod tests {
    use tokio::time::sleep;

    use super::*;

    const LIMIT: Duration = Duration::from_secs(75);

    #[tokio::test(start_paused = true)]
    async fn silence_ends_the_wait() {
        let began = Instant::now();
        let ended: sqlx::Result<()> = answered(LIMIT, std::future::pending()).await;
        assert_eq!(began.elapsed().as_secs(), 75);
        assert_eq!(
            ended.unwrap_err().to_string(),
            "error communicating with database: the database sent nothing for 75s; the statement may still have taken effect"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_sibling_does_not_hide_silence() {
        let began = Instant::now();
        let silent = async {
            let ended: sqlx::Result<()> = answered(LIMIT, std::future::pending()).await;
            (ended.is_err(), began.elapsed().as_secs())
        };
        let busy = async {
            for _ in 0..40 {
                sleep(Duration::from_secs(5)).await;
            }
        };
        assert_eq!(tokio::join!(silent, busy).0, (true, 75));
    }

    #[tokio::test(start_paused = true)]
    async fn twenty_slow_answers_are_not_cut() {
        let work = async {
            for _ in 0..20 {
                sleep(Duration::from_secs(60)).await;
            }
            Ok("done")
        };
        assert_eq!(answered(LIMIT, work).await.unwrap(), "done");
    }

    #[tokio::test]
    async fn long_synchronous_code_is_not_silence() {
        let work = async {
            std::thread::sleep(Duration::from_millis(300));
            sleep(Duration::from_millis(50)).await;
            Ok("done")
        };
        assert_eq!(answered(Duration::from_millis(200), work).await.unwrap(), "done");
    }
}
