//! A value the console reads at most once a minute, for every reader of this server: what costs too much to
//! read at each refresh of each open page.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::Instant;

/// How old a held value may get.
const MAX_AGE: Duration = Duration::from_secs(60);

/// The value last read, and when. Readers who come while it is read wait for that one read.
pub(crate) struct Held<T> {
    last: Mutex<Option<(Instant, Arc<T>)>>,
}

impl<T> Default for Held<T> {
    fn default() -> Self {
        Held { last: Mutex::new(None) }
    }
}

impl<T> fmt::Debug for Held<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Held").finish_non_exhaustive()
    }
}

impl<T> Held<T> {
    /// The value, read again when it is a minute old. A failure is the asker's alone: nothing is held, and the
    /// next one asks again.
    pub(crate) async fn get<E>(&self, read: impl AsyncFnOnce() -> Result<T, E>) -> Result<Arc<T>, E> {
        let mut last = self.last.lock().await;
        if let Some((at, value)) = &*last
            && at.elapsed() < MAX_AGE
        {
            return Ok(Arc::clone(value));
        }
        *last = None;
        let value = Arc::new(read().await?);
        *last = Some((Instant::now(), Arc::clone(&value)));
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    async fn read(reads: &AtomicUsize) -> Result<usize, String> {
        tokio::time::sleep(Duration::from_millis(50)).await;
        Ok(reads.fetch_add(1, Ordering::SeqCst) + 1)
    }

    #[tokio::test(start_paused = true)]
    async fn readers_at_once_share_one_read_for_a_minute() {
        let (held, reads) = (Held::default(), AtomicUsize::new(0));
        let ask = || held.get(async || read(&reads).await);
        let (one, two, three) = tokio::join!(ask(), ask(), ask());
        assert_eq!([*one.unwrap(), *two.unwrap(), *three.unwrap()], [1, 1, 1]);
        tokio::time::advance(MAX_AGE.checked_sub(Duration::from_millis(1)).unwrap()).await;
        assert_eq!(*ask().await.unwrap(), 1, "not a minute old yet");
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(*ask().await.unwrap(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_read_is_not_held() {
        let (held, reads) = (Held::default(), AtomicUsize::new(0));
        let failed = held.get(async || Err::<usize, _>("the database did not answer".to_owned())).await;
        assert!(failed.is_err());
        assert_eq!(*held.get(async || read(&reads).await).await.unwrap(), 1);
    }
}
