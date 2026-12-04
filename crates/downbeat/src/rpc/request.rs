//! The RPC's methods: one [`Request`] variant per operation, with the params it takes.

use crate::rpc::types::{
    BackfillRequest, MarkSucceededRequest, OverrideRequest, PauseKind, PauseRequest, RunsQuery, StartRequest,
};
use chrono::NaiveDate;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use uuid::Uuid;

/// Declares [`Request`] and the list of its method names from one table, so a name is written once.
macro_rules! methods {
    ($($(#[$attribute:meta])* $method:literal => $variant:ident $params:tt,)*) => {
        /// One call: the JSON-RPC `method` and its `params`, which must be an object.
        ///
        /// Params are read strictly: a field a method does not take is refused, so a typo cannot
        /// silently change what a call does. A changing method takes `preview` (default `false`):
        /// with `true` it changes nothing and answers a `Preview` of what it would do.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "method", content = "params", deny_unknown_fields)]
        #[non_exhaustive]
        pub enum Request {
            $(
                $(#[$attribute])*
                #[serde(rename = $method)]
                $variant $params,
            )*
        }

        impl Request {
            /// Every method's name, as JSON-RPC writes it.
            pub const METHODS: &'static [&'static str] = &[$($method),*];

            /// This call's method name.
            pub fn method(&self) -> &'static str {
                match self {
                    $(Request::$variant { .. } => $method,)*
                }
            }
        }
    };
}

methods! {
    /// Every job in the definition: `Vec<JobView>`.
    "jobs.list" => JobsList {},
    /// One job: `JobView`.
    "jobs.get" => JobsGet { name: String },
    /// Starts a job: `Started`. A start with the `idempotency_key` of an earlier one by the same
    /// caller answers that start's run.
    "jobs.start" => JobsStart {
        name: String,
        #[serde(default)]
        request: StartRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Every pipeline, with its newest chains: `Vec<PipelineView>`.
    "pipelines.list" => PipelinesList {},
    /// One pipeline: `PipelineView`.
    "pipelines.get" => PipelinesGet { name: String },
    /// One chain's runs, and why a job it could reach has none: `ChainView`.
    "chains.get" => ChainsGet { id: Uuid },
    /// Stops everything queued or running in a chain: `Done`.
    "chains.cancel" => ChainsCancel {
        id: Uuid,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// A page of runs, unfinished first, each part newest first: `Page<RunView>`. The params are
    /// the query's own fields (`status`, `job`, `limit`, `cursor`, …).
    #[serde(serialize_with = "runs_query")]
    "runs.list" => RunsList(RunsQuery),
    /// One run: `RunView`.
    "runs.get" => RunsGet { id: Uuid },
    /// `Done`.
    "runs.cancel" => RunsCancel {
        id: Uuid,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// The same job and input again, in the same chain, which then continues: `Done`.
    "runs.retry" => RunsRetry {
        id: Uuid,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Records a failed run as succeeded, after its data was fixed by hand: `Done`.
    "runs.mark_succeeded" => RunsMarkSucceeded {
        id: Uuid,
        request: MarkSucceededRequest,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Looks at a waiting run again at once: `Done`.
    "runs.check_now" => RunsCheckNow {
        id: Uuid,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Every occurrence of every schedule on a date, default today: `CalendarDay`.
    "calendar.get" => CalendarGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        date: Option<NaiveDate>,
    },
    /// Every schedule, or one job's: `Vec<ScheduleView>`.
    "schedules.list" => SchedulesList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job: Option<String>,
    },
    /// Starts a schedule's job now, with the input the schedule gives an occurrence now: `Started`.
    "schedules.run_now" => SchedulesRunNow {
        name: String,
        #[serde(default)]
        request: StartRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Queues, with their workers and why their runs wait: `Vec<QueueView>`.
    "queues.list" => QueuesList {},
    /// The active pauses, the pause of everything first: `Page<ActivePause>`.
    "pauses.list" => PausesList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    /// Pauses a schedule, job or queue, named by `name`, or everything (`kind` `all`, no
    /// `name`): `Done`.
    "pauses.put" => PausesPut {
        kind: PauseKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        request: PauseRequest,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Ends a pause, named as `pauses.put` names it: `Done`.
    "pauses.delete" => PausesDelete {
        kind: PauseKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Dated overrides from 30 days ago on, by date and then schedule: `Page<OverrideView>`.
    "overrides.list" => OverridesList {
        /// Only the overrides of this date.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        date: Option<NaiveDate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    /// Turns one date of some schedules off: `Done`, with the new overrides' ids.
    "overrides.add" => OverridesAdd {
        request: OverrideRequest,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// `Done`.
    "overrides.remove" => OverridesRemove {
        id: i64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Backfills, newest first: `Page<BackfillView>`.
    "backfills.list" => BackfillsList {
        /// Only this job's backfills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    /// A dated job run for each of its dates in a range: `Done`, with the backfill's id.
    "backfills.start" => BackfillsStart {
        request: BackfillRequest,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// `Done`.
    "backfills.cancel" => BackfillsCancel {
        id: i64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// The audit trail, newest first: `Page<AuditEntry>`.
    "audit.list" => AuditList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    /// The daily report over the last `days` days: `Report`.
    "report.get" => ReportGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        days: Option<u32>,
    },
}

/// Writes a [`RunsQuery`] as the params `runs.list` reads: its filters, `limit` and `cursor`.
fn runs_query<S: Serializer>(query: &RunsQuery, serializer: S) -> Result<S::Ok, S::Error> {
    let filters = query.filters();
    let mut map = serializer.serialize_map(None)?;
    for (name, value) in &filters {
        map.serialize_entry(name, value)?;
    }
    if let Some(limit) = query.page.limit {
        map.serialize_entry("limit", &limit)?;
    }
    if let Some(cursor) = &query.page.cursor {
        map.serialize_entry("cursor", cursor)?;
    }
    map.end()
}

#[cfg(test)]
mod tests {
    use crate::rpc::types::RunStatus;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_runs_query_is_written_as_the_params_it_is_read_from() {
        let query = RunsQuery::new().status(RunStatus::Failed).input("day", "2026-11-08").limit(7).cursor("u_1_x");
        let written = serde_json::to_value(Request::RunsList(query.clone())).unwrap();
        assert_eq!(
            written,
            json!({ "method": "runs.list", "params": {
                "status": "failed", "input": "day=2026-11-08", "limit": 7, "cursor": "u_1_x"
            } })
        );
        assert_eq!(serde_json::from_value::<Request>(written).unwrap(), Request::RunsList(query));
    }

    #[test]
    fn every_method_is_listed_once() {
        let mut names = Request::METHODS.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Request::METHODS.len());
    }
}
