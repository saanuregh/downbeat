//! downbeat: schedule, chain, retry and observe jobs written as typed Rust functions, with
//! Postgres as the only dependency.
//!
//! See the user guide in `docs/` for a tour. In short: write each job as a function with
//! `#[job(…)]`, say when it runs in a pipeline function, describe the product in a
//! [`Definition`], and start it with [`run`].

mod api;
mod check;
mod child_process;
mod cli;
mod dates;
mod definition;
mod dependencies;
mod describe;
mod error;
mod evaluate;
mod events;
mod guard;
mod in_app_client;
mod job;
#[doc(hidden)]
pub mod measure;
mod periodic;
mod pipeline;
mod process;
mod process_error;
mod program_runner;
mod protocol;
mod reaper;
mod reasons;
mod registry;
mod schedule;
mod scheduler;
mod starting;
mod store;
pub mod testing;
mod units;
mod views;
mod worker;

pub use definition::{CallbackResult, Definition, Migrations, Settings};
pub use error::{DatabaseError, Error};
pub use events::{Event, EventDelivery};
pub use in_app_client::{InAppClient, InAppStart};
pub use job::{
    Backoff, EXIT_NOT_READY, FieldShape, ForDate, Job, JobData, JobError, JobResult, MAX_VALUE_BYTES, Outcome, Policy,
    Program, ProgramSpec, RetryOn, RetryOnSet, Run, Shape, Start, Started, StartedRun, Turn, not_ready, skip,
};
pub use pipeline::{
    Ended, Failure, HasParents, JobBuilder, MapExt, Mapped, Need, NeedOn, NoParents, Parents, Pipeline,
};
pub use schedule::{Day, Occurrence, Schedule, daily_at, every};
pub use units::{Bytes, BytesExt, DurationExt};

pub use downbeat_api::types::{FailedBecause, RunStatus, RunView, SkippedBecause, StartRequest, StartedBy};
pub use downbeat_macros::{JobData, command, job};

/// Runs the product: parses the command line (`scheduler`, `worker`, `check`, `run-once`,
/// `health`) and starts what it asks for. Call it from `main` and do nothing else there.
///
/// ```ignore
/// fn main() -> std::process::ExitCode {
///     downbeat::run(definition)
/// }
/// ```
pub fn run(definition: fn() -> Definition) -> std::process::ExitCode {
    if let Some(code) = child_process(definition) {
        return code;
    }
    cli::run(std::env::args_os().collect(), definition)
}

/// For a product with its own command line: runs downbeat's command line from these arguments,
/// the first being the program's name. Call [`child_process`] first, before any parsing of your own.
pub fn run_as<I, T>(args: I, definition: fn() -> Definition) -> std::process::ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString>,
{
    if let Some(code) = child_process(definition) {
        return code;
    }
    cli::run(args.into_iter().map(Into::into).collect(), definition)
}

/// When this process is a child a worker started to run job functions, runs it and returns its exit
/// code. Otherwise returns `None`. [`run`] calls this itself.
pub fn child_process(definition: fn() -> Definition) -> Option<std::process::ExitCode> {
    std::env::var(child_process::CHILD_FD).ok().map(|descriptor| child_process::main(definition, &descriptor))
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

/// The problems `check` would report for a definition, as lines of text. Empty when it is sound.
pub fn check_problems(definition: Definition) -> Vec<String> {
    match registry::Registry::build(definition, None) {
        Ok(_) => Vec::new(),
        Err(problems) => problems.iter().map(ToString::to_string).collect(),
    }
}

/// Everything a product's job and pipeline code uses, in one import.
pub mod prelude {
    pub use crate::{
        BytesExt, Day, Definition, DurationExt, Ended, Event, EventDelivery, FailedBecause, Failure, ForDate, Job,
        JobData, JobError, JobResult, MapExt, NeedOn, Occurrence, Outcome, Pipeline, Program, RetryOn, Run, RunStatus,
        Schedule, Started, command, daily_at, every, job, not_ready, skip,
    };
    pub use chrono::{NaiveDate, Weekday};
}

/// What the macros' generated code refers to. Not part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::dependencies::{Dependencies, Dependency};
    pub use crate::job::{
        Choices, ProgramFn, TurnValueFn, choices, command_date, decode_input, decode_value, encode_output, field_text,
        program_spec, run_date, test_command_date, test_date, without_fields,
    };
    pub use crate::job::{FunctionBody, JobSpec, Registered};
    pub use chrono::NaiveDate;
    pub use downbeat_api::JobName;
    pub use futures::future::BoxFuture;
    pub use inventory;
    pub use serde_json::{Value, to_value};
    pub use std::sync::Arc;

    /// Whether two names are the same, at compile time, for `serves`.
    pub const fn same_text(left: &str, right: &str) -> bool {
        let (left, right) = (left.as_bytes(), right.as_bytes());
        if left.len() != right.len() {
            return false;
        }
        let mut at = 0;
        while at < left.len() {
            if left[at] != right[at] {
                return false;
            }
            at += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::__private::same_text;

    #[test]
    fn same_text_is_true_only_for_equal_names() {
        const { assert!(same_text("send_report", "send_report")) };
        assert!(!same_text("send_report", "send_reports"), "a longer name");
        assert!(!same_text("send_report", "send_repory"), "the same length, one byte apart");
        assert!(same_text("", ""));
    }
}
