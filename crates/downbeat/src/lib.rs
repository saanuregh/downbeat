//! downbeat: schedule, chain, retry and observe tasks written as typed Rust functions, with
//! Postgres as the only dependency.
//!
//! Write each task as a function with `#[task]`, say when it runs and how in a pipeline function,
//! describe the product in a [`Definition`], and start it with [`run`].

#[cfg(test)]
#[macro_use]
mod stub_tasks;

pub mod access;
mod backfill;
mod chain_plan;
mod check;
mod child_process;
mod cli;
mod conditions;
#[cfg(feature = "console")]
mod console;
mod dates;
mod day;
mod definition;
mod describe;
mod env;
mod error;
mod evaluate;
mod events;
mod guard;
mod in_app_client;
mod input_fields;
#[cfg(feature = "measure")]
#[doc(hidden)]
pub mod measure;
mod operations;
mod overdue;
mod periodic;
mod pipeline;
mod postgres;
mod process;
mod process_error;
mod program_runner;
mod reaper;
mod reasons;
mod registry;
pub mod rpc;
mod schedule;
mod server;
mod starting;
mod state;
mod store;
mod task;
mod task_on_date;
mod task_usage;
mod task_waits;
pub mod testing;
pub mod time;
mod units;
mod views;
mod worker;
mod year_ahead;
mod zone;

pub use access::AccessArea;
pub use definition::{CallbackResult, Definition, Migrations, OkAfterStop, Settings};
pub use error::{DatabaseError, Error};
pub use events::{Event, EventDelivery};
pub use in_app_client::{InAppClient, InAppStart};
pub use pipeline::{Entry, HandsOver, MapExt, Parents, Pipeline, TaskFact, TaskFacts, WhenExt};
// The builder's type states and link wrappers: named in compiler messages, never by a product.
#[doc(hidden)]
pub use pipeline::{HasParents, Mapped, NoParents, When, WhenChanged, WithInput};
pub use postgres::Postgres;
pub use schedule::{DateRule, IntoTimes, Schedule, TimeFunction, WindowTime, daily_at, every, times_every};
pub use task::{
    Backoff, DryRun, EXIT_NOT_READY, EXIT_SKIP, Failure, FieldShape, ForDate, Json, MAX_VALUE_BYTES, Outcome, Program,
    ProgramSpec, Queue, Run, RunsWith, Shape, Started, SupportsDryRun, Task, TaskData, TaskError, TaskResult, fail,
    fail_without_retry, not_ready, skip,
};
pub use units::DurationExt;

/// The `jiff` downbeat's API is written in. Name dates, times and timestamps through it, as
/// `downbeat::jiff::Timestamp`, so their version always matches downbeat's.
pub use jiff;

/// A `jiff::civil::Time` from an `"HH:MM"` or `"HH:MM:SS"` literal, checked when the code is
/// built: a malformed or impossible time, such as `time!("25:00")`, fails `cargo check`.
/// `daily_at` takes its times this way: `daily_at([time!("09:15"), time!("15:30")])`.
///
/// ```
/// assert_eq!(downbeat::time!("15:30").to_string(), "15:30:00");
/// ```
#[doc(inline)]
pub use __time as time;

pub use crate::rpc::types::{FailedBecause, RunStatus, RunView, SkippedBecause, StartRequest, StartedBy};
pub use downbeat_client::declare_task;
pub use downbeat_macros::{TaskData, task};

/// Runs the product: parses the command line (`server`, `worker`, `check`, `schedules`, `tasks`,
/// `day`, `run-once`, `start`, `backfill`, `access`, `migrate`, `health`, `keygen`) and starts
/// what it asks for. Call it from `main` and do nothing else there.
///
/// ```ignore
/// fn main() -> std::process::ExitCode {
///     downbeat::run(definition)
/// }
/// ```
pub fn run<S>(definition: fn() -> Definition<S>) -> std::process::ExitCode {
    if let Some(code) = child_process(definition) {
        return code;
    }
    cli::run(std::env::args_os().collect(), definition)
}

