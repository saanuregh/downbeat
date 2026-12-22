//! Tasks for tests of the run lifecycle: claims, retries, joins, turns and conditions.

use std::time::Duration;

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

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

/// Returns a text Postgres cannot store.
#[task]
pub async fn returns_a_nul(_run: Run) -> TaskResult<String> {
    Ok("a\0b".into())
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

/// Tries to save a checkpoint over 64 KiB, and returns what it answered.
#[task]
pub async fn checkpoints_too_much(run: Run) -> TaskResult<Text> {
    let huge = "x".repeat(70 * 1024);
    let text = run.checkpoint(&huge).await.map_or_else(|error| format!("{error:?}"), |()| "stored".into());
    Ok(Text { text })
}

/// Kills its own shell with SIGKILL; may be tried twice.
#[task]
pub async fn kills_itself(run: Run) -> TaskResult<()> {
    run.run_program(shell("kill -9 $$")).await
}

/// Exits with 3; may be tried twice.
#[task]
pub async fn exits_with_three(run: Run) -> TaskResult<()> {
    run.run_program(shell("exit 3")).await
}

/// Panics, though every retryable kind is listed and retries remain.
#[task]
pub async fn panics_with_attempts(_run: Run) -> TaskResult<()> {
    panic!("this task panics on purpose");
}

/// Returns more than 64 KiB, though every retryable kind is listed and retries remain.
#[task]
pub async fn too_big_with_attempts(_run: Run) -> TaskResult<String> {
    Ok("x".repeat(70 * 1024))
}

/// Takes a number; a test stores an input that does not decode.
#[task]
pub async fn bad_input_with_attempts(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

/// Always fails, and waits a minute before its retry.
#[task]
pub async fn fails_then_waits_a_minute(_run: Run) -> TaskResult<()> {
    fail("fails on purpose")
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

/// Puts a relayed text in the `slow` lane, for `takes_turns_slowly`.
fn in_slow_lane(relayed: Text) -> InLane {
    InLane { lane: "slow".into(), text: relayed.text }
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

/// After `rehearses_a_change.when_changed()`, so a dry-run chain reaches it too.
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

/// Fails the first time it finds no file at its text, leaving one there; once the file is there it
/// takes three seconds. One retry, a second later.
#[task]
pub async fn fails_once_per_file(_run: Run, input: Text) -> TaskResult<()> {
    if !std::path::Path::new(&input.text).exists() {
        std::fs::write(&input.text, "failed once")?;
        return fail("fails on purpose the first time");
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    Ok(())
}

/// Always fails; its `retry_after` wait doubles from one second.
#[task]
pub async fn doubles_its_wait(_run: Run) -> TaskResult<()> {
    fail("fails on purpose")
}

/// Reports its text as progress, then takes four seconds.
#[task]
pub async fn reports_progress(run: Run, input: Text) -> TaskResult<()> {
    run.progress(input.text);
    tokio::time::sleep(Duration::from_secs(4)).await;
    Ok(())
}

/// On a schedule daily at midnight in the `Rules` schedule group that always gives the text `same`.
#[task]
pub async fn ticks_at_midnight(_run: Run, input: Text) -> TaskResult<Text> {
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
#[task]
pub async fn exits_not_ready_for_two_seconds(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(shell(r#"[ -e "$WAIT_FOR" ] && exit 0; exit 75"#).env("WAIT_FOR", input.text)).await
}

/// Its program step names a program that does not exist; may be tried twice.
#[task]
pub async fn program_is_missing(run: Run) -> TaskResult<()> {
    run.run_program(Program::new("/nonexistent/downbeat-no-such-program")).await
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
    fail("fails on purpose after saving a checkpoint")
}

/// Fails with `fail_without_retry`, though retries remain and `retry_on` lists every retryable kind.
#[task]
pub async fn fails_for_good(_run: Run) -> TaskResult<()> {
    fail_without_retry("the account is closed")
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
        return fail("fails on purpose");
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

/// Expected to succeed every two seconds, with a daily schedule at 03:00 UTC.
#[task]
pub async fn expected_but_never_fires(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Takes two seconds, so a test can act between a run's claim and its function.
fn slowly(_input: &Number) -> bool {
    std::thread::sleep(Duration::from_secs(2));
    true
}

#[task]
pub async fn accepts_slowly(_run: Run, _input: Number) -> TaskResult<()> {
    Ok(())
}

/// Its history is kept for an hour. An odd number fails.
#[task]
pub async fn kept_for_an_hour(_run: Run, input: Number) -> TaskResult<()> {
    if input.n % 2 == 0 { Ok(()) } else { fail_without_retry("an odd number") }
}

pub(crate) fn runtime_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    const RULES: &[ScheduleGroup] = &[ScheduleGroup::Rules];
    pipeline.task(accepts_slowly).accepts(slowly);
    pipeline.task(expected_but_never_fires).expect_success_every(2.seconds()).schedule(daily_at(time!("03:00")));
    // Fires at 03:00 only, which no test waits for; run now builds its input, which has a field the
    // decoder does not read back.
    pipeline.task(takes_lopsided).schedule(schedules.when_in(
        RULES,
        daily_at(time!("03:00")).with_input(Wrapped { inner: Lopsided { kept: "a".into(), written_only: "b".into() } }),
    ));
    // Fires at 03:00 only, which no test waits for; its input shows in the console's start form.
    pipeline.task(reads_a_market).schedule(schedules.when_in(
        RULES,
        daily_at(time!("03:00")).label("reads_bse").with_input(MarketDay {
            market: Market::Bse,
            compare_with: None,
            holidays_of: vec![Market::Nse],
        }),
    ));
    pipeline.task(checkpoints_too_much);
    pipeline.task(kills_itself).retries(1).retry_after(1.seconds());
    pipeline.task(exits_with_three).retries(1).retry_after(1.seconds());
    pipeline.task(panics_with_attempts).retries(2).retry_after(1.seconds()).retry_on([
        Failure::Error,
        Failure::Timeout,
        Failure::Crash,
    ]);
    pipeline.task(too_big_with_attempts).retries(2).retry_after(1.seconds()).retry_on([
        Failure::Error,
        Failure::Timeout,
        Failure::Crash,
    ]);
    pipeline.task(bad_input_with_attempts).retries(2).retry_after(1.seconds()).retry_on([
        Failure::Error,
        Failure::Timeout,
        Failure::Crash,
    ]);
    pipeline.task(fails_then_waits_a_minute).retries(1).retry_after(1.minutes());
    pipeline.task(on_an_unserved_queue).queue(NOBODY_SERVES);
    pipeline.task(waits_its_turn_for_file).one_at_a_time_per("lane").if_not_ready_wait(1.seconds());
    pipeline.task(needed_first);
    pipeline.task(needed_second);
    pipeline.task(two_needs).needs(needed_first.done_within(1.minutes())).needs(needed_second.done_within(1.minutes()));
    pipeline.task(rehearses_a_change);
    pipeline.task(changed_after_rehearsal).after(rehearses_a_change.when_changed());
    pipeline.task(rehearsed_need);
    pipeline.task(needs_a_rehearsed_task).needs(rehearsed_need.done_within(1.minutes()));
    // Its input is zero, which `positive` does not accept, so every run it starts is skipped.
    pipeline.task(may_skip).accepts(positive).schedule(
        schedules.when_in(&[ScheduleGroup::Firing], every(10.minutes()).label("zero").with_input(Number { n: 0 })),
    );
    pipeline.task(after_may_skip).after(may_skip);
    pipeline.task(relays);
    pipeline
        .task(takes_turns_slowly)
        .accepts(counts_lane_conditions)
        .one_at_a_time_per("lane")
        .after(relays.map(in_slow_lane));
    pipeline.task(fails_once_per_file).retries(1).retry_after(1.seconds());
    pipeline.task(doubles_its_wait).retries(2).retry_after(1.seconds()..=8.seconds());
    pipeline.task(reports_progress);
    pipeline
        .task(ticks_at_midnight)
        .schedule(schedules.when_in(RULES, daily_at(time!("00:00")).with_input(Text { text: "same".into() })));
    pipeline
        .task(naps_on_the_quick_queue)
        .queue(crate::QUICK)
        .retries(1)
        .retry_after(1.seconds())
        .retry_on([Failure::Error, Failure::Crash]);
    pipeline.task(exits_by_itself);
    pipeline.task(not_ready_for_two_seconds).if_not_ready_wait(2.seconds());
    pipeline.task(exits_not_ready_for_two_seconds).if_not_ready_wait(2.seconds());
    pipeline.task(program_is_missing).retries(1).retry_after(1.seconds());
    pipeline.task(checkpoints_then_marks);
    pipeline.task(checkpoints_marks_then_waits);
    pipeline.task(checkpoints_then_fails).retries(1).retry_after(1.seconds());
    pipeline.task(fails_for_good).retries(2).retry_after(1.seconds()).retry_on([
        Failure::Error,
        Failure::Timeout,
        Failure::Crash,
    ]);
    pipeline.task(records_its_span);
    pipeline.task(ends_as_told);
    pipeline.task(follows_success).after(ends_as_told);
    pipeline.task(returns_a_nul);
    pipeline.task(expected_often).expect_success_every(2.seconds());
    pipeline.task(kept_for_an_hour).keep_runs_for(1.hours());
}
