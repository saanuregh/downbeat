/// Writes the start options' setters on a type, given `|this| <expression>` that yields an
/// `Option<&mut StartRequest>` from `this: &mut Self` (`None` when the request could not be built,
/// so the setters do nothing). `run.start`, `InAppClient` and `StartRequest` itself all use it, so
/// every way of starting a task offers the same options under the same names. Only this crate and
/// `downbeat` expand it, so it names `::chrono` directly.
#[doc(hidden)]
#[macro_export]
macro_rules! start_setters {
    (|$this:ident| $request:expr) => {
        /// The run's priority in its queue, any `i16`, in place of the task's limits; higher runs
        /// first. If the same work is already queued, that run keeps the higher of the two.
        #[must_use]
        pub fn priority(mut self, priority: i16) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.priority = Some(priority);
            }
            self
        }

        /// The run waits in the queue until this time.
        #[must_use]
        pub fn wait_until(mut self, at: ::chrono::DateTime<::chrono::Utc>) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.wait_until = Some(at);
            }
            self
        }

        /// A dry run, for a task marked `supports_dry_run`; any other task refuses it.
        #[must_use]
        pub fn dry_run(mut self) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.dry_run = true;
            }
            self
        }

        /// Start no children when the run ends.
        #[must_use]
        pub fn without_children(mut self) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.without_children = true;
            }
            self
        }

        /// Create a run even when the same work is already queued.
        #[must_use]
        pub fn even_if_queued(mut self) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.even_if_queued = true;
            }
            self
        }

        /// Run even when the task's conditions are false.
        #[must_use]
        pub fn ignore_conditions(mut self) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.ignore_conditions = true;
            }
            self
        }

        /// A timeout for this run only, in place of the task's, in whole seconds (at least one).
        #[must_use]
        pub fn timeout(mut self, timeout: ::std::time::Duration) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.timeout_seconds = Some(timeout.as_secs().max(1));
            }
            self
        }

        /// No timeout for this run.
        #[must_use]
        pub fn no_timeout(mut self) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.timeout_seconds = Some(0);
            }
            self
        }

        /// For a dated task: the date the run is for, in place of the default (the latest valid
        /// date, or the date of the run that starts it). The RPC and `InAppClient` refuse it for
        /// an undated task; `run.start` ignores it there.
        #[must_use]
        pub fn for_date(mut self, date: ::chrono::NaiveDate) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.for_date = Some(date);
            }
            self
        }
    };
}