/// For a product with its own command line: runs downbeat's command line from these arguments,
/// the first being the program's name. Call [`child_process`] first, before any parsing of your own.
pub fn run_as<S, I, T>(args: I, definition: fn() -> Definition<S>) -> std::process::ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString>,
{
    if let Some(code) = child_process(definition) {
        return code;
    }
    cli::run(args.into_iter().map(Into::into).collect(), definition)
}

/// When this process is a child a worker started to run task functions, runs it and returns its exit
/// code. Otherwise returns `None`. [`run`] calls this itself.
pub fn child_process<S>(definition: fn() -> Definition<S>) -> Option<std::process::ExitCode> {
    std::env::var(env::CHILD_FD).ok().map(|descriptor| child_process::main(definition, &descriptor))
}

/// Brings the engine's tables in the `downbeat` schema up to date, whatever the definition's
/// [`Migrations`]. Every role does this at start unless the definition says
/// [`Migrations::Manual`]; call it, or run `<binary> migrate`, to migrate as a separate deploy step.
///
/// `database` is a [`Postgres`] or its URL.
///
/// # Errors
///
/// When the database is not a Postgres URL, gives its password twice, or a variable the database
/// library would read (`PGHOST`, `PGPASSWORD`…) is set; when it cannot be reached, runs a Postgres
/// older than 16, or a migration fails.
pub async fn migrate(database: impl Into<Postgres>) -> std::result::Result<(), Error> {
    let options = database.into().connect_options_here()?;
    store::connect(options, 1, Migrations::Automatic).await.map(|_| ())
}

/// Everything a product's task and pipeline code uses, in one import.
pub mod prelude {
    pub use crate::{
        AccessArea, Definition, DryRun, DurationExt, Event, EventDelivery, FailedBecause, Failure, ForDate, HandsOver,
        Json, MapExt, Migrations, OkAfterStop, Outcome, Pipeline, Program, Queue, Run, RunStatus, RunsWith, Schedule,
        Settings, Started, Task, TaskData, TaskError, TaskFacts, TaskResult, WhenExt, daily_at, date, every, fail,
        fail_without_retry, not_ready, skip, task, times_every,
    };
    // Only the macro: the `time` module stays out of the prelude, so it cannot clash with a `time`
    // crate.
    pub use crate::__time as time;
    pub use jiff::Timestamp;
    pub use jiff::civil::{self, Date, Time, Weekday};
    pub use serde::{Deserialize, Serialize};
}

/// What the macros' generated code refers to. Not part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::dates::parse_date;
    pub use crate::pipeline::{LinkSpec, one_parent, one_parent_ignored};
    pub use crate::state::LazyState;
    pub use crate::task::{
        DerivedOutput, FieldIdentity, FieldKind, FieldMeta, FieldProbe, FieldType, KnownFieldProbe,
        MAX_FIELD_KIND_DEPTH, NestedIdentity, OutputType, PlainIdentity, SerdeFieldProbe, SerdeOutput,
        WrappedFieldProbe, compared_identity, decode_input, encode_output, push_unit_variant, run_date, run_dry_run,
        test_date, test_dry_run, whole_identity, whole_shape,
    };
    pub use crate::task::{FunctionBody, TaskSpec};
    pub use crate::time::parse_time;
    pub use futures_util::future::BoxFuture;
    pub use jiff::civil::{Date, Time};
    pub use serde::{Serialize, de::DeserializeOwned};
    pub use serde_json::{Value, to_value};
    pub use std::sync::Arc;

    pub use crate::testing::test_call::test_call;

    /// Whether the run a task's generated `.test(…)` calls has been asked to stop, read after the
    /// call, which takes the run.
    pub fn asked_to_stop(run: &crate::Run) -> impl Fn() -> bool + use<> {
        let cancelled = run.cancelled.clone();
        move || cancelled.is_cancelled()
    }

    /// The run a task's generated `.test(…)` calls its function with.
    pub fn test_run<J: crate::Task, S>(run: &crate::testing::TestRun<J, S>) -> crate::Run {
        run.to_run()
    }

    /// What a task's generated `.test(…)` holds as the state: the one given with
    /// `TestRun::with_state`.
    pub fn test_state<J: crate::Task, S>(run: &crate::testing::TestRun<J, S>) -> &S {
        run.state()
    }
}
