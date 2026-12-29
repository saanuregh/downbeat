//! `start`: checks the task name and that `--input` is valid JSON locally, then calls `tasks.start`
//! on the server, which validates the input against its deployed schema.

use std::process::ExitCode;

use clap::Args;

use crate::definition::Definition;
use crate::process_error::ProcessError;

#[derive(Debug, Args)]
pub(super) struct StartArgs {
    /// The task's name; `tasks` lists them.
    task: Option<String>,
    /// The input, as JSON. Default `null`.
    #[arg(long)]
    input: Option<String>,
    /// The date the run is for (YYYY-MM-DD); default the task's latest date.
    #[arg(long)]
    for_date: Option<jiff::civil::Date>,
    /// Run even when the task's conditions are false.
    #[arg(long)]
    ignore_conditions: bool,
    /// Print what the start would do, and the conditions that are false now; start nothing.
    #[arg(long)]
    preview: bool,
}

#[cfg(feature = "client")]
pub(super) async fn run<S>(args: StartArgs, definition: Definition<S>, binary: &str) -> Result<ExitCode, ProcessError> {
    use crate::registry::Registry;
    use crate::rpc::methods;
    use crate::rpc::types::{StartRequest, Started};

    let registry = Registry::build_or_explain(definition)?;
    let name = match super::task_named(&registry, args.task.as_deref(), binary) {
        Ok(task) => task.spec.name.to_owned(),
        Err(code) => return Ok(code),
    };
    let input = super::client::input(args.input.as_deref())?;
    let mut request = StartRequest::new(input.unwrap_or_default());
    if let Some(date) = args.for_date {
        request = request.for_date(date);
    }
    if args.ignore_conditions {
        request = request.ignore_conditions();
    }
    let client = super::client::client()?;
    let start = methods::TasksStart { name, request, idempotency_key: None };
    if args.preview {
        let preview = client.preview(start).await?;
        super::client::print(&preview);
        return Ok(ExitCode::SUCCESS);
    }
    let started = client.call(start).await?;
    println!(
        "{}",
        match started {
            Started::New(id) => format!("created run {id}"),
            Started::Joined(id) => format!("joined run {id}, already queued for the same work"),
            Started::Repeated(id) => format!("repeated run {id}, made by an earlier start with the same key"),
            Started::Unknown(id) => format!("started run {id}"),
        }
    );
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(feature = "client"))]
#[expect(clippy::unused_async, reason = "matches the client-enabled signature")]
pub(super) async fn run<S>(
    _args: StartArgs,
    _definition: Definition<S>,
    _binary: &str,
) -> Result<ExitCode, ProcessError> {
    Err(super::needs_client("start"))
}
