//! A small product used by the end-to-end tests: tasks that succeed, fail, panic, crash, hang
//! and wait, so every path through the engine can be exercised with real processes.

// A test fixture, not an API: doc comments on its data types would show as field descriptions in
// the console and the RPC, which the tests read.
#![allow(missing_docs)]

use std::time::Duration;

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

pub mod chain_tasks;
pub mod condition_tasks;
pub mod dated_tasks;
mod definition;
pub mod measured;
mod misc_tasks;
pub mod process_tasks;
pub mod program_steps;
pub mod runtime_tasks;
pub mod scheduling_tasks;

pub use definition::{
    AppState, DEFAULT_SETTINGS, DEFINITION_ENV, FINISHED_DIR, OK_AFTER_STOP_STOPPED, SCHEDULES, STATE_BUILDS,
    STATE_BUILDS_DIR, STATE_FAILS, ScheduleGroup, WITHOUT_ON_EVENT, definition, definition_for,
    definition_with_manual_migrations, definition_without_callbacks,
};
pub use misc_tasks::*;

/// The queue of a few tasks with a lane of their own; only tests that ask for it serve it.
pub const QUICK: Queue = Queue::named("quick");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Text {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Number {
    pub n: i64,
}

/// Fails `fail_times` times, counting calls in a file, then succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Flaky {
    pub counter: String,
    pub fail_times: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Seconds {
    pub seconds: u64,
}

/// Work for one account that takes this long.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct AccountWork {
    pub account: String,
    pub seconds: u64,
}

/// Text for a task that runs one at a time per lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct InLane {
    pub lane: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct ExitPlan {
    pub code: i32,
}

