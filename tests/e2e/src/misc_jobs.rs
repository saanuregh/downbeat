//! Jobs for tests of particular rules: what a child takes from its link, how often a run is
//! prepared, which child a retry runs in, retention, and stopping.

use std::time::Duration;

use downbeat::prelude::*;

use crate::{Number, Text, shell};

/// Starts a line of children with policies of their own, for tests of what a child takes.
#[job]
pub async fn starts_line(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// On its own queue (served by no worker in the tests) and priority, after `starts_line`.
#[job(queue = "quick", priority = 5)]
pub async fn on_its_own_queue(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// Linked through a `.map` adapter that counts the parent's letters.
#[job]
pub async fn counts_letters(_run: Run, input: Number) -> JobResult<Number> {
    Ok(input)
}

/// Its condition appends one line to `<input>.conditions` each time it is tested; its function
/// takes three seconds. A test can see whether the run was prepared more than once.
#[job(attempts = 2, backoff = 1.seconds(), retry_on = [Error, Crash])]
pub async fn prepared_once(_run: Run, input: Text) -> JobResult<()> {
    let _ = input;
    tokio::time::sleep(Duration::from_secs(3)).await;
    Ok(())
}

pub(crate) fn counts_conditions(input: &Text) -> bool {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(format!("{}.conditions", input.text));
    if let Ok(file) = &mut file {
        let _ = writeln!(file, "tested");
    }
    true
}

/// Fails for a negative number.
#[job(timeout = 1.minutes(), keep_runs_at_most = 20)]
pub async fn frequent_flop(_run: Run, input: Number) -> JobResult<Number> {
    if input.n < 0 {
        return Err(JobError::msg("a negative number fails on purpose"));
    }
    Ok(input)
}

/// Sleeps this many milliseconds, ignoring a request to stop.
#[job]
pub async fn naps(_run: Run, input: Number) -> JobResult<()> {
    tokio::time::sleep(Duration::from_millis(u64::try_from(input.n).unwrap_or(0))).await;
    Ok(())
}

/// Exits with a failure as soon as it is asked to stop.
#[program]
pub fn fails_when_asked_to_stop() -> Program<()> {
    shell("trap 'exit 3' TERM; sleep 60 & wait")
}

/// A dependency whose build always fails: the definition provides it with a builder that errs.
#[derive(Debug)]
pub struct Warehouse;

/// Takes the warehouse, so its call fails while the dependency cannot be built.
#[job]
pub async fn needs_the_warehouse(_run: Run, _warehouse: &Warehouse) -> JobResult<()> {
    Ok(())
}

/// Warns once for each comma-separated part of its input, then succeeds with the input.
#[job]
pub async fn warns(run: Run, input: Text) -> JobResult<Text> {
    for part in input.text.split(',') {
        run.warn(format!("{part} skipped"));
    }
    Ok(input)
}

/// Follows `warns`, so a test can see a warned run's children run.
#[job]
pub async fn after_warns(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// Its first call warns, leaves the file its input names and fails; the next call succeeds without
/// warning.
#[job(attempts = 2, backoff = 1.seconds())]
pub async fn warns_then_recovers(run: Run, input: Text) -> JobResult<()> {
    if std::path::Path::new(&input.text).exists() {
        return Ok(());
    }
    std::fs::write(&input.text, "")?;
    run.warn("fell back on the first call");
    Err(JobError::msg("the first call fails on purpose"))
}

/// Warns, then fails.
#[job]
pub async fn warns_then_fails(run: Run) -> JobResult<()> {
    run.warn("fell back to the last good copy");
    Err(JobError::msg("fails after warning"))
}

/// Warns, then outlasts its one-second timeout and returns once asked to stop, inside its grace.
#[job(timeout = 1.seconds())]
pub async fn warns_then_times_out(run: Run) -> JobResult<()> {
    run.warn("fell back before timing out");
    run.cancelled().await;
    Err(JobError::msg("stopped on request"))
}

/// Warns with text holding a NUL character, which Postgres text cannot store.
#[job]
pub async fn warns_with_a_nul(run: Run) -> JobResult<()> {
    run.warn("row a\0b skipped");
    Ok(())
}

/// Fails with an error message holding a NUL character, which Postgres text cannot store.
#[job]
pub async fn fails_with_a_nul(_run: Run) -> JobResult<()> {
    Err(JobError::msg("bad row a\0b"))
}

/// Exists only in `production`, where no test server runs, so every start of it is refused and no
/// link creates it.
#[job(environments = ["production"])]
pub async fn only_in_production(_run: Run, date: ForDate) -> JobResult<()> {
    let _ = date;
    Ok(())
}

/// Linked before `only_in_production`, so its ending would create a child but for the environment.
#[job]
pub async fn before_production_only(_run: Run) -> JobResult<()> {
    Ok(())
}
