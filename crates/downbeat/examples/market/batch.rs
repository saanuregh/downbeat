//! The `batch` pipeline: jobs started by hand in the console that show policies, failures and
//! programs. Some fail on purpose, so the console has a retry that recovers, a timeout, a panic, a
//! crash and a run over its memory limit to show. Others show a preset, a job that waits for its
//! input to arrive, runs started from a job, a program run as one step, a program job that skips or is
//! not ready, and a secret hidden in a failed program's output.

use downbeat::prelude::*;

use crate::accounts::Broker;

/// The policies of the product's heavy batch jobs: the `heavy` queue and an hour to finish.
pub(crate) const BATCH: downbeat::Policy =
    downbeat::Policy { queue: "heavy", timeout: std::time::Duration::from_secs(3600), ..downbeat::Policy::DEFAULT };

/// Rebuilds the search index, with the product's batch preset and a name of its own.
#[job(preset = BATCH, name = "rebuild_index", attempts = 2)]
async fn rebuild_search_index(run: Run) -> JobResult<()> {
    run.progress("rebuilding the search index");
    Ok(())
}

/// Exists to show a retry in the demo: the first attempt fails, the second succeeds.
#[job(attempts = 3, backoff = 5.seconds()..=20.seconds())]
pub(crate) async fn fails_once(run: Run) -> JobResult<()> {
    if run.attempt() == 1 {
        return Err(JobError::msg("the first attempt fails on purpose"));
    }
    run.progress(format!("succeeded on attempt {}", run.attempt()));
    Ok(())
}

/// Exists to show a timeout in the demo: the first attempt runs past its three seconds and is
/// tried again, and the second returns at once.
#[job(timeout = 3.seconds(), retry_on = [Error, Timeout], attempts = 2, kill_grace = 2.seconds())]
pub(crate) async fn times_out_once(run: Run) -> JobResult<()> {
    if run.attempt() == 1 {
        run.progress("sleeping for 10 seconds");
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
            () = run.cancelled() => return Err(JobError::msg("stopped on request")),
        }
    }
    run.progress(format!("done on attempt {}", run.attempt()));
    Ok(())
}

/// Exists to show a panic in the demo: it always panics, and a panic is never tried again.
#[job]
async fn panics_on_purpose(_run: Run) -> JobResult<()> {
    panic!("this job panics on purpose");
}

/// Exists to show a crash in the demo: it aborts its process, which then pages someone.
#[job]
pub(crate) async fn crashes_on_purpose(_run: Run) -> JobResult<()> {
    std::process::abort();
}

/// Exists to show the memory limit in the demo: it fills 256 MiB under a 64 MiB limit, and holds
/// it long enough for the worker to notice.
#[job(max_memory = 64.mib())]
async fn uses_too_much_memory(run: Run) -> JobResult<()> {
    run.progress("filling 256 MiB");
    let filled = std::hint::black_box(vec![1u8; 256 << 20]);
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    drop(filled);
    Ok(())
}

/// Pages whoever is on call when `crashes_on_purpose` fails for good, and skips otherwise.
#[job(priority = 10)]
pub(crate) async fn page_oncall(run: Run, ended: Ended<()>) -> JobResult<()> {
    match ended {
        Ended::Failed(failure) => {
            run.progress(format!("paging on call: {} failed: {}", failure.job, failure.reason));
            Ok(())
        }
        _ => skip("crashes_on_purpose did not fail"),
    }
}

/// Waits for the day's upload, which arrives two minutes after the run is due.
#[job(recheck_every = 30.seconds(), give_up_after = 1.hours())]
pub(crate) async fn wait_for_upload(run: Run) -> JobResult<()> {
    if run.now() < run.due_at() + chrono::Duration::minutes(2) {
        return not_ready("the upload has not arrived");
    }
    run.progress("the upload has arrived");
    Ok(())
}

/// Which brokers to render reports for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub(crate) struct ReportRequest {
    /// The brokers to render a report for, one run each.
    pub(crate) brokers: Vec<Broker>,
    /// A note for the people who read the reports.
    pub(crate) note: Option<String>,
}

/// Starts one `render_report` for each broker asked for, ahead of other work in its queue.
#[job]
pub(crate) async fn fan_out_reports(run: Run, request: ReportRequest) -> JobResult<()> {
    for broker in request.brokers {
        run.start(render_report, broker).priority(5).await?;
    }
    Ok(())
}

/// Renders one broker's report.
#[job]
pub(crate) async fn render_report(run: Run, broker: Broker) -> JobResult<()> {
    run.progress(format!("rendering the report for {broker} as run {}", run.id()));
    Ok(())
}

/// What the scrip master program read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub(crate) struct Scrips {
    pub(crate) rows: u64,
}

/// Reads the scrip master with a program, as one step, and keeps the row count at once.
#[job]
pub(crate) async fn read_scripmaster(run: Run) -> JobResult<u64> {
    let scrips: Scrips =
        run.run_program(Program::new("/bin/sh").args(["-c", "echo '{\"rows\": 42}' > \"$JOB_OUTPUT_FILE\""])).await?;
    run.checkpoint_now(&scrips.rows).await?;
    Ok(scrips.rows)
}

/// Imports the day's trades: not ready in even minutes, and skipped in odd ones as there is no
/// trades file.
#[program]
pub(crate) fn import_trades() -> Program<()> {
    Program::new("/bin/sh").args([
        "-c",
        "if [ $(( $(date +%-M) % 2 )) -eq 0 ]; then echo 'the trades file is not here yet' >&2; exit 75; fi; \
         echo '{\"skip\": \"no trades file today\"}' > \"$JOB_OUTPUT_FILE\"",
    ])
}

/// Uploads the report with a secret token. It fails, so the console shows its stored standard
/// error with the token and the password hidden.
#[program]
pub(crate) fn upload_report() -> Program<()> {
    Program::new("/bin/sh")
        .args([
            "-c",
            "echo \"uploading with token $DEMO_UPLOAD_TOKEN\" >&2; echo 'connecting with password=hunter2' >&2; exit 1",
        ])
        .pass_secret_env(["DEMO_UPLOAD_TOKEN"])
}

pub(crate) fn batch(pipeline: &mut Pipeline) {
    pipeline.job(rebuild_search_index);
    pipeline.job(fails_once);
    pipeline.job(times_out_once);
    pipeline.job(panics_on_purpose);
    pipeline.job(crashes_on_purpose);
    pipeline.job(uses_too_much_memory);
    pipeline.job(page_oncall).after_any(crashes_on_purpose);
    pipeline.job(wait_for_upload);
    pipeline.job(fan_out_reports);
    pipeline.job(render_report);
    pipeline.job(read_scripmaster);
    pipeline.job(import_trades);
    pipeline.job(upload_report);
}