#[task]
pub async fn echo(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

#[task]
pub async fn shout(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(Text { text: input.text.to_uppercase() })
}

#[task]
pub async fn both(_run: Run, (quiet, loud): (Text, Text)) -> TaskResult<Text> {
    Ok(Text { text: format!("{} {}", quiet.text, loud.text) })
}

#[task]
pub async fn after_change(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Whether the number is above zero: the condition of `guarded` and `may_skip`.
pub(crate) fn positive(input: &Number) -> bool {
    input.n > 0
}

#[task]
pub async fn guarded(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

#[task]
pub async fn empty(_run: Run, input: Text) -> TaskResult<Text> {
    if input.text.is_empty() {
        return skip("there is nothing to do");
    }
    Ok(input)
}

/// Fails for good when `Run::retries_so_far` is not one less than its count of calls.
#[task]
pub async fn flaky(run: Run, input: Flaky) -> TaskResult<u32> {
    let calls: u32 =
        std::fs::read_to_string(&input.counter).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0) + 1;
    std::fs::write(&input.counter, calls.to_string())?;
    if run.retries_so_far() != calls - 1 {
        return fail_without_retry(format!("call {calls} saw {} retries so far", run.retries_so_far()));
    }
    if calls <= input.fail_times {
        return Err(TaskError::msg(format!("call {calls} fails on purpose")));
    }
    Ok(calls)
}

#[task]
pub async fn panics(_run: Run) -> TaskResult<()> {
    panic!("this task panics on purpose");
}

/// Follows `panics` when it succeeds, which only "mark as succeeded" can make it do.
#[task]
pub async fn after_panics(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Crashes with SIGABRT, leaving no core dump: the kernel keeps a dumping process alive until its
/// dump is written, which on a busy machine took longer than a test waits for the crash.
#[task]
pub async fn aborts(_run: Run) -> TaskResult<()> {
    abort_without_a_dump()
}

/// Crashes as `aborts` does, with a retry and the default `retry_on`.
#[task]
pub async fn aborts_with_a_retry(_run: Run) -> TaskResult<()> {
    abort_without_a_dump()
}

/// Crashes as `aborts` does, with a retry on errors only.
#[task]
pub async fn aborts_retried_on_errors_only(_run: Run) -> TaskResult<()> {
    abort_without_a_dump()
}

/// Starts a helper in the background with a program step, writes its id to the file its input
/// names, then crashes as `aborts` does.
#[task]
pub async fn leaves_a_helper_then_aborts(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(shell(r#"sleep 300 & echo $! > "$PID_FILE""#).env("PID_FILE", input.text)).await?;
    abort_without_a_dump()
}

fn abort_without_a_dump() -> ! {
    // SAFETY: `prctl(PR_SET_DUMPABLE, 0)` changes only this process's own dump flag.
    #[allow(unsafe_code)]
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
    std::process::abort();
}

#[task]
pub async fn sleeps(_run: Run, input: Seconds) -> TaskResult<()> {
    tokio::time::sleep(Duration::from_secs(input.seconds)).await;
    Ok(())
}

/// Saves a checkpoint every second, and continues from the last one. A lost worker is retried.
#[task]
pub async fn counts(run: Run, input: Seconds) -> TaskResult<u64> {
    let mut done: u64 = run.last_checkpoint().unwrap_or(0);
    while done < input.seconds {
        tokio::time::sleep(Duration::from_secs(1)).await;
        done += 1;
        run.checkpoint(&done).await?;
        run.progress(format!("{done} of {}", input.seconds));
    }
    Ok(done)
}

#[task]
pub async fn waits_for_file(_run: Run, input: Text) -> TaskResult<Text> {
    if !std::path::Path::new(&input.text).exists() {
        return not_ready(format!("{} is not there yet", input.text));
    }
    Ok(input)
}

/// Waits for the file its input names, then says it is not ready, so a test controls the moment
/// its run goes back to the queue.
#[task]
pub async fn not_ready_when_told(_run: Run, input: Text) -> TaskResult<()> {
    while !std::path::Path::new(&input.text).exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    not_ready("told to wait")
}

/// One run per account at a time; a lost worker's call is tried again.
#[task]
pub async fn single(_run: Run, input: AccountWork) -> TaskResult<()> {
    tokio::time::sleep(Duration::from_secs(input.seconds)).await;
    Ok(())
}

#[task]
pub async fn per_account(_run: Run, input: AccountWork) -> TaskResult<()> {
    tokio::time::sleep(Duration::from_secs(input.seconds)).await;
    Ok(())
}

/// Returns more than the 64 KiB a value may hold.
#[task]
pub async fn too_big(_run: Run) -> TaskResult<String> {
    Ok("x".repeat(70 * 1024))
}

/// A task that may be asked for a dry run, followed by `after_rehearses`.
#[task]
pub async fn rehearses(_run: Run, _dry_run: DryRun, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// False only for the start that checks a child does not inherit `ignore_conditions`.
fn not_told_to_skip(input: &Text) -> bool {
    input.text != "skip the child"
}

/// Follows `rehearses`, in a dry chain too.
#[task]
pub async fn after_rehearses(_run: Run, _dry_run: DryRun, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Says whether it was asked for a dry run, for `run-once --dry-run`.
#[task]
pub async fn says_if_dry(_run: Run, dry_run: DryRun) -> TaskResult<bool> {
    Ok(dry_run.is_on())
}

#[task]
pub async fn ticker(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
pub async fn report(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Follows `dated`, so a backfill's chain reaches a second task.
#[task]
pub async fn files_dated(_run: Run, day: Date) -> TaskResult<Date> {
    Ok(day)
}

/// Weekdays are the dates `dated` has.
/// Monday to Friday, as a schedule's `.on` rule.
fn monday_to_friday(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

fn weekdays(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

/// A dated task, backfilled by date; its dates and its schedule's days are the weekdays.
#[task]
pub async fn dated(_run: Run, date: ForDate) -> TaskResult<Date> {
    Ok(*date)
}

/// Follows `dated` and takes no input, so a backfill's chain has a linked run that a
/// `done_within` need can name.
#[task]
pub async fn notes_dated(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Needs a success of `notes_dated` in the last minute, and fails without it.
#[task]
pub async fn needs_recent_note(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// `/bin/sh -c script` with the worker's `PATH`. A program's environment starts empty, and some
/// shells, such as NixOS's, then find no other program.
fn shell(script: &str) -> Program {
    Program::new("/bin/sh").args(["-c"]).arg(script).pass_env(["PATH"])
}

/// Writes a line to standard error and exits with the status its plan names.
#[task]
pub async fn exits(run: Run, plan: ExitPlan) -> TaskResult<()> {
    run.run_program(shell("echo 'a line on stderr' >&2; exit \"$PLAN_CODE\"").env("PLAN_CODE", plan.code)).await
}

/// Always fails; its output type is `Text`, for a test that marks a failed run as succeeded.
#[task]
pub async fn fails_with_a_text_output(_run: Run) -> TaskResult<Text> {
    Err(TaskError::msg("told to fail"))
}

#[task]
pub async fn noop(_run: Run, input: Number) -> TaskResult<()> {
    let _ = input;
    Ok(())
}

/// Returns the run's date, as `run.today()` reads it in the definition's zone.
#[task]
pub async fn tells_today(run: Run) -> TaskResult<Date> {
    Ok(run.today())
}

/// Returns the name of the task its run is of.
#[task]
pub async fn tells_its_name(run: Run) -> TaskResult<String> {
    Ok(run.task().to_owned())
}

/// Its child process's id, to see whether runs share a child.
#[task]
pub async fn child_pid(_run: Run, input: Number) -> TaskResult<u32> {
    let _ = input;
    Ok(std::process::id())
}

/// Where a function ran: its process and that process's parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Processes {
    pub process: u32,
    pub parent: u32,
}

/// Its child process's id and that child's parent, to see where the function runs.
#[task]
pub async fn child_and_parent(_run: Run) -> TaskResult<Processes> {
    Ok(Processes { process: std::process::id(), parent: std::os::unix::process::parent_id() })
}

/// Spawns a tokio task that outlives the function and adds a line to the file the input names every
/// 50 ms.
#[task]
pub async fn leaves_a_tokio_task(_run: Run, input: Text) -> TaskResult<()> {
    tokio::spawn(async move {
        loop {
            add_a_line(&input.text);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    Ok(())
}

/// The same with a thread, which the child's runtime cannot see.
#[task]
pub async fn leaves_a_thread(_run: Run, input: Text) -> TaskResult<()> {
    std::thread::spawn(move || {
        loop {
            add_a_line(&input.text);
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    Ok(())
}

fn add_a_line(path: &str) {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "still running");
    }
}

/// Its condition adds a line to the file the input names, then panics. Every kind of failure it
/// can retry is listed, so only the rule that a panic is never retried keeps it from a second try.
#[task]
pub async fn panics_while_prepared(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

fn tested_then_panics(input: &Text) -> bool {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&input.text) {
        let _ = writeln!(file, "tested");
    }
    panic!("this condition panics on purpose");
}

/// Its condition sleeps for three seconds, past the task's one-second timeout, every time.
#[task]
pub async fn hangs_while_prepared(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

fn hangs_when_tested(_input: &Text) -> bool {
    std::thread::sleep(Duration::from_secs(3));
    true
}

/// Its condition sleeps past the task's timeout the first time it is tested for an input (it leaves
/// the file the input names), so the run is prepared twice.
#[task]
pub async fn times_out_while_prepared(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

fn slow_the_first_time(input: &Text) -> bool {
    if !std::path::Path::new(&input.text).exists() {
        let _ = std::fs::write(&input.text, "tested");
        std::thread::sleep(Duration::from_secs(3));
    }
    true
}

/// Its condition takes five seconds, so a test can act while the run is being prepared.
#[task]
pub async fn slow_to_prepare(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

fn after_five_seconds(_input: &Text) -> bool {
    std::thread::sleep(Duration::from_secs(5));
    true
}

/// Waits until it is asked to stop, then leaves the file its input names and returns.
#[task]
pub async fn stops_when_asked(run: Run, input: Text) -> TaskResult<()> {
    run.until_asked_to_stop().await;
    std::fs::write(&input.text, "asked")?;
    Ok(())
}

/// The root of the chains that reach `chorus`: hands its input to both singers.
#[task]
pub async fn hands_on(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// The root of the chains that reach `in_turn`.
#[task]
pub async fn lines_up(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Takes three seconds, after `lines_up`, which hands every run the same text, so its runs are
/// the same work and take turns.
#[task]
pub async fn in_turn(_run: Run, input: Text) -> TaskResult<Text> {
    tokio::time::sleep(Duration::from_secs(3)).await;
    Ok(input)
}

#[task]
pub async fn sings_loud(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(Text { text: input.text.to_uppercase() })
}

#[task]
pub async fn sings_soft(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(Text { text: input.text.to_lowercase() })
}

/// Joins `sings_loud` and `sings_soft`.
#[task]
pub async fn chorus(_run: Run, (loud, soft): (Text, Text)) -> TaskResult<Text> {
    Ok(Text { text: format!("{} {}", loud.text, soft.text) })
}

/// Starts a helper that ignores SIGTERM in the background, writes its process id to the file the
/// input names, then runs past its one-second timeout. Only killing the process group ends the
/// helper.
#[task]
pub async fn times_out_with_a_helper(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(
        shell("(trap '' TERM; exec sleep 300) & echo $! > \"$PID_FILE\"; sleep 300").env("PID_FILE", input.text),
    )
    .await
}

#[task]
pub async fn leaves_a_process_behind(run: Run) -> TaskResult<()> {
    run.run_program(shell("sleep 300 & echo started")).await
}

fn basics(pipeline: &mut Pipeline<AppState>) {
    pipeline.task(echo);
    pipeline.task(shout).after(echo);
    pipeline.task(both).after((echo, shout));
    pipeline.task(after_change).after(echo.when_changed());
    pipeline.task(guarded).accepts(positive);
    pipeline.task(empty);
    pipeline.task(noop);
    pipeline.task(tells_today);
    pipeline.task(tells_its_name);
    pipeline.task(child_pid);
    pipeline.task(child_and_parent);
    pipeline.task(leaves_a_tokio_task);
    pipeline.task(leaves_a_thread);
    pipeline.task(says_if_dry);
    pipeline.task(rehearses);
    pipeline.task(after_rehearses).accepts(not_told_to_skip).after(rehearses);
}

fn failures(pipeline: &mut Pipeline<AppState>) {
    pipeline.task(flaky).retries(2).retry_after(1.seconds());
    pipeline.task(panics);
    pipeline.task(after_panics).after(panics);
    pipeline.task(aborts);
    pipeline.task(aborts_with_a_retry).retries(1).retry_after(1.seconds());
    pipeline.task(aborts_retried_on_errors_only).retries(1).retry_after(1.seconds()).retry_on([Failure::Error]);
    pipeline.task(leaves_a_helper_then_aborts);
    pipeline.task(sleeps).timeout(2.seconds());
    pipeline
        .task(counts)
        .timeout(1.minutes())
        .retries(2)
        .retry_after(1.seconds())
        .retry_on([Failure::Error, Failure::Crash]);
    pipeline.task(waits_for_file).if_not_ready_wait(1.seconds());
    pipeline.task(not_ready_when_told).if_not_ready_wait(1.minutes());
    pipeline
        .task(single)
        .one_at_a_time_per("account")
        .retries(1)
        .retry_after(1.seconds())
        .retry_on([Failure::Error, Failure::Crash]);
    pipeline.task(per_account).one_at_a_time_per("account");
    pipeline.task(exits);
    pipeline.task(fails_with_a_text_output);
    pipeline.task(leaves_a_process_behind);
    pipeline.task(times_out_with_a_helper).timeout(1.seconds());
    pipeline.task(panics_while_prepared).accepts(tested_then_panics).retries(1).retry_after(1.seconds()).retry_on([
        Failure::Error,
        Failure::Crash,
        Failure::Timeout,
    ]);
    pipeline.task(hangs_while_prepared).accepts(hangs_when_tested).timeout(1.seconds());
    pipeline.task(too_big);
    pipeline
        .task(times_out_while_prepared)
        .accepts(slow_the_first_time)
        .timeout(1.seconds())
        .retries(1)
        .retry_after(1.seconds())
        .retry_on([Failure::Timeout]);
    pipeline.task(slow_to_prepare).accepts(after_five_seconds);
    pipeline.task(stops_when_asked);
}

/// The length of a line, for `counts_letters`.
#[allow(clippy::needless_pass_by_value, reason = "a .map function takes what the parents handed over by value")]
fn letters_in(line: Text) -> Number {
    Number { n: i64::try_from(line.text.len()).unwrap_or(0) }
}

fn links(pipeline: &mut Pipeline<AppState>) {
    pipeline.task(starts_line);
    pipeline.task(on_its_own_queue).queue(crate::QUICK).priority(5).after(starts_line);
    pipeline.task(counts_letters).after(starts_line.map(letters_in));
    pipeline
        .task(prepared_once)
        .accepts(counts_conditions)
        .retries(1)
        .retry_after(1.seconds())
        .retry_on([Failure::Error, Failure::Crash]);
    pipeline.task(frequent_flop).timeout(1.minutes()).keep_chains_at_most(20);
    pipeline.task(naps);
    pipeline.task(stops_as_told);
    pipeline.task(reads_the_state);
    pipeline.task(hands_on);
    pipeline.task(lines_up);
    pipeline.task(in_turn).after(lines_up.with_input(Text { text: "in turn".into() }));
    pipeline.task(sings_loud).after(hands_on);
    pipeline.task(sings_soft).after(hands_on);
    pipeline.task(chorus).after((sings_loud, sings_soft));
    pipeline.task(warns);
    pipeline.task(after_warns).after(warns);
    pipeline.task(warns_then_recovers).retries(1).retry_after(1.seconds());
    pipeline.task(warns_then_fails);
    pipeline.task(warns_then_times_out).timeout(1.seconds());
    pipeline.task(warns_with_a_nul);
    pipeline.task(fails_with_a_nul);
}

fn clock(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    // Each run expires after one interval, a second: a test that holds one gives it no expiry by
    // starting it by hand first, so the reaper cannot replace it between two occurrences.
    pipeline
        .task(ticker)
        .timeout(1.minutes())
        .keep_chains_at_most(20)
        .schedule(schedules.when_in(&[ScheduleGroup::Ticker], every(1.seconds())));
    pipeline.task(report).schedule(daily_at([time!("09:00"), time!("17:00")]));
    pipeline.task(files_dated).after(dated);
    pipeline.task(notes_dated).after(dated);
    pipeline.task(needs_recent_note).needs(notes_dated.done_within(60.seconds()));
    pipeline.task(dated).dates(weekdays).schedule(daily_at(time!("06:00")).on(monday_to_friday));
}
