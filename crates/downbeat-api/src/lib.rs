//! The control API of downbeat: the types its requests and responses use, and the signed tokens
//! every request carries.
//!
//! The scheduler, the Rust client and the console all depend on this crate, so a request is signed
//! and checked by the same code on both sides, and the wire types cannot drift apart.

mod keys;
mod token;
pub mod types;

pub use keys::{DEVELOPMENT_AUDIENCE, KeyError, PrivateKey, PublicKey, development_key};
pub use token::{Claims, LEEWAY_SECONDS, RequestBinding, Scope, TOKEN_TYPE, TokenError, sign, verify};

/// A job a program outside the product's binary may start, named with its input type, so the
/// compiler checks what is sent. Declare them with [`job_name!`] in a small crate the product's
/// services share; the scheduler still checks every input against the job's real type.
pub trait JobName: Copy {
    type Input: serde::Serialize;
    const NAME: &'static str;
}

/// Declares a job's name and input type for programs that start it through the control API:
/// `job_name!(pub send_report: ReportRequest);`.
#[macro_export]
macro_rules! job_name {
    ($vis:vis $name:ident: $input:ty) => {
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis struct $name;

        impl $crate::JobName for $name {
            type Input = $input;
            const NAME: &'static str = stringify!($name);
        }
    };
}

/// Builds one of the `#[non_exhaustive]` [`types`] outside this crate, written like a struct
/// literal (`with_defaults!(DayOff { schedule, reason: text })`): it starts from `Default` and sets
/// each named field, so the fields not named keep their defaults.
#[doc(hidden)]
#[macro_export]
macro_rules! with_defaults {
    ($type:ident { $($field:ident $(: $value:expr)?),* $(,)? }) => {{
        let mut built = $type::default();
        $( built.$field = $crate::with_defaults!(@value $field $(: $value)?); )*
        built
    }};
    (@value $field:ident : $value:expr) => { $value };
    (@value $field:ident) => { $field };
}

/// Writes the start options' setters on a type, given `|this| <expression>` that yields an
/// `Option<&mut StartRequest>` from `this: &mut Self` (`None` when the request could not be built,
/// so the setters do nothing). `run.start`, `InAppClient`, the client and `StartRequest` itself all
/// use it, so every way of starting a job offers the same options under the same names.
#[doc(hidden)]
#[macro_export]
macro_rules! start_setters {
    (|$this:ident| $request:expr) => {
        /// The run's priority in its queue, any `i16`, in place of the job's policy; higher runs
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
        pub fn not_before(mut self, at: ::chrono::DateTime<::chrono::Utc>) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.not_before = Some(at);
            }
            self
        }

        /// A dry run, for a job marked `supports_dry_run`; any other job refuses it.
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

        /// Run even when the job's conditions are false. Through the control API it needs
        /// `administer`.
        #[must_use]
        pub fn ignore_conditions(mut self) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.ignore_conditions = true;
            }
            self
        }

        /// A timeout for this run only, in place of the job's, in whole seconds (at least one).
        /// Through the control API it needs `administer`.
        #[must_use]
        pub fn timeout(mut self, timeout: ::std::time::Duration) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.timeout_seconds = Some(timeout.as_secs().max(1));
            }
            self
        }

        /// No timeout for this run. Through the control API it needs `administer`.
        #[must_use]
        pub fn no_timeout(mut self) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.timeout_seconds = Some(0);
            }
            self
        }

        /// For a dated job: the date the run is for, in place of the default (the latest valid
        /// date, or the date of the run that starts it). The control API refuses it for an
        /// undated job; `run.start` and `InAppClient` ignore it there.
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

/// The version of the control API this crate speaks. A console supports this one and the one before.
pub const API_VERSION: u32 = 1;

/// The header in which a scheduler reports the API version it speaks.
pub const VERSION_HEADER: &str = "downbeat-api-version";

/// The header an idempotent start request carries its key in.
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";
