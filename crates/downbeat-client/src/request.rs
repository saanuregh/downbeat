//! The RPC's methods: one [`Request`] variant per operation, with the params it takes, and in
//! [`methods`] one struct per method, which [`Client::call`](crate::Client::call) answers as the
//! method's own type.

use crate::types::{
    ActivePause, AuditEntry, BackfillRequest, BackfillView, CalendarEntry, CalendarPage, ChainView, Done,
    MarkSucceededRequest, OverrideRequest, OverrideView, Page, PageRequest, PauseKind, PauseRequest, PipelineView,
    QueueView, Report, RunView, RunsQuery, ScheduleDay, ScheduleView, StartRequest, Started, TaskView,
};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod sealed {
    pub trait Sealed {}
}

/// One RPC method as a caller writes it: its params, and the type its answer reads as. Every
/// struct in [`methods`] is one; a [`Request`] is one too, and answers JSON.
pub trait Method: sealed::Sealed + Into<Request> {
    /// What the server answers.
    type Answer: DeserializeOwned;
}

/// A method that can be asked what it would do, with [`Client::preview`](crate::Client::preview).
///
/// ```
/// use downbeat_client::methods::RunsCancel;
///
/// async fn preview(client: &downbeat_client::Client, id: uuid::Uuid) -> Result<(), downbeat_client::Error> {
///     let preview = client.preview(RunsCancel { id }).await?;
///     println!("{:?}", preview.effects);
///     Ok(())
/// }
/// ```
///
/// A method that changes nothing has no preview:
///
/// ```compile_fail,E0277
/// use downbeat_client::methods::RunsGet;
///
/// async fn preview(client: &downbeat_client::Client, id: uuid::Uuid) -> Result<(), downbeat_client::Error> {
///     client.preview(RunsGet { id }).await?;
///     Ok(())
/// }
/// ```
pub trait Previewable: Method {
    /// The call with `preview: true`.
    #[doc(hidden)]
    fn into_preview(self) -> Request;
}

impl sealed::Sealed for Request {}

impl Method for Request {
    type Answer = serde_json::Value;
}

