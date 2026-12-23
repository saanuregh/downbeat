//! Calling the product's code outside a child: in the server role a schedule's input, a dates rule,
//! a callback; in the worker a run's conditions and link adapter. A
//! panic there must cost that one call, never the process, so each call is guarded.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};

use futures_util::FutureExt;

/// Calls `call`, turning a panic into an error that names `what`.
pub(crate) fn guarded<T>(what: &str, call: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    caught(what, call).and_then(|result| result)
}

/// Calls `call`, turning a panic into an error that names `what`, and keeping apart what the call
/// returned, so a caller can tell a panic from an error.
pub(crate) fn caught<T>(what: &str, call: impl FnOnce() -> T) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(call)).map_err(|panic| panicked(what, &*panic))
}

/// Awaits `call`, turning a panic into an error that names `what`.
pub(crate) async fn guarded_async<T>(what: &str, call: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    AssertUnwindSafe(call).catch_unwind().await.unwrap_or_else(|panic| Err(panicked(what, &*panic)))
}

thread_local! {
    /// Whether this thread's panics print nothing, while [`without_panic_messages`] runs.
    static SILENCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Calls `call` with this thread's panic messages hidden, for a caller that reports a panic
/// itself, so its default message would only repeat it. The hook that hides them wraps the
/// process's hook once and asks a flag of the thread, because swapping the process's hook for
/// each call loses other threads' messages, and two calls at once can leave it silent for good.
pub(crate) fn without_panic_messages<T>(call: impl FnOnce() -> T) -> T {
    /// Puts the thread's flag back as it was, even when `call` panics.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SILENCED.set(self.0);
        }
    }
    static WRAPPED: std::sync::Once = std::sync::Once::new();
    WRAPPED.call_once(|| {
        let printing = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !SILENCED.get() {
                printing(info);
            }
        }));
    });
    let _restore = Restore(SILENCED.replace(true));
    call()
}

/// The text of a panic in the code `what` names.
pub(crate) fn panicked(what: &str, panic: &(dyn std::any::Any + Send)) -> String {
    let message = panic_text(panic).unwrap_or_else(|| "no message".to_owned());
    format!("{what} panicked: {message}")
}

/// The text a panic was raised with, when it was raised with one.
pub(crate) fn panic_text(panic: &(dyn std::any::Any + Send)) -> Option<String> {
    panic.downcast_ref::<&str>().map(|text| (*text).to_owned()).or_else(|| panic.downcast_ref::<String>().cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_an_error() {
        let result: Result<(), String> = guarded("the input of schedule x", || panic!("boom"));
        assert_eq!(result, Err("the input of schedule x panicked: boom".to_owned()));
    }

    #[tokio::test]
    async fn a_panic_in_a_future_becomes_an_error() {
        let result: Result<(), String> = guarded_async("a dates rule", async { panic!("bang") }).await;
        assert_eq!(result, Err("a dates rule panicked: bang".to_owned()));
    }
}
