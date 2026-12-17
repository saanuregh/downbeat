//! The RPC's methods: one [`Request`] variant per operation, with the params it takes.

use crate::types::{
    BackfillRequest, MarkSucceededRequest, OverrideRequest, PageRequest, PauseKind, PauseRequest, RunsQuery,
    StartRequest,
};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Declares [`Request`] and the list of its method names from one table, so a name is written once.
macro_rules! methods {
    ($($(#[$attribute:meta])* $method:literal => $variant:ident $params:tt,)*) => {
        /// One call: the JSON-RPC `method` and its `params`, which must be an object.
        ///
        /// Params are read strictly: a field a method does not take is refused, so a typo cannot
        /// silently change what a call does. A changing method whose effect depends on the data
        /// takes `preview` (default `false`): with `true` it changes nothing and answers a `Preview`
        /// of what it would do.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "method", content = "params", deny_unknown_fields)]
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
    /// Every task in the definition: `Vec<TaskView>`.
    "tasks.list" => TasksList {},
    /// One task: `TaskView`.
    "tasks.get" => TasksGet {
        /// The task's name.
        name: String,
    },
    /// Starts a task: `Started`. A start with the `idempotency_key` of an earlier one by the same
    /// caller answers that start's run.
    "tasks.start" => TasksStart {
        /// The task's name.
        name: String,
        /// The input and the start options.
        #[serde(default)]
        request: StartRequest,
        /// A key that makes repeating this start answer the run it first produced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Every pipeline, with its newest chains: `Vec<PipelineView>`.
    "pipelines.list" => PipelinesList {},
    /// One pipeline: `PipelineView`.
    "pipelines.get" => PipelinesGet {
        /// The pipeline's name.
        name: String,
    },
    /// One chain's runs, and why a task it could reach has none: `ChainView`.
    "chains.get" => ChainsGet {
        /// The chain's id.
        id: Uuid,
    },
    /// Stops everything queued or running in a chain: `Done`.
    "chains.cancel" => ChainsCancel {
        /// The chain's id.
        id: Uuid,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// A page of runs, unfinished first, each part newest first: `Page<RunView>`. The params are
    /// the query's own fields (`status`, `task`, `limit`, `cursor`, …).
    "runs.list" => RunsList(RunsQuery),
    /// One run: `RunView`.
    "runs.get" => RunsGet {
        /// The run's id.
        id: Uuid,
    },
    /// `Done`.
    "runs.cancel" => RunsCancel {
        /// The run's id.
        id: Uuid,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// The same task and input again, in the same chain, which then continues: `Done`.
    "runs.retry" => RunsRetry {
        /// The finished run's id.
        id: Uuid,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Records a failed run as succeeded, after its data was fixed by hand: `Done`.
    "runs.mark_succeeded" => RunsMarkSucceeded {
        /// The failed run's id.
        id: Uuid,
        /// The note, and the output the run is recorded with.
        request: MarkSucceededRequest,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Looks at a waiting run again at once: `Done`.
    "runs.check_now" => RunsCheckNow {
        /// The waiting run's id.
        id: Uuid,
    },
    /// Every occurrence of every schedule on a date, default today: `CalendarDay`.
    "calendar.get" => CalendarGet {
        /// The date; default today, in the definition's zone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        date: Option<Date>,
    },
    /// Every schedule, or one task's: `Vec<ScheduleView>`.
    "schedules.list" => SchedulesList {
        /// Only this task's schedules.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Starts a schedule's task now, with the input the schedule gives an occurrence now: `Started`.
    "schedules.run_now" => SchedulesRunNow {
        /// The schedule's name.
        name: String,
        /// The start options; the schedule gives the input.
        #[serde(default)]
        request: StartRequest,
        /// A key that makes repeating this start answer the run it first produced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Queues, with their workers and why their runs wait: `Vec<QueueView>`.
    "queues.list" => QueuesList {},
    /// The active pauses, the pause of everything first: `Page<ActivePause>`.
    "pauses.list" => PausesList {
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    },
    /// Pauses a schedule, task or queue, named by `name`, or everything (`kind` `all`, no
    /// `name`): `Done`.
    "pauses.add" => PausesAdd {
        /// What to pause.
        #[serde(deserialize_with = "crate::types::strict")]
        kind: PauseKind,
        /// The schedule, task or queue; none for `all`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The note, and when the pause ends.
        request: PauseRequest,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// Ends a pause, named as `pauses.add` names it: `Done`.
    "pauses.remove" => PausesRemove {
        /// What the pause is on.
        #[serde(deserialize_with = "crate::types::strict")]
        kind: PauseKind,
        /// The schedule, task or queue; none for `all`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Dated overrides from 30 days ago on, by date and then schedule: `Page<OverrideView>`.
    "overrides.list" => OverridesList {
        /// Only the overrides of this date.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        date: Option<Date>,
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    },
    /// Turns one date of some schedules off: `Done`, with the new overrides' ids.
    "overrides.add" => OverridesAdd {
        /// The schedules, the date, the change and the note.
        request: OverrideRequest,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// `Done`.
    "overrides.remove" => OverridesRemove {
        /// The override's id.
        id: i64,
    },
    /// Backfills, newest first: `Page<BackfillView>`.
    "backfills.list" => BackfillsList {
        /// Only this task's backfills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    },
    /// A task run for each of its dates in a range: `Done`, with the backfill's id.
    "backfills.start" => BackfillsStart {
        /// The task, its dates and its input.
        request: BackfillRequest,
        /// With `true`, changes nothing and answers a `Preview` of what it would do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    /// `Done`.
    "backfills.cancel" => BackfillsCancel {
        /// The backfill's id.
        id: i64,
    },
    /// The audit trail, newest first: `Page<AuditEntry>`.
    "audit.list" => AuditList {
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    },
    /// The daily report over the last `days` days: `Report`.
    "report.get" => ReportGet {
        /// How many days, 1 to 30; default 7.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        days: Option<u32>,
    },
}

#[cfg(test)]
mod tests {
    use crate::types::RunStatus;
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

        let at = jiff::Timestamp::from_second(1_800_000_000).unwrap();
        let written = serde_json::to_value(Request::RunsList(RunsQuery::new().from(at))).unwrap();
        assert_eq!(written["params"], json!({ "from": "2027-01-15T08:00:00Z" }));
    }

    #[test]
    fn every_list_writes_limit_and_cursor_among_its_params() {
        let page = PageRequest::new().limit(5).cursor("12");
        let lists = [
            (Request::PausesList { page: page.clone() }, json!({ "limit": 5, "cursor": "12" })),
            (
                Request::OverridesList { date: Some(jiff::civil::date(2030, 1, 7)), page: page.clone() },
                json!({ "date": "2030-01-07", "limit": 5, "cursor": "12" }),
            ),
            (
                Request::BackfillsList { task: Some("report".into()), page: page.clone() },
                json!({ "task": "report", "limit": 5, "cursor": "12" }),
            ),
            (Request::AuditList { page }, json!({ "limit": 5, "cursor": "12" })),
            (Request::AuditList { page: PageRequest::new() }, json!({})),
        ];
        for (request, params) in lists {
            let written = serde_json::to_value(&request).unwrap();
            assert_eq!(written["params"], params, "{}", request.method());
            assert_eq!(serde_json::from_value::<Request>(written).unwrap(), request);
        }
    }

    #[test]
    fn a_list_refuses_a_param_it_does_not_take_and_reads_any_whole_limit() {
        let read = |params: serde_json::Value| {
            serde_json::from_value::<Request>(json!({ "method": "audit.list", "params": params }))
        };
        assert!(read(json!({ "before": 5 })).is_err());
        assert!(read(json!({ "limit": 1.5 })).is_err());
        assert_eq!(read(json!({ "limit": -3 })).unwrap(), Request::AuditList { page: PageRequest::new().limit(0) });
        assert_eq!(read(json!({ "limit": null })).unwrap(), Request::AuditList { page: PageRequest::new() });
        let huge = read(json!({ "limit": 10_000_000_000_i64 })).unwrap();
        assert_eq!(huge, Request::AuditList { page: PageRequest::new().limit(u32::MAX) });
    }

    #[test]
    fn a_pause_of_a_kind_this_version_does_not_know_is_refused() {
        let read = |kind: &str| {
            serde_json::from_value::<Request>(
                json!({ "method": "pauses.remove", "params": { "kind": kind, "name": "w1" } }),
            )
        };
        assert!(read("queue").is_ok());
        for refused in ["worker", "unknown"] {
            let error = read(refused).expect_err(refused).to_string();
            assert!(error.contains("expected one of"), "{refused}: {error}");
        }
    }

    #[test]
    fn every_method_is_listed_once() {
        let mut names = Request::METHODS.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Request::METHODS.len());
    }
}
