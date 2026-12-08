//! Tasks for tests of the run lifecycle: claims, retries, joins, turns and conditions.

use std::time::Duration;

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

use crate::scheduling_tasks::never_a_date;
use crate::{AppState, InLane, Number, ScheduleGroup, Text, positive, shell};

/// Writes `written_only` but never reads it back, so a value it writes itself has a field its
/// decoder does not know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Lopsided {
    pub kept: String,
    #[serde(skip_deserializing)]
    pub written_only: String,
}

/// Holds a `Lopsided`, so its unknown field is one level down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Wrapped {
    pub inner: Lopsided,
}

/// A market, to pick from a list in the console.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Market {
    Nse,
    Bse,
    #[serde(rename = "MCX")]
    Mcx,
}

/// What `reads_a_market` reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct MarketDay {
    /// The market whose files to read.
    pub market: Market,
    /// Another market to compare with.
    pub compare_with: Option<Market>,
    /// Markets whose holidays count too.
    pub holidays_of: Vec<Market>,
}

/// Reads one market's files.
///
/// Each market publishes at its own time.
#[task]
pub async fn reads_a_market(_run: Run, input: MarketDay) -> TaskResult<()> {
    let _ = input;
    Ok(())
}

#[task]
pub async fn takes_lopsided(_run: Run, input: Wrapped) -> TaskResult<Text> {
    Ok(Text { text: input.inner.kept })
}

/// Starts `takes_lopsided` with an unknown field, and returns what the start answered.
#[task]
pub async fn starts_lopsided(run: Run) -> TaskResult<Text> {
    let input = Wrapped { inner: Lopsided { kept: "a".into(), written_only: "b".into() } };
    let text = match run.start(takes_lopsided, input).await {
        Ok(started) => format!("started {}", started.run_id()),
        Err(error) => format!("{error:?}"),
    };
    Ok(Text { text })
}

/// Tries to save a checkpoint over 64 KiB, and returns what it answered.
#[task]
pub async fn checkpoints_too_much(run: Run) -> TaskResult<Text> {
    let huge = "x".repeat(70 * 1024);
    let text = run.checkpoint(&huge).await.map_or_else(|error| format!("{error:?}"), |()| "stored".into());
    Ok(Text { text })
}

/// Kills its own shell with SIGKILL; may be tried twice.
#[program]
pub fn kills_itself() -> Program {
    shell("kill -9 $$")
}

/// Exits with 3; may be tried twice.
#[program]
pub fn exits_with_three() -> Program {
    shell("exit 3")
}

/// Panics, though every retryable kind is listed and attempts remain.
#[task]
pub async fn panics_with_attempts(_run: Run) -> TaskResult<()> {
    panic!("this task panics on purpose");
}

/// Returns more than 64 KiB, though every retryable kind is listed and attempts remain.
#[task]
pub async fn too_big_with_attempts(_run: Run) -> TaskResult<String> {
    Ok("x".repeat(70 * 1024))
}

