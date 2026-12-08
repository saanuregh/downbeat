//! Tasks for tests of particular rules: what a child takes from its link, how often a run is
//! prepared, which child a retry runs in, retention, and stopping.

use std::time::Duration;

use downbeat::prelude::*;

use crate::{AppState, Number, Text, shell};

/// Starts a line of children with limits of their own, for tests of what a child takes.
#[task]
pub async fn starts_line(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// On its own queue (served by no worker in the tests) and priority, after `starts_line`.
#[task(queue = crate::QUICK, priority = 5)]
pub async fn on_its_own_queue(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Linked through a `.map` adapter that counts the parent's letters.
#[task]
pub async fn counts_letters(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

/// Its condition appends one line to `<input>.conditions` each time it is tested; its function
/// takes three seconds. A test can see whether the run was prepared more than once.
#[task(accepts = counts_conditions, attempts = 2, backoff = 1.seconds(), retry_on = [Error, Crash])]
pub async fn prepared_once(_run: Run, input: Text) -> TaskResult<()> {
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
#[task(timeout = 1.minutes(), keep_runs_at_most = 20)]
pub async fn frequent_flop(_run: Run, input: Number) -> TaskResult<Number> {
    if input.n < 0 {
        return Err(TaskError::msg("a negative number fails on purpose"));
    }
    Ok(input)
}

/// Sleeps this many milliseconds, ignoring a request to stop.
#[task]
pub async fn naps(_run: Run, input: Number) -> TaskResult<()> {
    tokio::time::sleep(Duration::from_millis(u64::try_from(input.n).unwrap_or(0))).await;
    Ok(())
}

/// Stores a checkpoint, waits until its run is asked to stop, then ends as its input says: `ok`
/// succeeds, `fail` calls `fail`, and anything else returns an error. `error now` returns the
/// error at once, never asked to stop.
#[task]
pub async fn stops_as_told(run: Run, input: Text) -> TaskResult<Text> {
    if input.text == "error now" {
        return Err(TaskError::msg("stopped at row 500"));
    }
    run.checkpoint(&"half done").await?;
    run.cancelled().await;
    match input.text.as_str() {
        "ok" => Ok(input),
        "fail" => fail("the account closed"),
        _ => Err(TaskError::msg("stopped at row 500")),
    }
}

/// Exits with a failure as soon as it is asked to stop.
#[program]
pub fn fails_when_asked_to_stop() -> Program {
    shell("trap 'exit 3' TERM; sleep 60 & wait")
}

/// Takes the state, so its child builds it, and returns the id of the process that built it.
#[task]
pub async fn reads_the_state(_run: Run, state: &AppState) -> TaskResult<u32> {
    Ok(state.built_in)
}

/// Warns once for each comma-separated part of its input, then succeeds with the input.
#[task]
pub async fn warns(run: Run, input: Text) -> TaskResult<Text> {
    for part in input.text.split(',') {
        run.warn(format!("{part} skipped"));
    }
    Ok(input)
}

/// Follows `warns`, so a test can see a warned run's children run.
#[task]
pub async fn after_warns(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Its first call warns, leaves the file its input names and fails; the next call succeeds without
/// warning.
#[task(attempts = 2, backoff = 1.seconds())]
pub async fn warns_then_recovers(run: Run, input: Text) -> TaskResult<()> {
    if std::path::Path::new(&input.text).exists() {
        return Ok(());
    }
    std::fs::write(&input.text, "")?;
    run.warn("fell back on the first call");
    Err(TaskError::msg("the first call fails on purpose"))
}

/// Warns, then fails.
#[task]
pub async fn warns_then_fails(run: Run) -> TaskResult<()> {
    run.warn("fell back to the last good copy");
    Err(TaskError::msg("fails after warning"))
}

/// Warns, then outlasts its one-second timeout and returns once asked to stop, inside its grace.
#[task(timeout = 1.seconds())]
pub async fn warns_then_times_out(run: Run) -> TaskResult<()> {
    run.warn("fell back before timing out");
    run.cancelled().await;
    Err(TaskError::msg("stopped on request"))
}

/// Warns with text holding a NUL character, which Postgres text cannot store.
#[task]
pub async fn warns_with_a_nul(run: Run) -> TaskResult<()> {
    run.warn("row a\0b skipped");
    Ok(())
}

/// Fails with an error message holding a NUL character, which Postgres text cannot store.
#[task]
pub async fn fails_with_a_nul(_run: Run) -> TaskResult<()> {
    Err(TaskError::msg("bad row a\0b"))
}
