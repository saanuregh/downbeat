//! The definition's state: one value of the product's type, such as a struct holding a database
//! pool, that tasks take by reference. It is built lazily, at most once per process, the first time
//! a task there that takes it is called.

use std::any::type_name;
use std::fmt::Display;
use std::future::Future;

use futures_util::future::BoxFuture;
use tokio::sync::OnceCell;

use crate::task::TaskError;

type Build<S> = Box<dyn Fn() -> BoxFuture<'static, Result<S, String>> + Send + Sync>;

/// How to build the state, and its value once built in this process. Shared by every task that
/// takes the state, through the body `#[task]` generates for it.
pub struct LazyState<S> {
    build: Build<S>,
    built: OnceCell<S>,
}

impl<S> std::fmt::Debug for LazyState<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyState")
            .field("type", &type_name::<S>())
            .field("built", &self.built.initialized())
            .finish_non_exhaustive()
    }
}

impl<S: Send + Sync + 'static> LazyState<S> {
    pub(crate) fn new<F, Fut, E>(build: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<S, E>> + Send + 'static,
        E: Display,
    {
        let build: Build<S> = Box::new(move || {
            let building = build();
            Box::pin(async move { building.await.map_err(|error| error.to_string()) })
        });
        LazyState { build, built: OnceCell::new() }
    }

    /// Wraps an already-built state value for in-memory testing (`Simulator::with_state`).
    #[cfg(feature = "testing")]
    pub(crate) fn from_value(value: S) -> Self {
        let build: Build<S> = Box::new(|| Box::pin(async { Err("pre-built state cannot be rebuilt".to_owned()) }));
        LazyState { build, built: OnceCell::from(value) }
    }
}

impl<S> LazyState<S> {
    /// The state, built on first use; used by the code `#[task]` generates. A failed build is not
    /// kept, so the next call in this process tries again.
    #[doc(hidden)]
    pub async fn get(&self) -> Result<&S, TaskError> {
        self.built
            .get_or_try_init(|| (self.build)())
            .await
            .map_err(|error| TaskError::from(format!("building {} failed: {error}", type_name::<S>())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn builds_the_state_once_on_first_use() {
        static BUILDS: AtomicUsize = AtomicUsize::new(0);
        let state = LazyState::new(|| async {
            BUILDS.fetch_add(1, Ordering::SeqCst);
            Ok::<_, std::convert::Infallible>(42_u32)
        });
        assert_eq!(BUILDS.load(Ordering::SeqCst), 0);
        let (first, second) = tokio::join!(state.get(), state.get());
        assert_eq!((*first.unwrap(), *second.unwrap()), (42, 42));
        assert_eq!(*state.get().await.unwrap(), 42);
        assert_eq!(BUILDS.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_build_names_the_type_and_is_tried_again() {
        static BUILDS: AtomicUsize = AtomicUsize::new(0);
        let state = LazyState::new(|| async {
            if BUILDS.fetch_add(1, Ordering::SeqCst) == 0 { Err("closed") } else { Ok(7_u8) }
        });
        let error = state.get().await.unwrap_err();
        assert!(format!("{error:?}").contains("building u8 failed: closed"), "{error:?}");
        assert_eq!(*state.get().await.unwrap(), 7);
    }
}
