//! The RPC's methods: one [`Request`] variant per operation, with the params it takes, and in
//! [`methods`] one struct per method, which [`Client::call`](crate::Client::call) answers as the
//! method's own type.

use crate::types::{
    ActivePause, AuditEntry, BackfillDate, BackfillRequest, BackfillResults, BackfillView, CalendarEntry, CalendarPage,
    ChainView, Done, MarkSucceededRequest, OverrideRequest, OverrideView, Page, PageRequest, PauseKind, PauseRequest,
    PipelineView, QueueView, Report, RunView, RunsQuery, ScheduleDay, ScheduleView, StartRequest, Started, TaskView,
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

    /// Serializes this call as a JSON-RPC 2.0 request object with `id`.
    #[doc(hidden)]
    fn write_jsonrpc(&self, id: u64) -> Result<Vec<u8>, serde_json::Error>;
}

/// A method that can be asked what it would do, with [`Client::preview`](crate::Client::preview).
#[cfg_attr(
    feature = "client",
    doc = r#"

```
use downbeat_client::methods::RunsCancel;

async fn preview(client: &downbeat_client::Client, id: uuid::Uuid) -> Result<(), downbeat_client::Error> {
    let preview = client.preview(RunsCancel { id }).await?;
    println!("{:?}", preview.effects);
    Ok(())
}
```

A method that changes nothing has no preview:

```compile_fail,E0277
use downbeat_client::methods::RunsGet;

async fn preview(client: &downbeat_client::Client, id: uuid::Uuid) -> Result<(), downbeat_client::Error> {
    client.preview(RunsGet { id }).await?;
    Ok(())
}
```
"#
)]
pub trait Previewable: Method {
    /// The call with `preview: true`.
    #[doc(hidden)]
    fn into_preview(self) -> Request;

    /// Serializes this call as a JSON-RPC 2.0 preview request object with `id`.
    #[doc(hidden)]
    fn write_preview_jsonrpc(&self, id: u64) -> Result<Vec<u8>, serde_json::Error>;
}

/// JSON-RPC 2.0 request envelope serialized straight to bytes without an intermediate DOM.
#[derive(Serialize)]
struct Envelope<'a, P: Serialize> {
    jsonrpc: &'static str,
    id: u64,
    method: &'static str,
    params: &'a P,
}

/// JSON-RPC 2.0 request envelope for a runtime [`Request`].
#[derive(Serialize)]
struct RequestEnvelope<'a> {
    jsonrpc: &'static str,
    id: u64,
    #[serde(flatten)]
    request: &'a Request,
}

/// Method params with `preview: true` appended during serialization.
#[derive(Serialize)]
struct PreviewParams<'a, P: Serialize> {
    #[serde(flatten)]
    params: &'a P,
    preview: bool,
}

impl sealed::Sealed for Request {}

impl Method for Request {
    type Answer = serde_json::Value;

    fn write_jsonrpc(&self, id: u64) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(&RequestEnvelope { jsonrpc: "2.0", id, request: self })
    }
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
                methods!(@struct [$(#[$attribute])*] $method => $variant {
                    $( [$(#[$field_attribute])*] $field: $type, )*
                } -> $answer $(| $preview)?);
            )*
            $(
                $(#[$wrapper_attribute])*
                #[doc = ""]
                #[doc = concat!("Answers `", stringify!($wrapper_answer), "`.")]
                #[derive(Debug, Clone, PartialEq, Serialize)]
                pub struct $wrapper(pub $params);

                impl $wrapper {
                    /// The JSON-RPC method name.
                    pub const NAME: &'static str = $wrapper_method;
                }

                impl sealed::Sealed for $wrapper {}

                impl Method for $wrapper {
                    type Answer = $wrapper_answer;

                    fn write_jsonrpc(&self, id: u64) -> Result<Vec<u8>, serde_json::Error> {
                        serde_json::to_vec(&Envelope { jsonrpc: "2.0", id, method: Self::NAME, params: self })
                    }
                }

                impl From<$wrapper> for Request {
                    fn from($wrapper(params): $wrapper) -> Request {
                        Request::$wrapper(params)
                    }
                }
            )*
        }
    };
    (@answer_doc $answer:ty) => {
        concat!("Answers `", stringify!($answer), "`.")
    };
    (@answer_doc $answer:ty | Preview) => {
        concat!(
            "Answers `",
            stringify!($answer),
            "`, or a `Preview` through [`Client::preview`](crate::Client::preview).",
        )
    };
    (@struct [$(#[$attribute:meta])*] $method:literal => $variant:ident {
        $( [$(#[$field_attribute:meta])*] $field:ident: $type:ty, )*
    } -> $answer:ty $(| $preview:ident)?) => {
        $(#[$attribute])*
        #[doc = ""]
        #[doc = methods!(@answer_doc $answer $(| $preview)?)]
        #[derive(Debug, Clone, PartialEq, Serialize)]
        pub struct $variant {
            $( $(#[$field_attribute])* pub $field: $type, )*
        }

        impl $variant {
            /// The JSON-RPC method name.
            pub const NAME: &'static str = $method;
        }

        impl sealed::Sealed for $variant {}

        impl Method for $variant {
            type Answer = $answer;

            fn write_jsonrpc(&self, id: u64) -> Result<Vec<u8>, serde_json::Error> {
                serde_json::to_vec(&Envelope { jsonrpc: "2.0", id, method: Self::NAME, params: self })
            }
        }

        methods!(@into $variant { $( $field, )* } $(| $preview)?);
    };
    (@into $variant:ident { $( $field:ident, )* }) => {
        impl From<$variant> for Request {
            fn from($variant { $( $field, )* }: $variant) -> Request {
                Request::$variant { $( $field, )* }
            }
        }
    };
    (@into $variant:ident { $( $field:ident, )* } | Preview) => {
        impl Previewable for $variant {
            fn into_preview(self) -> Request {
                let $variant { $( $field, )* } = self;
                Request::$variant { $( $field, )* preview: true }
            }

            fn write_preview_jsonrpc(&self, id: u64) -> Result<Vec<u8>, serde_json::Error> {
                serde_json::to_vec(&Envelope {
                    jsonrpc: "2.0",
                    id,
                    method: Self::NAME,
                    params: &PreviewParams { params: self, preview: true },
                })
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
    /// One backfill, with how its dates have come out so far.
    "backfills.get" => BackfillsGet {
        /// The backfill's id.
        id: i64,
    } -> BackfillResults,
    /// The dates a backfill has started, newest first, with what happened on each.
    "backfills.dates" => BackfillsDates {
        /// The backfill's id.
        id: i64,
        /// Only the dates that ended not done.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        not_done: bool,
        /// Which page: `limit` and `cursor`.
        #[serde(flatten)]
        page: PageRequest,
    } -> Page<BackfillDate>,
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
#[path = "request_tests.rs"]
mod tests;
