//! `backfill`: checks the task name and that `--input` is valid JSON locally, then calls
//! `backfills.start` on the server, which checks the rest.

use std::process::ExitCode;

use clap::Args;
use jiff::civil::Date;

use crate::definition::Definition;
use crate::process_error::ProcessError;

#[derive(Debug, Args)]
// Each is a switch of its own on the command line.
#[allow(clippy::struct_excessive_bools)]
pub(super) struct BackfillArgs {
    /// The task's name; `tasks` lists them.
    task: Option<String>,
    /// The first date (YYYY-MM-DD).
    #[arg(long)]
    from: Date,
    /// The last date (YYYY-MM-DD).
    #[arg(long)]
    to: Date,
    /// Pass over each date on which the latest run of every task this would run succeeded, or had
    /// nothing to do.
    #[arg(long)]
    only_missing: bool,
    /// Run this other task first on each date it has not succeeded for. Give it again for more, in order.
    #[arg(long, value_name = "TASK")]
    run_first: Vec<String>,
    /// Check none of this task's conditions. Give it again for more.
    #[arg(long, value_name = "TASK")]
    ignore_conditions_of: Vec<String>,
    /// Do not run this task, nor what follows it. Give it again for more.
    #[arg(long, value_name = "TASK")]
    leave_out: Vec<String>,
    /// Go on past a date that is not done.
    #[arg(long)]
    continue_on_failure: bool,
    /// The input for every date, as JSON.
    #[arg(long, conflicts_with = "schedule")]
    input: Option<String>,
    /// Take the input from this schedule of the task.
    #[arg(long)]
    schedule: Option<String>,
    /// Print what the backfill would do on its dates; start nothing.
    #[arg(long)]
    preview: bool,
}

#[cfg(feature = "client")]
pub(super) async fn run<S>(
    args: BackfillArgs,
    definition: Definition<S>,
    binary: &str,
) -> Result<ExitCode, ProcessError> {
    use crate::registry::Registry;
    use crate::rpc::methods;
    use crate::rpc::types::BackfillRequest;

    let registry = Registry::build_or_explain(definition)?;
    let task = match super::task_named(&registry, args.task.as_deref(), binary) {
        Ok(task) => task.spec.name,
        Err(code) => return Ok(code),
    };
    let request = BackfillRequest {
        schedule: args.schedule,
        input: super::client::input(args.input.as_deref())?,
        only_missing: args.only_missing,
        run_first: args.run_first,
        ignore_conditions_of: args.ignore_conditions_of,
        leave_out: args.leave_out,
        continue_on_failure: args.continue_on_failure,
        ..BackfillRequest::new(task, args.from, args.to)
    };
    let client = super::client::client()?;
    let start = methods::BackfillsStart { request };
    if args.preview {
        super::client::print(&client.preview(start).await?);
        return Ok(ExitCode::SUCCESS);
    }
    let started = client.call(start).await?;
    match started.id {
        Some(id) => println!("started backfill {id}: {}", started.message),
        None => println!("{}", started.message),
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(feature = "client"))]
#[expect(clippy::unused_async, reason = "matches the client-enabled signature")]
pub(super) async fn run<S>(
    _args: BackfillArgs,
    _definition: Definition<S>,
    _binary: &str,
) -> Result<ExitCode, ProcessError> {
    Err(super::needs_client("backfill"))
}
