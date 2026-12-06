//! A small product used by the end-to-end tests: jobs that succeed, fail, panic, crash, hang,
//! wait and eat memory, so every path through the engine can be exercised with real processes.

// A test fixture, not an API: doc comments on its data types would show as field descriptions in
// the console and the RPC, which the tests read.
#![allow(missing_docs)]

use std::time::Duration;

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

pub mod chain_jobs;
pub mod condition_jobs;
pub mod dated_jobs;
mod definition;
pub mod measured;
mod misc_jobs;
pub mod process_jobs;
pub mod program_steps;
pub mod runtime_jobs;
pub mod scheduling_jobs;

pub use definition::{
    DEFAULT_SETTINGS, DEFINITION_ENV, FINISHED_DIR, WITHOUT_ON_EVENT, definition, definition_with_manual_migrations,
    definition_without_callbacks,
};
pub use misc_jobs::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Text {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Number {
    pub n: i64,
}

/// Fails `fail_times` times, counting calls in a file, then succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Flaky {
    pub counter: String,
    pub fail_times: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Seconds {
    pub seconds: u64,
}

/// Work for one account that takes this long.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct AccountWork {
    pub account: String,
    pub seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct ExitPlan {
    pub code: i32,
    pub output: String,
}

#[job]
pub async fn echo(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

#[job]
pub async fn shout(_run: Run, input: Text) -> JobResult<Text> {
    Ok(Text { text: input.text.to_uppercase() })
}

#[job]
pub async fn both(_run: Run, (quiet, loud): (Text, Text)) -> JobResult<Text> {
    Ok(Text { text: format!("{} {}", quiet.text, loud.text) })
}

#[job(if_changed)]
pub async fn after_change(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

#[job]
pub async fn needs_echo(_run: Run, input: Text) -> JobResult<()> {
    let _ = input;
    Ok(())
}

/// Whether the number is above zero: the condition of `guarded` and `may_skip`.
pub(crate) fn positive(input: &Number) -> bool {
    input.n > 0
}

#[job]
pub async fn guarded(_run: Run, input: Number) -> JobResult<Number> {
    Ok(input)
}

#[job]
pub async fn empty(_run: Run, input: Text) -> JobResult<Text> {
    if input.text.is_empty() {
        return skip("there is nothing to do");
    }
    Ok(input)
}

/// Says how `empty` ended, which it learns through an `.after_ended` link.
#[job]
pub async fn tells_how_empty_ended(_run: Run, ended: Ended<Text>) -> JobResult<Text> {
    let text = match ended {
        Ended::Succeeded(output) => format!("succeeded with {}", output.text),
        Ended::Skipped(reason) => format!("skipped: {reason}"),
        Ended::Failed(failure) => format!("failed: {}", failure.reason),
        Ended::Cancelled(reason) | Ended::Expired(reason) => format!("ended: {reason}"),
    };
    Ok(Text { text })
}

#[job(attempts = 3, backoff = 1.seconds())]
pub async fn flaky(_run: Run, input: Flaky) -> JobResult<u32> {
    let calls: u32 =
        std::fs::read_to_string(&input.counter).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0) + 1;
    std::fs::write(&input.counter, calls.to_string())?;
    if calls <= input.fail_times {
        return Err(JobError::msg(format!("call {calls} fails on purpose")));
    }
    Ok(calls)
}

#[job]
pub async fn panics(_run: Run) -> JobResult<()> {
    panic!("this job panics on purpose");
}

/// Follows `panics` when it succeeds, which only "mark as succeeded" can make it do.
#[job]
pub async fn after_panics(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Follows `panics` however it ended, and acts only when it failed.
#[job]
pub async fn on_failure(_run: Run, ended: Ended<()>) -> JobResult<Text> {
    let Ended::Failed(failure) = ended else { return skip("panics did not fail") };
    Ok(Text { text: format!("{} failed: {}", failure.job, failure.failed_because) })
}

#[job]
pub async fn aborts(_run: Run) -> JobResult<()> {
    std::process::abort();
}

#[job(timeout = 2.seconds())]
pub async fn sleeps(_run: Run, input: Seconds) -> JobResult<()> {
    tokio::time::sleep(Duration::from_secs(input.seconds)).await;
    Ok(())
}

/// Saves a checkpoint every second, and continues from the last one. A lost worker is retried.
#[job(timeout = 1.minutes(), attempts = 3, backoff = 1.seconds(), retry_on = [Error, Crash])]
pub async fn counts(run: Run, input: Seconds) -> JobResult<u64> {
    let mut done: u64 = run.last_checkpoint().unwrap_or(0);
    while done < input.seconds {
        tokio::time::sleep(Duration::from_secs(1)).await;
        done += 1;
        run.checkpoint_now(&done).await?;
        run.progress(format!("{done} of {}", input.seconds));
    }
    Ok(done)
}

#[job(recheck_every = 1.seconds())]
pub async fn waits_for_file(_run: Run, input: Text) -> JobResult<Text> {
    if !std::path::Path::new(&input.text).exists() {
        return not_ready(format!("{} is not there yet", input.text));
    }
    Ok(input)
}

/// Waits for the file its input names, then says it is not ready, so a test controls the moment
/// its run goes back to the queue.
#[job(recheck_every = 1.minutes())]
pub async fn not_ready_when_told(_run: Run, input: Text) -> JobResult<()> {
    while !std::path::Path::new(&input.text).exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    not_ready("told to wait")
}

#[job(max_memory = 64.mib(), timeout = 30.seconds())]
pub async fn hungry(_run: Run) -> JobResult<()> {
    let mut hoard: Vec<Vec<u8>> = Vec::new();
    for _ in 0..64 {
        hoard.push(vec![1_u8; 16 << 20]);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

#[job(one_at_a_time, attempts = 2, backoff = 1.seconds(), retry_on = [Error, Crash])]
pub async fn single(_run: Run, input: Seconds) -> JobResult<()> {
    tokio::time::sleep(Duration::from_secs(input.seconds)).await;
    Ok(())
}

#[job(one_per = account)]
pub async fn per_account(_run: Run, input: AccountWork) -> JobResult<()> {
    tokio::time::sleep(Duration::from_secs(input.seconds)).await;
    Ok(())
}

/// Starts `echo`, then fails its first attempt; the second attempt's same start returns what the
/// first one started, and the output says how it answered.
#[job(attempts = 2, backoff = 1.seconds())]
pub async fn starts_then_fails(run: Run) -> JobResult<Text> {
    let started = run.start(echo, Text { text: "started once".into() }).await?;
    if run.attempt() == 1 {
        return Err(JobError::msg("the first attempt fails on purpose"));
    }
    Ok(Text { text: format!("{started:?}") })
}

/// Starts `echo` for an hour after its own due time, and returns the started run's id.
#[job]
pub async fn starts_later(run: Run) -> JobResult<Text> {
    let at = run.due_at() + chrono::TimeDelta::hours(1);
    let started = run.start(echo, Text { text: "for later".into() }).not_before(at).await?;
    Ok(Text { text: started.run_id().to_string() })
}

#[job]
pub async fn starter(run: Run, input: Text) -> JobResult<Text> {
    let started = run.start(echo, Text { text: format!("started by {}", input.text) }).await?;
    Ok(Text { text: started.run_id().to_string() })
}

/// Returns more than the 64 KiB a value may hold.
#[job]
pub async fn too_big(_run: Run) -> JobResult<String> {
    Ok("x".repeat(70 * 1024))
}

/// A job that may be asked for a dry run, followed by `after_rehearses`.
#[job(supports_dry_run)]
pub async fn rehearses(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// False only for the start that checks a child does not inherit `ignore_conditions`.
fn not_told_to_skip(input: &Text) -> bool {
    input.text != "skip the child"
}

#[job]
pub async fn after_rehearses(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// Says whether it was asked for a dry run, for `run-once --dry-run`.
#[job(supports_dry_run)]
pub async fn says_if_dry(run: Run) -> JobResult<bool> {
    Ok(run.is_dry_run())
}

#[job(timeout = 1.minutes(), keep_runs_at_most = 20)]
pub async fn ticker(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job]
pub async fn report(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Follows `dated`, so a backfill's chain reaches a second job.
#[job]
pub async fn files_dated(_run: Run, day: NaiveDate) -> JobResult<NaiveDate> {
    Ok(day)
}

/// Weekdays are the dates `dated` has.
fn weekdays(date: NaiveDate, _rules: &scheduling_jobs::DayRules) -> DateIs {
    use chrono::Datelike as _;
    if matches!(date.weekday(), Weekday::Sat | Weekday::Sun) { DateIs::Off("the weekend".into()) } else { DateIs::Open }
}

/// A dated job, backfilled by date; its dates and its schedule's days are the weekdays.
#[job(dates = weekdays)]
pub async fn dated(_run: Run, date: ForDate) -> JobResult<NaiveDate> {
    Ok(*date)
}

/// Follows `dated` and takes no input, so a backfill's chain has a linked run that a
/// `done_within` need can name.
#[job]
pub async fn notes_dated(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Needs a success of `notes_dated` in the last minute, and fails without it.
#[job]
pub async fn needs_recent_note(_run: Run) -> JobResult<()> {
    Ok(())
}

/// `/bin/sh -c script` with the worker's `PATH`. A program's environment starts empty, and some
/// shells, such as NixOS's, then find no other program.
fn shell<Out>(script: &str) -> Program<Out> {
    Program::new("/bin/sh").args(["-c"]).arg(script).pass_env(["PATH"])
}

#[program]
pub fn exits(plan: ExitPlan) -> Program<Text> {
    shell("echo \"$PLAN_OUTPUT\" > \"$JOB_OUTPUT_FILE\"; echo 'a line on stderr' >&2; exit \"$PLAN_CODE\"")
        .env("PLAN_OUTPUT", plan.output)
        .env("PLAN_CODE", plan.code)
}

#[job]
pub async fn noop(_run: Run, input: Number) -> JobResult<()> {
    let _ = input;
    Ok(())
}

/// Returns the run's date, as `run.today()` reads it in the definition's zone.
#[job]
pub async fn tells_today(run: Run) -> JobResult<NaiveDate> {
    Ok(run.today())
}

/// Its child process's id, to see whether runs share a child.
#[job]
pub async fn child_pid(_run: Run, input: Number) -> JobResult<u32> {
    let _ = input;
    Ok(std::process::id())
}

/// Where a function ran: its process and that process's parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JobData)]
pub struct Processes {
    pub process: u32,
    pub parent: u32,
}

/// Its child process's id and that child's parent, to see where the function runs.
#[job]
pub async fn child_and_parent(_run: Run) -> JobResult<Processes> {
    Ok(Processes { process: std::process::id(), parent: std::os::unix::process::parent_id() })
}

/// Spawns a task that outlives the function and adds a line to the file the input names every
/// 50 ms.
#[job]
pub async fn leaves_a_task(_run: Run, input: Text) -> JobResult<()> {
    tokio::spawn(async move {
        loop {
            add_a_line(&input.text);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    Ok(())
}

/// The same with a thread, which the child's runtime cannot see.
#[job]
pub async fn leaves_a_thread(_run: Run, input: Text) -> JobResult<()> {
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
#[job(attempts = 2, backoff = 1.seconds(), retry_on = [Error, Crash, Timeout])]
pub async fn panics_while_prepared(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

fn tested_then_panics(input: &Text) -> bool {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&input.text) {
        let _ = writeln!(file, "tested");
    }
    panic!("this condition panics on purpose");
}

/// Its condition sleeps for three seconds, past the job's one-second timeout, every time.
#[job(timeout = 1.seconds())]
pub async fn hangs_while_prepared(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

fn hangs_when_tested(_input: &Text) -> bool {
    std::thread::sleep(Duration::from_secs(3));
    true
}

/// Its condition sleeps past the job's timeout the first time it is tested for an input (it leaves
/// the file the input names), so the run is prepared twice.
#[job(timeout = 1.seconds(), attempts = 2, backoff = 1.seconds(), retry_on = [Timeout])]
pub async fn times_out_while_prepared(_run: Run, input: Text) -> JobResult<Text> {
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
#[job]
pub async fn slow_to_prepare(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

fn after_five_seconds(_input: &Text) -> bool {
    std::thread::sleep(Duration::from_secs(5));
    true
}

/// Waits until it is asked to stop, then leaves the file its input names and returns.
#[job]
pub async fn stops_when_asked(run: Run, input: Text) -> JobResult<()> {
    run.cancelled().await;
    std::fs::write(&input.text, "asked")?;
    Ok(())
}

/// The root of the chains that reach `chorus`: hands its input to both singers.
#[job]
pub async fn hands_on(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// The root of the chains that reach `in_turn`.
#[job]
pub async fn lines_up(_run: Run, input: Text) -> JobResult<Text> {
    Ok(input)
}

/// Runs one at a time, for three seconds, after `lines_up`.
#[job(one_at_a_time)]
pub async fn in_turn(_run: Run, input: Text) -> JobResult<Text> {
    tokio::time::sleep(Duration::from_secs(3)).await;
    Ok(input)
}

#[job]
pub async fn sings_loud(_run: Run, input: Text) -> JobResult<Text> {
    Ok(Text { text: input.text.to_uppercase() })
}

#[job]
pub async fn sings_soft(_run: Run, input: Text) -> JobResult<Text> {
    Ok(Text { text: input.text.to_lowercase() })
}

/// Joins `sings_loud` and `sings_soft`.
#[job]
pub async fn chorus(_run: Run, (loud, soft): (Text, Text)) -> JobResult<Text> {
    Ok(Text { text: format!("{} {}", loud.text, soft.text) })
}

/// Waits until it is asked to stop, then exits cleanly at once.
#[program]
pub fn finishes_when_asked_to_stop() -> Program<()> {
    shell("trap 'exit 0' TERM; sleep 60 & wait")
}

/// Starts a helper that ignores SIGTERM in the background, writes its process id to the file the
/// input names, then runs past its one-second timeout. Only killing the process group ends the
/// helper.
#[program(timeout = 1.seconds())]
pub fn times_out_with_a_helper(input: Text) -> Program<()> {
    shell("(trap '' TERM; exec sleep 300) & echo $! > \"$PID_FILE\"; sleep 300").env("PID_FILE", input.text)
}

#[program]
pub fn leaves_a_process_behind() -> Program<()> {
    shell("sleep 300 & echo started")
}

fn basics(pipeline: &mut Pipeline) {
    pipeline.job(echo);
    pipeline.job(shout).after(echo);
    pipeline.job(both).after((echo, shout));
    pipeline.job(after_change).after(echo);
    pipeline.job(needs_echo).needs(echo.done_for(|input: &Text| input.clone()));
    pipeline.job(guarded).only_if(positive);
    pipeline.job(empty);
    pipeline.job(tells_how_empty_ended).after_ended(empty);
    pipeline.job(starter);
    pipeline.job(starts_later);
    pipeline.job(starts_then_fails);
    pipeline.job(noop);
    pipeline.job(tells_today);
    pipeline.job(child_pid);
    pipeline.job(child_and_parent);
    pipeline.job(leaves_a_task);
    pipeline.job(leaves_a_thread);
    pipeline.job(says_if_dry);
    pipeline.job(rehearses);
    pipeline.job(after_rehearses).after(rehearses).only_if(not_told_to_skip);
}

fn failures(pipeline: &mut Pipeline) {
    pipeline.job(flaky);
    pipeline.job(panics);
    pipeline.job(on_failure).after_ended(panics);
    pipeline.job(after_panics).after(panics);
    pipeline.job(aborts);
    pipeline.job(sleeps);
    pipeline.job(counts);
    pipeline.job(waits_for_file);
    pipeline.job(not_ready_when_told);
    pipeline.job(hungry);
    pipeline.job(single);
    pipeline.job(per_account);
    pipeline.job(exits);
    pipeline.job(leaves_a_process_behind);
    pipeline.job(times_out_with_a_helper);
    pipeline.job(panics_while_prepared).only_if(tested_then_panics);
    pipeline.job(hangs_while_prepared).only_if(hangs_when_tested);
    pipeline.job(finishes_when_asked_to_stop);
    pipeline.job(too_big);
    pipeline.job(times_out_while_prepared).only_if(slow_the_first_time);
    pipeline.job(slow_to_prepare).only_if(after_five_seconds);
    pipeline.job(stops_when_asked);
}

fn links(pipeline: &mut Pipeline) {
    pipeline.job(starts_line);
    pipeline.job(on_its_own_queue).after(starts_line);
    pipeline
        .job(counts_letters)
        .after(starts_line.map(|line: Text| Number { n: i64::try_from(line.text.len()).unwrap_or(0) }));
    pipeline.job(prepared_once).only_if(counts_conditions);
    pipeline.job(frequent_flop);
    pipeline.job(naps);
    pipeline.job(fails_when_asked_to_stop);
    pipeline.job(needs_the_warehouse);
    pipeline.job(hands_on);
    pipeline.job(lines_up);
    pipeline.job(in_turn).after(lines_up);
    pipeline.job(sings_loud).after(hands_on);
    pipeline.job(sings_soft).after(hands_on);
    pipeline.job(chorus).after((sings_loud, sings_soft));
    pipeline.job(warns);
    pipeline.job(after_warns).after(warns);
    pipeline.job(warns_then_recovers);
    pipeline.job(warns_then_fails);
    pipeline.job(warns_then_times_out);
    pipeline.job(warns_with_a_nul);
    pipeline.job(fails_with_a_nul);
    pipeline.job(before_production_only);
    pipeline.job(only_in_production).after(before_production_only);
}

fn clock(pipeline: &mut Pipeline) {
    // An hour's expiry, not the default one interval: a held run would otherwise expire just as
    // the next occurrence falls due, and a reaper sweep before that firing replaces it.
    pipeline.job(ticker).schedule(every(1.seconds()).expire_after(1.hours()).in_environments(["schedules"]));
    pipeline.job(report).schedule(daily_at(["09:00", "17:00"]));
    pipeline.job(files_dated).after(dated);
    pipeline.job(notes_dated).after(dated.map(|_: NaiveDate| ()));
    pipeline.job(needs_recent_note).needs(notes_dated.done_within(60.seconds()).or_fail());
    pipeline.job(dated).schedule(daily_at(["06:00"]).on_weekdays([
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
    ]));
}