/// Declares [`Request`], the list of its method names and the [`methods`] structs from one table,
/// so a name and an answer type are written once. A row ending in `| Preview` takes `preview`.
/// The rows whose params are one type's own fields come after the `;`.
macro_rules! methods {
    (
        $(
            $(#[$attribute:meta])* $method:literal => $variant:ident {
                $( $(#[$field_attribute:meta])* $field:ident: $type:ty, )*
            } -> $answer:ty $(| $preview:ident)?,
        )*
        ;
        $(
            $(#[$wrapper_attribute:meta])*
            $wrapper_method:literal => $wrapper:ident($params:ty) -> $wrapper_answer:ty,
        )*
    ) => {
        /// One call: the JSON-RPC `method` and its `params`, which must be an object.
        ///
        /// Params are read strictly: a field a method does not take is refused, so a typo cannot
        /// silently change what a call does. A changing method whose effect depends on the data
        /// takes `preview` (default `false`): with `true` it changes nothing and answers a `Preview`
        /// of what it would do.
        ///
        /// Write a call in code with its struct in [`methods`], which answers the method's type.
        /// Send a `Request` when the method is chosen at run time; it answers JSON.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "method", content = "params", deny_unknown_fields)]
        pub enum Request {
            $(
                $(#[$attribute])*
                #[doc = ""]
                #[doc = concat!("Answers `", stringify!($answer), "`.")]
                #[serde(rename = $method)]
                $variant {
                    $( $(#[$field_attribute])* $field: $type, )*
                    $(
                        #[doc = concat!(
                            "With `true`, changes nothing and answers a `",
                            stringify!($preview),
                            "` of what it would do.",
                        )]
                        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
                        preview: bool,
                    )?
                },
            )*
            $(
                $(#[$wrapper_attribute])*
                #[doc = ""]
                #[doc = concat!("Answers `", stringify!($wrapper_answer), "`.")]
                #[serde(rename = $wrapper_method)]
                $wrapper($params),
            )*
        }

        impl Request {
            /// Every method's name, as JSON-RPC writes it.
            pub const METHODS: &'static [&'static str] = &[$($method,)* $($wrapper_method,)*];

            /// This call's method name.
            pub fn method(&self) -> &'static str {
                match self {
                    $(Request::$variant { .. } => $method,)*
                    $(Request::$wrapper(..) => $wrapper_method,)*
                }
            }
        }

        /// One struct per RPC method, with the params it takes. [`Client::call`](crate::Client::call)
        /// sends one and answers the method's [`Answer`](Method::Answer);
        /// [`Client::preview`](crate::Client::preview) asks a [`Previewable`] one what it would do.
        pub mod methods {
            use super::*;

            $(
                methods!(@struct [$(#[$attribute])*] $variant {
                    $( [$(#[$field_attribute])*] $field: $type, )*
                } -> $answer $(| $preview)?);
            )*
            $(
                $(#[$wrapper_attribute])*
                #[doc = ""]
                #[doc = concat!("Answers `", stringify!($wrapper_answer), "`.")]
                #[derive(Debug, Clone, PartialEq, Serialize)]
                pub struct $wrapper(pub $params);

                impl sealed::Sealed for $wrapper {}

                impl Method for $wrapper {
                    type Answer = $wrapper_answer;
                }

                impl From<$wrapper> for Request {
                    fn from($wrapper(params): $wrapper) -> Request {
                        Request::$wrapper(params)
                    }
                }
            )*
        }
    };
    (@struct [$(#[$attribute:meta])*] $variant:ident {
        $( [$(#[$field_attribute:meta])*] $field:ident: $type:ty, )*
    } -> $answer:ty) => {
        $(#[$attribute])*
        #[doc = ""]
        #[doc = concat!("Answers `", stringify!($answer), "`.")]
        #[derive(Debug, Clone, PartialEq, Serialize)]
        pub struct $variant {
            $( $(#[$field_attribute])* pub $field: $type, )*
        }

        impl sealed::Sealed for $variant {}

        impl Method for $variant {
            type Answer = $answer;
        }

        impl From<$variant> for Request {
            fn from($variant { $( $field, )* }: $variant) -> Request {
                Request::$variant { $( $field, )* }
            }
        }
    };
    (@struct [$(#[$attribute:meta])*] $variant:ident {
        $( [$(#[$field_attribute:meta])*] $field:ident: $type:ty, )*
    } -> $answer:ty | Preview) => {
        $(#[$attribute])*
        #[doc = ""]
        #[doc = concat!(
            "Answers `",
            stringify!($answer),
            "`, or a `Preview` through [`Client::preview`](crate::Client::preview).",
        )]
        #[derive(Debug, Clone, PartialEq, Serialize)]
        pub struct $variant {
            $( $(#[$field_attribute])* pub $field: $type, )*
        }

        impl sealed::Sealed for $variant {}

        impl Method for $variant {
            type Answer = $answer;
        }

        impl Previewable for $variant {
            fn into_preview(self) -> Request {
                let $variant { $( $field, )* } = self;
                Request::$variant { $( $field, )* preview: true }
            }
        }

        impl From<$variant> for Request {
            fn from($variant { $( $field, )* }: $variant) -> Request {
                Request::$variant { $( $field, )* preview: false }
            }
        }
    };
}

methods! {
    /// Every task in the definition.
    "tasks.list" => TasksList {} -> Vec<TaskView>,
    /// One task.
    "tasks.get" => TasksGet {
        /// The task's name.
        name: String,
    } -> TaskView,
    /// Starts a task. A start with the `idempotency_key` of an earlier one by the same caller
    /// answers that start's run.
    "tasks.start" => TasksStart {
        /// The task's name.
        name: String,
        /// The input and the start options.
        #[serde(default)]
        request: StartRequest,
        /// A key that makes repeating this start answer the run it first produced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
    } -> Started | Preview,
    /// Every pipeline, with its newest chains.
    "pipelines.list" => PipelinesList {} -> Vec<PipelineView>,
    /// One pipeline.
    "pipelines.get" => PipelinesGet {
        /// The pipeline's name.
        name: String,
    } -> PipelineView,
    /// One chain's runs, and why a task it could reach has none.
    "chains.get" => ChainsGet {
        /// The chain's id.
        id: Uuid,
    } -> ChainView,
    /// Stops everything queued or running in a chain.
    "chains.cancel" => ChainsCancel {
        /// The chain's id.
        id: Uuid,
    } -> Done | Preview,
    /// One run.
    "runs.get" => RunsGet {
        /// The run's id.
        id: Uuid,
    } -> RunView,
    /// Stops a queued or running run.
    "runs.cancel" => RunsCancel {
        /// The run's id.
        id: Uuid,
    } -> Done | Preview,
    /// The same task and input again, in the same chain, which then continues.
    "runs.retry" => RunsRetry {
        /// The finished run's id.
        id: Uuid,
    } -> Done | Preview,
    /// Records a failed run as succeeded, after its data was fixed by hand.
    "runs.mark_succeeded" => RunsMarkSucceeded {
        /// The failed run's id.
        id: Uuid,
        /// The note, and the output the run is recorded with.
        request: MarkSucceededRequest,
    } -> Done | Preview,
    /// Looks at a waiting run again at once.
    "runs.check_now" => RunsCheckNow {
        /// The waiting run's id.
        id: Uuid,
    } -> Done,
    /// Each schedule's day on a date, default today: what its occurrences became, or why it has
    /// none. Schedules that fire come first, by first occurrence then name; those that do not
    /// follow, by name.
    "calendar.schedules" => CalendarSchedules {
        /// The date; default today, in the definition's zone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        date: Option<Date>,
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    } -> CalendarPage<ScheduleDay>,
    /// The occurrences on a date, default today, in time order then by schedule name, each with
    /// what it became.
    "calendar.occurrences" => CalendarOccurrences {
        /// The date; default today, in the definition's zone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        date: Option<Date>,
        /// Only this schedule's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schedule: Option<String>,
        /// Only those at or after this time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<Timestamp>,
        /// Which page: `limit` and `cursor`. A cursor holds the date, `schedule` and `from` it was
        /// made with; other values beside it are refused.
        #[serde(flatten)]
        page: PageRequest,
    } -> CalendarPage<CalendarEntry>,
    /// Every schedule, or one task's.
    "schedules.list" => SchedulesList {
        /// Only this task's schedules.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    } -> Vec<ScheduleView>,
    /// Starts a schedule's task now, with the input the schedule gives an occurrence now.
    "schedules.run_now" => SchedulesRunNow {
        /// The schedule's name.
        name: String,
        /// The start options; the schedule gives the input.
        #[serde(default)]
        request: StartRequest,
        /// A key that makes repeating this start answer the run it first produced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
    } -> Started | Preview,
    /// Queues, with their workers and why their runs wait.
    "queues.list" => QueuesList {} -> Vec<QueueView>,
    /// The active pauses, the pause of everything first.
    "pauses.list" => PausesList {
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    } -> Page<ActivePause>,
    /// Pauses a schedule, task or queue, named by `name`, or everything (`kind` `all`, no
    /// `name`).
    "pauses.add" => PausesAdd {
        /// What to pause.
        #[serde(deserialize_with = "crate::types::strict")]
        kind: PauseKind,
        /// The schedule, task or queue; none for `all`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The note, and when the pause ends.
        request: PauseRequest,
    } -> Done | Preview,
    /// Ends a pause, named as `pauses.add` names it.
    "pauses.remove" => PausesRemove {
        /// What the pause is on.
        #[serde(deserialize_with = "crate::types::strict")]
        kind: PauseKind,
        /// The schedule, task or queue; none for `all`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    } -> Done,
    /// Dated overrides from 30 days ago on, by date and then schedule.
    "overrides.list" => OverridesList {
        /// Only the overrides of this date.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        date: Option<Date>,
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    } -> Page<OverrideView>,
    /// Turns one date of some schedules off. The answer's `ids` are the new overrides'.
    "overrides.add" => OverridesAdd {
        /// The schedules, the date, the change and the note.
        request: OverrideRequest,
    } -> Done | Preview,
    /// Removes an override.
    "overrides.remove" => OverridesRemove {
        /// The override's id.
        id: i64,
    } -> Done,
    /// Backfills, newest first.
    "backfills.list" => BackfillsList {
        /// Only this task's backfills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    } -> Page<BackfillView>,
    /// A task run for each of its dates in a range. The answer's `id` is the backfill's.
    "backfills.start" => BackfillsStart {
        /// The task, its dates and its input.
        request: BackfillRequest,
    } -> Done | Preview,
    /// Cancels a backfill.
    "backfills.cancel" => BackfillsCancel {
        /// The backfill's id.
        id: i64,
    } -> Done,
    /// The audit trail, newest first.
    "audit.list" => AuditList {
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    } -> Page<AuditEntry>,
    /// The daily report over the last `days` days.
    "report.get" => ReportGet {
        /// How many days, 1 to 30; default 7.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        days: Option<u32>,
    } -> Report,
    ;
    /// A page of runs, unfinished first, each part newest first. The params are the query's own
    /// fields (`status`, `task`, `limit`, `cursor`, …).
    "runs.list" => RunsList(RunsQuery) -> Page<RunView>,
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

    /// A method's call, and the JSON 0.3.1 writes for it.
    fn call<M: Method>(method: M, json: &'static str) -> Vec<(Request, &'static str)> {
        vec![(method.into(), json)]
    }

    /// A method's call and its preview, and the JSON 0.3.1 writes for each.
    fn previewed<M: Previewable + Clone>(
        method: M,
        json: &'static str,
        preview: &'static str,
    ) -> Vec<(Request, &'static str)> {
        vec![(method.clone().into(), json), (method.into_preview(), preview)]
    }

    #[test]
    fn every_method_writes_the_wire_of_0_3_1() {
        use crate::methods::*;
        let id = Uuid::from_u128(1);
        let date = jiff::civil::date(2026, 12, 18);
        let at: Timestamp = "2026-12-18T09:30:00Z".parse().unwrap();
        let start = StartRequest::new(json!({ "day": "2026-12-18" })).priority(5);
        let mark = MarkSucceededRequest::new("fixed by hand").output(json!({ "rows": 3 }));
        let pause = PauseRequest::new("maintenance");
        let holiday = OverrideRequest::new(["nightly"], date, "holiday");
        let backfill = BackfillRequest::new("report", jiff::civil::date(2026, 12, 1), date);
        let key = Some("k1".to_owned());
        #[rustfmt::skip]
        let written = [
            call(TasksList {}, r#"{"method":"tasks.list","params":{}}"#),
            call(TasksGet { name: "report".into() }, r#"{"method":"tasks.get","params":{"name":"report"}}"#),
            previewed(
                TasksStart { name: "report".into(), request: start, idempotency_key: key },
                r#"{"method":"tasks.start","params":{"name":"report","request":{"input":{"day":"2026-12-18"},"priority":5},"idempotency_key":"k1"}}"#,
                r#"{"method":"tasks.start","params":{"name":"report","request":{"input":{"day":"2026-12-18"},"priority":5},"idempotency_key":"k1","preview":true}}"#,
            ),
            call(PipelinesList {}, r#"{"method":"pipelines.list","params":{}}"#),
            call(PipelinesGet { name: "nightly".into() }, r#"{"method":"pipelines.get","params":{"name":"nightly"}}"#),
            call(ChainsGet { id }, r#"{"method":"chains.get","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#),
            previewed(
                ChainsCancel { id },
                r#"{"method":"chains.cancel","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#,
                r#"{"method":"chains.cancel","params":{"id":"00000000-0000-0000-0000-000000000001","preview":true}}"#,
            ),
            call(RunsList(RunsQuery::new().task("report").limit(10)), r#"{"method":"runs.list","params":{"task":"report","limit":10}}"#),
            call(RunsGet { id }, r#"{"method":"runs.get","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#),
            previewed(
                RunsCancel { id },
                r#"{"method":"runs.cancel","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#,
                r#"{"method":"runs.cancel","params":{"id":"00000000-0000-0000-0000-000000000001","preview":true}}"#,
            ),
            previewed(
                RunsRetry { id },
                r#"{"method":"runs.retry","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#,
                r#"{"method":"runs.retry","params":{"id":"00000000-0000-0000-0000-000000000001","preview":true}}"#,
            ),
            previewed(
                RunsMarkSucceeded { id, request: mark },
                r#"{"method":"runs.mark_succeeded","params":{"id":"00000000-0000-0000-0000-000000000001","request":{"output":{"rows":3},"note":"fixed by hand"}}}"#,
                r#"{"method":"runs.mark_succeeded","params":{"id":"00000000-0000-0000-0000-000000000001","request":{"output":{"rows":3},"note":"fixed by hand"},"preview":true}}"#,
            ),
            call(RunsCheckNow { id }, r#"{"method":"runs.check_now","params":{"id":"00000000-0000-0000-0000-000000000001"}}"#),
            call(CalendarSchedules { date: Some(date), page: PageRequest::new().limit(20) }, r#"{"method":"calendar.schedules","params":{"date":"2026-12-18","limit":20}}"#),
            call(
                CalendarOccurrences { date: None, schedule: Some("nightly".into()), from: Some(at), page: PageRequest::new().cursor("c") },
                r#"{"method":"calendar.occurrences","params":{"schedule":"nightly","from":"2026-12-18T09:30:00Z","cursor":"c"}}"#,
            ),
            call(SchedulesList { task: Some("report".into()) }, r#"{"method":"schedules.list","params":{"task":"report"}}"#),
            previewed(
                SchedulesRunNow { name: "nightly".into(), request: StartRequest::default(), idempotency_key: None },
                r#"{"method":"schedules.run_now","params":{"name":"nightly","request":{}}}"#,
                r#"{"method":"schedules.run_now","params":{"name":"nightly","request":{},"preview":true}}"#,
            ),
            call(QueuesList {}, r#"{"method":"queues.list","params":{}}"#),
            call(PausesList { page: PageRequest::new().limit(5) }, r#"{"method":"pauses.list","params":{"limit":5}}"#),
            previewed(
                PausesAdd { kind: PauseKind::Task, name: Some("report".into()), request: pause },
                r#"{"method":"pauses.add","params":{"kind":"task","name":"report","request":{"note":"maintenance"}}}"#,
                r#"{"method":"pauses.add","params":{"kind":"task","name":"report","request":{"note":"maintenance"},"preview":true}}"#,
            ),
            call(PausesRemove { kind: PauseKind::All, name: None }, r#"{"method":"pauses.remove","params":{"kind":"all"}}"#),
            call(OverridesList { date: Some(date), page: PageRequest::new() }, r#"{"method":"overrides.list","params":{"date":"2026-12-18"}}"#),
            previewed(
                OverridesAdd { request: holiday },
                r#"{"method":"overrides.add","params":{"request":{"schedules":["nightly"],"date":"2026-12-18","note":"holiday"}}}"#,
                r#"{"method":"overrides.add","params":{"request":{"schedules":["nightly"],"date":"2026-12-18","note":"holiday"},"preview":true}}"#,
            ),
            call(OverridesRemove { id: 7 }, r#"{"method":"overrides.remove","params":{"id":7}}"#),
            call(BackfillsList { task: None, page: PageRequest::new().cursor("12") }, r#"{"method":"backfills.list","params":{"cursor":"12"}}"#),
            previewed(
                BackfillsStart { request: backfill },
                r#"{"method":"backfills.start","params":{"request":{"task":"report","from":"2026-12-01","to":"2026-12-18"}}}"#,
                r#"{"method":"backfills.start","params":{"request":{"task":"report","from":"2026-12-01","to":"2026-12-18"},"preview":true}}"#,
            ),
            call(BackfillsCancel { id: 8 }, r#"{"method":"backfills.cancel","params":{"id":8}}"#),
            call(AuditList { page: PageRequest::new() }, r#"{"method":"audit.list","params":{}}"#),
            call(ReportGet { days: Some(7) }, r#"{"method":"report.get","params":{"days":7}}"#),
        ]
        .concat();
        let previews = written.iter().filter(|(_, json)| json.contains(r#""preview":true"#)).count();
        assert_eq!(previews, 9);
        let mut methods = Vec::new();
        for (request, json) in written {
            assert_eq!(serde_json::to_string(&request).unwrap(), json, "{}", request.method());
            assert_eq!(serde_json::from_str::<Request>(json).unwrap(), request, "{json}");
            methods.push(request.method());
        }
        methods.sort_unstable();
        methods.dedup();
        let mut listed = Request::METHODS.to_vec();
        listed.sort_unstable();
        assert_eq!(methods, listed);
    }

    #[test]
    fn every_method_is_listed_once() {
        let mut names = Request::METHODS.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Request::METHODS.len());
    }
}
