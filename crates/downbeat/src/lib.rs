//! downbeat: schedule, chain, retry and observe tasks written as typed Rust functions, with
//! Postgres as the only dependency.
//!
//! See the docs in `docs/` for a tour. In short: write each task as a function with
//! `#[task]`, say when it runs and how in a pipeline function, describe the product in a
//! [`Definition`], and start it with [`run`].

mod check;
mod child_process;
mod cli;
mod console;
pub mod dates;
mod definition;
mod describe;
mod env;
mod error;
mod evaluate;
mod events;
mod guard;
mod in_app_client;
#[cfg(feature = "measure")]
#[doc(hidden)]
pub mod measure;
mod operations;
mod periodic;
mod pipeline;
mod process;
mod process_error;
mod program_runner;
mod reaper;
mod reasons;
mod registry;
pub mod rpc;
mod schedule;
mod server;
mod start_options;
mod starting;
mod state;
mod store;
mod task;
pub mod testing;
pub mod time;
mod units;
mod views;
mod worker;
mod year_ahead;

pub use dates::DateIs;
pub use definition::{CallbackResult, Definition, Migrations, Settings};
pub use error::{DatabaseError, Error};
pub use events::{Event, EventDelivery};
pub use in_app_client::{InAppClient, InAppStart};
pub use pipeline::{
    HasParents, MapExt, Mapped, Need, NeedOn, NoParents, Parents, Pipeline, TaskBuilder, When, WhenExt,
};
pub use schedule::{ChoosesDate, DateRule, Fire, Occurrence, Schedule, daily_at, every};
pub use task::{
    Backoff, DateKind, Dated, DatedTask, DryRun, EXIT_NOT_READY, EXIT_SKIP, FieldShape, ForDate, MAX_VALUE_BYTES,
    Outcome, Program, ProgramSpec, Queue, RetryOn, Run, RunsWith, Shape, Start, Started, SupportsDryRun, Task,
    TaskData, TaskError, TaskResult, Undated, UndatedTask, fail, not_ready, skip,
};
pub use units::DurationExt;

/// The `chrono` downbeat's API is written in. Name dates and times through it, as
/// `downbeat::chrono::NaiveTime`, so their version always matches downbeat's.
pub use chrono;
/// The `chrono-tz` a [`Definition`] takes its zone from: `downbeat::chrono_tz::Asia::Kolkata`. A
/// product needs no `chrono-tz` of its own, whose version could differ.
pub use chrono_tz;

/// A `NaiveTime` from an `"HH:MM"` or `"HH:MM:SS"` literal, checked when the code is built: a
/// malformed or impossible time, such as `time!("25:00")`, fails `cargo check`. `daily_at` takes
/// its times this way: `daily_at([time!("09:15"), time!("15:30")])`.
///
/// ```
/// assert_eq!(downbeat::time!("15:30").to_string(), "15:30:00");
/// ```
#[doc(inline)]
pub use __time as time;

pub use crate::rpc::types::{FailedBecause, RunStatus, RunView, SkippedBecause, StartRequest, StartedBy};
pub use downbeat_client::declare_task;
pub use downbeat_macros::{TaskData, program, task};

/// Runs the product: parses the command line (`server`, `worker`, `check`, `run-once`,
/// `health`) and starts what it asks for. Call it from `main` and do nothing else there.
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
/// # Errors
///
/// When the URL is not a Postgres URL, the database cannot be reached, or a migration fails.
pub async fn migrate(database_url: &str) -> std::result::Result<(), Error> {
    store::Store::connect(database_url, 1, Migrations::Automatic).await.map(|_| ())
}

/// Everything a product's task and pipeline code uses, in one import.
pub mod prelude {
    pub use crate::{
        DateIs, Dated, Definition, DryRun, DurationExt, Event, EventDelivery, FailedBecause, Fire, ForDate, MapExt,
        NeedOn, Occurrence, Outcome, Pipeline, Program, Queue, RetryOn, Run, RunStatus, RunsWith, Schedule, Started,
        Task, TaskData, TaskError, TaskResult, Undated, WhenExt, daily_at, date, every, fail, not_ready, program, skip,
        task,
    };
    // Only the macro: the `time` module stays out of the prelude, so it cannot clash with a `time`
    // crate.
    pub use crate::__time as time;
    pub use chrono::{NaiveDate, Weekday};
    pub use serde::{Deserialize, Serialize};
}

/// What the macros' generated code refers to. Not part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::dates::parse_date;
    pub use crate::pipeline::{LinkSpec, one_parent};
    pub use crate::state::LazyState;
    pub use crate::task::{
        Choices, ProgramFn, choices, decode_input, decode_value, encode_output, program_date, program_spec, run_date,
        run_dry_run, test_date, test_dry_run, without_fields,
    };
    pub use crate::task::{CompiledTask, FunctionBody, TaskSpec};
    pub use crate::task::{Limits, OnePerField, RetryOnSet, Turn};
    pub use crate::time::parse_time;
    pub use chrono::{NaiveDate, NaiveTime};
    pub use futures::future::BoxFuture;
    pub use inventory;
    pub use serde_json::{Value, to_value};
    pub use std::sync::Arc;

    pub use crate::testing::test_call::{test_call, test_program};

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

    /// The field the macro's `one_per` key names, for its turn.
    pub const fn one_per_field(name: &'static str) -> OnePerField {
        OnePerField(name)
    }
}
