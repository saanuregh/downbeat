//! The options every way of starting a job offers, written once: the setters, and the options a
//! start request asks for.

use chrono::{DateTime, Utc};

use crate::store::runs::Timeout;

/// What a person or program may choose for one run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct StartOptions {
    pub(crate) priority: Option<i16>,
    pub(crate) not_before: Option<DateTime<Utc>>,
    pub(crate) dry_run: bool,
    pub(crate) without_children: bool,
    pub(crate) even_if_queued: bool,
    pub(crate) ignore_conditions: bool,
    pub(crate) timeout: Option<Timeout>,
}

impl StartOptions {
    /// The options a request asks for, however it was made: through the RPC, by a job's
    /// `run.start`, or by `InAppClient`.
    pub(crate) fn from_request(request: &crate::rpc::types::StartRequest) -> Self {
        StartOptions {
            priority: request.priority,
            not_before: request.not_before,
            dry_run: request.dry_run,
            without_children: request.without_children,
            even_if_queued: request.even_if_queued,
            ignore_conditions: request.ignore_conditions,
            timeout: request.timeout_seconds.map(|seconds| {
                if seconds == 0 { Timeout::Never } else { Timeout::After(std::time::Duration::from_secs(seconds)) }
            }),
        }
    }

    /// The options that differ from a plain start, for the audit: `null` when there are none.
    pub(crate) fn chosen(&self) -> serde_json::Value {
        let mut chosen = serde_json::Map::new();
        if let Some(priority) = self.priority {
            chosen.insert("priority".into(), priority.into());
        }
        if let Some(not_before) = self.not_before {
            chosen.insert("not_before".into(), not_before.to_rfc3339().into());
        }
        for (name, set) in [
            ("dry_run", self.dry_run),
            ("without_children", self.without_children),
            ("even_if_queued", self.even_if_queued),
            ("ignore_conditions", self.ignore_conditions),
        ] {
            if set {
                chosen.insert(name.into(), true.into());
            }
        }
        match self.timeout {
            Some(Timeout::After(timeout)) => {
                chosen.insert("timeout".into(), crate::units::format_duration(timeout).into());
            }
            Some(Timeout::Never) => {
                chosen.insert("timeout".into(), "none".into());
            }
            None => {}
        }
        if chosen.is_empty() { serde_json::Value::Null } else { chosen.into() }
    }

    /// Rule 1 of "the same work is done once" does not apply to a deliberate run.
    pub(crate) fn deliberate(&self) -> bool {
        self.even_if_queued
            || self.dry_run
            || self.without_children
            || self.ignore_conditions
            || self.not_before.is_some()
            || self.timeout.is_some()
    }
}

/// Writes the start options' setters on a type, given `|this| <expression>` that yields an
/// `Option<&mut StartRequest>` from `this: &mut Self` (`None` when the request could not be built,
/// so the setters do nothing). `run.start`, `InAppClient` and `StartRequest` itself all use it, so
/// every way of starting a job offers the same options under the same names.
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

        /// Run even when the job's conditions are false.
        #[must_use]
        pub fn ignore_conditions(mut self) -> Self {
            let $this = &mut self;
            if let Some(request) = $request {
                request.ignore_conditions = true;
            }
            self
        }

        /// A timeout for this run only, in place of the job's, in whole seconds (at least one).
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

        /// For a dated job: the date the run is for, in place of the default (the latest valid
        /// date, or the date of the run that starts it). The RPC refuses it for an undated
        /// job; `run.start` and `InAppClient` ignore it there.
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

pub(crate) use start_setters;

#[cfg(test)]
mod tests {
    #[test]
    fn the_audit_names_only_the_options_chosen() {
        assert_eq!(super::StartOptions::default().chosen(), serde_json::Value::Null);
        let options = super::StartOptions { priority: Some(5), dry_run: true, ..Default::default() };
        assert_eq!(options.chosen(), serde_json::json!({ "priority": 5, "dry_run": true }));
    }
}