/// Takes a number; a test stores an input that does not decode.
#[task]
pub async fn bad_input_with_attempts(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

/// Always fails, and waits a minute before its second attempt.
#[task]
pub async fn fails_then_waits_a_minute(_run: Run) -> TaskResult<()> {
    Err(TaskError::msg("fails on purpose"))
}

/// A queue no worker in the tests serves.
pub const NOBODY_SERVES: Queue = Queue::named("nobody_serves");

/// On a queue no worker in the tests serves.
#[task]
pub async fn on_an_unserved_queue(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// One run per lane at a time; not ready until the file its text names exists.
#[task]
pub async fn waits_its_turn_for_file(_run: Run, input: InLane) -> TaskResult<()> {
    if !std::path::Path::new(&input.text).exists() {
        return not_ready(format!("{} is not there yet", input.text));
    }
    Ok(())
}

/// `counts_conditions` for a run in a lane.
fn counts_lane_conditions(input: &InLane) -> bool {
    crate::counts_conditions(&Text { text: input.text.clone() })
}

/// Needed first by `two_needs`.
#[task]
pub async fn needed_first(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Needed second by `two_needs`.
#[task]
pub async fn needed_second(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Needs `needed_first`, then `needed_second`, each done within a minute, or is skipped.
#[task]
pub async fn two_needs(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Followed by `changed_after_rehearsal`; may be asked for a dry run.
#[task]
pub async fn rehearses_a_change(_run: Run, _dry_run: DryRun, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// `if_changed`, linked after `rehearses_a_change`, so a dry-run chain reaches it too.
#[task]
pub async fn changed_after_rehearsal(_run: Run, _dry_run: DryRun, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Needed by `needs_a_rehearsed_task`; may be asked for a dry run.
#[task]
pub async fn rehearsed_need(_run: Run, _dry_run: DryRun) -> TaskResult<()> {
    Ok(())
}

/// Needs `rehearsed_need` done within a minute, or is skipped.
#[task]
pub async fn needs_a_rehearsed_task(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// `if_changed`, with no link.
#[task]
pub async fn only_when_changed(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Starts `only_when_changed` with the text `same`.
#[task]
pub async fn starts_only_when_changed(run: Run, input: Text) -> TaskResult<Text> {
    let _ = input;
    let started = run.start(only_when_changed, Text { text: "same".into() }).await?;
    Ok(Text { text: started.run_id().to_string() })
}

/// Skipped unless its number is positive; `after_may_skip` follows it with `.after`. Its schedule
/// in the `Firing` group gives it zero.
#[task]
pub async fn may_skip(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

#[task]
pub async fn after_may_skip(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

/// Hands its text to `takes_turns_slowly`.
#[task]
pub async fn relays(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// One run per lane at a time, after `relays`, which puts every run in one lane; its condition
/// appends a line to `<text>.conditions` each time the run is prepared, and it takes three seconds.
#[task]
pub async fn takes_turns_slowly(_run: Run, input: InLane) -> TaskResult<()> {
    let _ = input;
    tokio::time::sleep(Duration::from_secs(3)).await;
    Ok(())
}

/// Always fails; its backoff doubles from one second.
#[task]
pub async fn doubles_its_wait(_run: Run) -> TaskResult<()> {
    Err(TaskError::msg("fails on purpose"))
}

/// Reports its text as progress, then takes four seconds.
#[task]
pub async fn reports_progress(run: Run, input: Text) -> TaskResult<()> {
    run.progress(input.text);
    tokio::time::sleep(Duration::from_secs(4)).await;
    Ok(())
}

/// `if_changed`, on a schedule every second in the `Rules` schedule group that always gives the text
/// `same`.
#[task]
pub async fn ticks_unless_unchanged(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Sleeps this many milliseconds on the `quick` queue.
#[task]
pub async fn naps_on_the_quick_queue(_run: Run, input: crate::Number) -> TaskResult<()> {
    tokio::time::sleep(std::time::Duration::from_millis(u64::try_from(input.n).unwrap_or(0))).await;
    Ok(())
}

/// Ends its own child process with exit status 3, while its function runs.
#[task]
pub async fn exits_by_itself(_run: Run) -> TaskResult<()> {
    std::process::exit(3);
}

/// Not ready until the file its input names exists; checked again every two seconds.
#[task]
pub async fn not_ready_for_two_seconds(_run: Run, input: Text) -> TaskResult<()> {
    if !std::path::Path::new(&input.text).exists() {
        return not_ready(format!("{} is not there yet", input.text));
    }
    Ok(())
}

/// Exits 75 (not ready) until the file its input names exists; checked again every two seconds.
#[program]
pub fn exits_not_ready_for_two_seconds(input: Text) -> Program {
    shell(r#"[ -e "$WAIT_FOR" ] && exit 0; exit 75"#).env("WAIT_FOR", input.text)
}

/// A program that does not exist; may be tried twice.
#[program]
pub fn program_is_missing() -> Program {
    Program::new("/nonexistent/downbeat-no-such-program")
}

/// Saves the checkpoint `stored at once`, then creates the file its input names, then takes four
/// seconds.
#[task]
pub async fn checkpoints_then_marks(run: Run, input: Text) -> TaskResult<()> {
    run.checkpoint(&"stored at once").await?;
    std::fs::write(&input.text, "")?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    Ok(())
}

/// Saves the checkpoint `stored at once`, then creates the file its input names, then waits a minute,
/// long past any stop a test makes.
#[task]
pub async fn checkpoints_marks_then_waits(run: Run, input: Text) -> TaskResult<()> {
    run.checkpoint(&"stored at once").await?;
    std::fs::write(&input.text, "")?;
    tokio::time::sleep(Duration::from_secs(60)).await;
    Ok(())
}

/// Saves a checkpoint and fails at once, before any heartbeat; may be tried twice. A call that finds
/// a checkpoint returns it.
#[task]
pub async fn checkpoints_then_fails(run: Run) -> TaskResult<Text> {
    if let Some(text) = run.last_checkpoint::<String>() {
        return Ok(Text { text });
    }
    run.checkpoint(&"saved before failing").await?;
    Err(TaskError::msg("fails on purpose after saving a checkpoint"))
}

/// Fails with `fail`, though attempts remain and `retry_on` lists every retryable kind.
#[task]
pub async fn fails_for_good(_run: Run) -> TaskResult<()> {
    fail("the account is closed")
}

/// Takes 300 ms and writes `<child pid> <start ns> <end ns>` to the file its input names.
#[task]
pub async fn records_its_span(_run: Run, input: Text) -> TaskResult<()> {
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let start = now();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let end = now();
    std::fs::write(&input.text, format!("{} {start} {end}", std::process::id()))?;
    Ok(())
}

/// Fails when its text starts with `fail`, is skipped when it starts with `skip`, and succeeds
/// otherwise; `follows_success` follows it.
#[task]
pub async fn ends_as_told(_run: Run, input: Text) -> TaskResult<Text> {
    if input.text.starts_with("fail") {
        return Err(TaskError::msg("fails on purpose"));
    }
    if input.text.starts_with("skip") {
        return skip("skipped on purpose");
    }
    Ok(input)
}

#[task]
pub async fn follows_success(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Expected to succeed every two seconds, so a test sees it fall overdue quickly.
#[task]
pub async fn expected_often(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Expected to succeed every two seconds, with a schedule that never fires: its dates rule turns
/// every date off.
#[task]
pub async fn expected_but_never_fires(_run: Run) -> TaskResult<()> {
    Ok(())
}

pub(crate) fn runtime_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    const RULES: &[ScheduleGroup] = &[ScheduleGroup::Rules];
    pipeline
        .task(expected_but_never_fires)
        .dates(never_a_date)
        .expect_success_every(2.seconds())
        .schedule(daily_at([time!("03:00")]));
    // Fires at 03:00 only, which no test waits for; run now builds its input, which has a field the
    // decoder does not read back.
    pipeline.task(takes_lopsided).schedules(schedules.when_in(
        RULES,
        daily_at([time!("03:00")]).input(Wrapped { inner: Lopsided { kept: "a".into(), written_only: "b".into() } }),
    ));
    // Fires at 03:00 only, which no test waits for; its input shows in the console's start form.
    pipeline.task(reads_a_market).schedules(schedules.when_in(
        RULES,
        daily_at([time!("03:00")]).named("reads_bse").input(MarketDay {
            market: Market::Bse,
            compare_with: None,
            holidays_of: vec![Market::Nse],
        }),
    ));
    pipeline.task(starts_lopsided);
    pipeline.task(checkpoints_too_much);
    pipeline.task(kills_itself).attempts(2).backoff(1.seconds());
    pipeline.task(exits_with_three).attempts(2).backoff(1.seconds());
    pipeline.task(panics_with_attempts).attempts(3).backoff(1.seconds()).retry_on([
        RetryOn::Error,
        RetryOn::Timeout,
        RetryOn::Crash,
    ]);
    pipeline.task(too_big_with_attempts).attempts(3).backoff(1.seconds()).retry_on([
        RetryOn::Error,
        RetryOn::Timeout,
        RetryOn::Crash,
    ]);
    pipeline.task(bad_input_with_attempts).attempts(3).backoff(1.seconds()).retry_on([
        RetryOn::Error,
        RetryOn::Timeout,
        RetryOn::Crash,
    ]);
    pipeline.task(fails_then_waits_a_minute).attempts(2).backoff(1.minutes());
    pipeline.task(on_an_unserved_queue).queue(NOBODY_SERVES);
    pipeline.task(waits_its_turn_for_file).one_per("lane").recheck_every(1.seconds());
    pipeline.task(needed_first);
    pipeline.task(needed_second);
    pipeline.task(two_needs).needs(needed_first.done_within(1.minutes())).needs(needed_second.done_within(1.minutes()));
    pipeline.task(only_when_changed).if_changed();
    pipeline.task(rehearses_a_change);
    pipeline.task(changed_after_rehearsal).if_changed().after(rehearses_a_change);
    pipeline.task(rehearsed_need);
    pipeline.task(needs_a_rehearsed_task).needs(rehearsed_need.done_within(1.minutes()));
    pipeline.task(starts_only_when_changed);
    // Its input is zero, which `positive` does not accept, so every run it starts is skipped.
    pipeline.task(may_skip).accepts(positive).schedules(
        schedules.when_in(&[ScheduleGroup::Firing], every(10.minutes()).named("may_skip_zero").input(Number { n: 0 })),
    );
    pipeline.task(after_may_skip).after(may_skip);
    pipeline.task(relays);
    pipeline
        .task(takes_turns_slowly)
        .accepts(counts_lane_conditions)
        .one_per("lane")
        .after(relays.map(|relayed: Text| InLane { lane: "slow".into(), text: relayed.text }));
    pipeline.task(doubles_its_wait).attempts(3).backoff(1.seconds()..=8.seconds());
    pipeline.task(reports_progress);
    pipeline
        .task(ticks_unless_unchanged)
        .if_changed()
        // Daily, so its runs never expire: under a loaded test run a worker may take longer than a
        // second to claim a run, which would expire one from a schedule every second.
        .schedules(schedules.when_in(RULES, daily_at([time!("00:00")]).input(Text { text: "same".into() })));
    pipeline
        .task(naps_on_the_quick_queue)
        .queue(crate::QUICK)
        .attempts(2)
        .backoff(1.seconds())
        .retry_on([RetryOn::Error, RetryOn::Crash]);
    pipeline.task(exits_by_itself);
    pipeline.task(not_ready_for_two_seconds).recheck_every(2.seconds());
    pipeline.task(exits_not_ready_for_two_seconds).recheck_every(2.seconds());
    pipeline.task(program_is_missing).attempts(2).backoff(1.seconds());
    pipeline.task(checkpoints_then_marks);
    pipeline.task(checkpoints_marks_then_waits);
    pipeline.task(checkpoints_then_fails).attempts(2).backoff(1.seconds());
    pipeline.task(fails_for_good).attempts(3).backoff(1.seconds()).retry_on([
        RetryOn::Error,
        RetryOn::Timeout,
        RetryOn::Crash,
    ]);
    pipeline.task(records_its_span);
    pipeline.task(ends_as_told);
    pipeline.task(follows_success).after(ends_as_told);
    pipeline.task(expected_often).expect_success_every(2.seconds());
}
