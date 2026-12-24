/// Writes the start options' setters on a type, given `|this| <expression>` that yields an
/// `Option<&mut StartRequest>` from `this: &mut Self` (`None` when the request could not be built,
/// so the setters do nothing). Every way of starting a task expands it, so each offers the same
/// options under the same names. Only this crate and `downbeat` expand it, so it names
/// `$crate::jiff` directly.
///
/// - `start_setters!(|this| …)`, for a start by name (`StartRequest`, `ClientStart`): every option,
///   with `.dry_run()` and `.for_date(…)` checked by the server.
/// - `start_setters!(common, |this| …)`, for a typed start (`InAppClient`): every option
///   but those two, which the typed start writes for the tasks that take them.
#[doc(hidden)]
#[macro_export]
macro_rules! start_setters {
    (|$this:ident| $request:expr) => {
        $crate::start_setters!(common, |$this| $request);
        $crate::start_setters!(@each |$this| $request =>
            /// A dry run; only a task that takes `DryRun` accepts one, and the server refuses it for
            /// any other task.
            fn dry_run() { dry_run = true }
            /// The date the run is for, in place of the default (the latest valid date).
            fn for_date(date: $crate::jiff::civil::Date) { for_date = Some(date) }
        );
    };
    (common, |$this:ident| $request:expr) => {
        $crate::start_setters!(@each |$this| $request =>
            /// The run's priority in its queue, any `i16`, in place of the task's limits; higher runs
            /// first. If the same work is already queued, that run keeps the higher of the two.
            fn priority(priority: i16) { priority = Some(priority) }
            /// The run waits in the queue until this time.
            fn wait_until(at: $crate::jiff::Timestamp) { wait_until = Some(at) }
            /// Start no children when the run ends.
            fn without_children() { without_children = true }
            /// Create a run even when the same work is already queued.
            fn even_if_queued() { even_if_queued = true }
            /// Run even when the task's conditions are false.
            fn ignore_conditions() { ignore_conditions = true }
            /// A timeout for this run only, in place of the task's, in whole seconds (at least one);
            /// `no_timeout` is for none.
            fn timeout(timeout: ::std::time::Duration) { timeout_seconds = Some(timeout.as_secs().max(1)) }
            /// No timeout for this run.
            fn no_timeout() { timeout_seconds = Some(0) }
        );
    };
    (@each |$this:ident| $request:expr => $(
        $(#[$doc:meta])*
        fn $name:ident($($arg:ident: $ty:ty)?) { $field:ident = $value:expr }
    )*) => {
        $(
            $(#[$doc])*
            #[must_use]
            pub fn $name(mut self $(, $arg: $ty)?) -> Self {
                let $this = &mut self;
                if let Some(request) = $request {
                    request.$field = $value;
                }
                self
            }
        )*
    };
}
