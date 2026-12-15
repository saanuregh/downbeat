//! The `batch` pipeline: tasks started by hand in the console that show limits, failures and
//! programs. Some fail on purpose, so the console has a retry that recovers, a timeout, a panic and
//! a crash to show. Others show a task on the heavy queue, a task that waits for its input to arrive, a report
//! that follows the request for it, a program run as one step, a program that skips or is not ready, and a secret
//! hidden in a failed program's output.

use downbeat::prelude::*;

use crate::accounts::Broker;
use crate::{HEAVY, Market};

/// Rebuilds the search index, on the heavy queue with an hour to finish, under a name of its own.
#[task(name = "rebuild_index")]
async fn rebuild_search_index(run: Run) -> TaskResult<()> {
    run.progress("rebuilding the search index");
    Ok(())
}

/// Exists to show a retry in the demo: the first try fails, the retry succeeds.
#[task]
pub(crate) async fn fails_once(run: Run) -> TaskResult<()> {
    if run.retries_so_far() == 0 {
        return Err(TaskError::msg("the first try fails on purpose"));
    }
    run.progress(format!("succeeded on retry {}", run.retries_so_far()));
    Ok(())
}

/// Exists to show a timeout in the demo: the first try runs past its three seconds and is
/// tried again, and the retry returns at once.
#[task]
pub(crate) async fn times_out_once(run: Run) -> TaskResult<()> {
    if run.retries_so_far() == 0 {
        run.progress("sleeping for 10 seconds");
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
            () = run.until_asked_to_stop() => return Err(TaskError::msg("stopped on request")),
        }
    }
    run.progress(format!("done on retry {}", run.retries_so_far()));
    Ok(())
}

/// Exists to show a panic in the demo: it always panics, and a panic is never tried again.
#[task]
async fn panics_on_purpose() -> TaskResult<()> {
    panic!("this task panics on purpose");
}

/// Exists to show a crash in the demo: it aborts its process, and the definition's event callback
/// prints an alert.
#[task]
pub(crate) async fn crashes_on_purpose() -> TaskResult<()> {
    std::process::abort();
}

/// Waits for the day's upload, which arrives two minutes after the run is due.
#[task]
pub(crate) async fn wait_for_upload(run: Run) -> TaskResult<()> {
    if run.now() < run.due_at() + downbeat::jiff::SignedDuration::from_mins(2) {
        return not_ready("the upload has not arrived");
    }
    run.progress("the upload has arrived");
    Ok(())
}

/// Which broker to render a report for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub(crate) struct ReportRequest {
    /// The broker to render a report for.
    pub(crate) broker: Broker,
    /// A note for the people who read the report.
    pub(crate) note: Option<String>,
}

/// Takes a request for a report and passes its broker to `render_report`, which follows it.
#[task]
pub(crate) async fn request_report(run: Run, request: ReportRequest) -> TaskResult<Broker> {
    if let Some(note) = &request.note {
        run.progress(format!("note: {note}"));
    }
    Ok(request.broker)
}

/// Renders one broker's report, ahead of other work in its queue.
#[task]
pub(crate) async fn render_report(run: Run, broker: Broker) -> TaskResult<()> {
    run.progress(format!("rendering the report for {broker} as run {}", run.id()));
    Ok(())
}

/// Refreshes the scrip master with a program, as one step, and records at once that the step is
/// done, so a later attempt does not refresh it again.
#[task]
pub(crate) async fn read_instruments(run: Run) -> TaskResult<()> {
    if run.last_checkpoint::<bool>().is_none() {
        run.run_program(Program::new("/bin/sh").args(["-c", "echo 'refreshing the scrip master'"])).await?;
        run.checkpoint(&true).await?;
    }
    run.progress("reading the instruments");
    Ok(())
}

/// Imports the day's trades: not ready in even minutes, and skipped in odd ones as there is no
/// trades file.
#[task]
pub(crate) async fn import_trades(run: Run) -> TaskResult<()> {
    run.run_program(Program::new("/bin/sh").args([
        "-c",
        "if [ $(( $(date +%-M) % 2 )) -eq 0 ]; then echo 'the trades file is not here yet' >&2; exit 75; fi; \
         echo 'no trades file today' >&2; exit 76",
    ]))
    .await
}

/// Uploads the report with a secret token. It fails, so the console shows its stored standard
/// error with the token hidden.
#[task]
pub(crate) async fn upload_report(run: Run) -> TaskResult<()> {
    run.run_program(
        Program::new("/bin/sh")
            .args(["-c", "echo \"uploading with token $DEMO_UPLOAD_TOKEN\" >&2; exit 1"])
            .pass_secret_env(["DEMO_UPLOAD_TOKEN"]),
    )
    .await
}

pub(crate) fn batch(pipeline: &mut Pipeline<Market>) {
    pipeline.task(rebuild_search_index).queue(HEAVY).timeout(1.hours()).retries(1);
    pipeline.task(fails_once).retries(2).retry_after(5.seconds()..=20.seconds());
    pipeline
        .task(times_out_once)
        .timeout(3.seconds())
        .retry_on([Failure::Error, Failure::Timeout])
        .retries(1)
        .time_to_stop(2.seconds());
    pipeline.task(panics_on_purpose);
    pipeline.task(crashes_on_purpose);
    pipeline.task(wait_for_upload).if_not_ready_wait(30.seconds()).start_within(1.hours());
    pipeline.task(request_report);
    pipeline.task(render_report).priority(5).after(request_report);
    pipeline.task(read_instruments);
    pipeline.task(import_trades);
    pipeline.task(upload_report);
}
