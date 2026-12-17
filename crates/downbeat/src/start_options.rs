//! The options a start request asks for, as the engine reads them. Their setters, which every way
//! of starting a task offers, are `downbeat_client::start_setters!`; `InAppClient`'s typed start
//! writes its own `.dry_run()` and `.for_date(…)`, for the tasks that take them.

use jiff::Timestamp;

use crate::store::runs::Timeout;

/// What a person or program may choose for one run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct StartOptions {
    pub(crate) priority: Option<i16>,
    pub(crate) wait_until: Option<Timestamp>,
    pub(crate) dry_run: bool,
    pub(crate) without_children: bool,
    pub(crate) even_if_queued: bool,
    pub(crate) ignore_conditions: bool,
    pub(crate) timeout: Option<Timeout>,
}

impl StartOptions {
    /// The options a request asks for, however it was made: through the RPC or by
    /// `InAppClient`.
    pub(crate) fn from_request(request: &crate::rpc::types::StartRequest) -> Self {
        StartOptions {
            priority: request.priority,
            wait_until: request.wait_until,
            dry_run: request.dry_run,
            without_children: request.without_children,
            even_if_queued: request.even_if_queued,
            ignore_conditions: request.ignore_conditions,
            timeout: request.timeout_seconds.map(|seconds| {
                if seconds == 0 { Timeout::Never } else { Timeout::After(std::time::Duration::from_secs(seconds)) }
            }),
        }
    }

    /// The options that differ from a plain start, for the audit and to tell whether an
    /// idempotency key is used for the same request: `null` when there are none.
    pub(crate) fn chosen(&self) -> serde_json::Value {
        let mut chosen = serde_json::Map::new();
        if let Some(priority) = self.priority {
            chosen.insert("priority".into(), priority.into());
        }
        if let Some(wait_until) = self.wait_until {
            chosen.insert("wait_until".into(), wait_until.to_string().into());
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

    /// The same-work rule, that queued work is joined rather than made twice, does not apply to a deliberate run.
    pub(crate) fn deliberate(&self) -> bool {
        self.even_if_queued
            || self.dry_run
            || self.without_children
            || self.ignore_conditions
            || self.wait_until.is_some()
            || self.timeout.is_some()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_audit_names_only_the_options_chosen() {
        assert_eq!(super::StartOptions::default().chosen(), serde_json::Value::Null);
        let options = super::StartOptions { priority: Some(5), dry_run: true, ..Default::default() };
        assert_eq!(options.chosen(), serde_json::json!({ "priority": 5, "dry_run": true }));
    }
}
