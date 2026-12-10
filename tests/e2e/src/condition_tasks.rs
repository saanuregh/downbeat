//! Tasks for tests of conditions, needs and program tasks.

use downbeat::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{AppState, FINISHED_DIR, Number, ScheduleGroup, Text, shell};

/// A value with a key that decides its turn, and a flag that is left out of its comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Keyed {
    pub key: String,
    pub value: String,
    #[task_data(not_compared)]
    pub fail: bool,
}

/// Whether its task accepts a run; left out of the comparison, so `.when_changed()` ignores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct OrderCase {
    pub tag: String,
    #[task_data(not_compared)]
    pub passes: bool,
}

/// Fails while a `fail-done-recently` file is in the app's finished directory; needed by
/// `done_within`.
#[task]
pub async fn done_recently(_run: Run) -> TaskResult<()> {
    if let Some(dir) = std::env::var_os(FINISHED_DIR)
        && std::path::Path::new(&dir).join("fail-done-recently").exists()
    {
        return Err(TaskError::msg("told to fail"));
    }
    Ok(())
}

/// Needs a success of `done_recently` in the last four seconds, and is skipped without it.
#[task]
pub async fn needs_recent_success(_run: Run, input: Number) -> TaskResult<Number> {
    Ok(input)
}

/// Its `accepts` test appends a line to `<input>.accepts` and is true; its need, a success of
/// `done_recently` within four seconds, is not met in a fresh database.
#[task]
pub async fn counts_its_tests(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

fn count_in(input: &Text, what: &str) {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{}.{what}", input.text)) {
        let _ = writeln!(file, "called");
    }
}

fn counted_accepts(input: &Text) -> bool {
    count_in(input, "accepts");
    true
}

/// Hands its input to `checked_in_order`.
#[task]
pub async fn order_parent(_run: Run, input: OrderCase) -> TaskResult<OrderCase> {
    Ok(input)
}

fn passes(input: &OrderCase) -> bool {
    input.passes
}

/// `accepts` by `passes`, a need of `done_recently` within ten seconds, and after
/// `order_parent.when_changed()`.
#[task]
pub async fn checked_in_order(_run: Run, input: OrderCase) -> TaskResult<OrderCase> {
    Ok(input)
}

/// Hands its input to `changed_per_key`.
#[task]
pub async fn keyed_parent(_run: Run, input: Keyed) -> TaskResult<Keyed> {
    Ok(input)
}

/// One run per key at a time, after `keyed_parent.when_changed()`; fails when told to.
#[task]
pub async fn changed_per_key(_run: Run, input: Keyed) -> TaskResult<Keyed> {
    if input.fail {
        return Err(TaskError::msg("told to fail"));
    }
    Ok(input)
}

/// A reading of a source; when it was read is left out of its comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
pub struct Reading {
    pub value: String,
    #[task_data(not_compared)]
    pub read_at: String,
}

/// Starts `rebuilds_when_changed` through a link with `.when_changed()`.
#[task]
pub async fn reads_source(_run: Run, input: Reading) -> TaskResult<Reading> {
    Ok(input)
}

/// Starts `rebuilds_when_changed` through a link without `.when_changed()`.
#[task]
pub async fn reads_other_source(_run: Run, input: Reading) -> TaskResult<Reading> {
    Ok(input)
}

/// Takes the fixed text `rebuild` from either link: after `reads_source` only when its reading
/// changed, after `reads_other_source` always.
#[task]
pub async fn rebuilds_when_changed(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Writes what its program received into the directory its input names: `env` (every exported
/// variable), `stdin`, and one file per variable it checks.
#[program]
pub fn shows_what_it_gets(input: Text) -> Program {
    shell(
        r#"export -p > "$DIR/env"
IFS= read -r line || true
printf '%s' "$line" > "$DIR/stdin"
printf '%s' "$E2E_PASSED" > "$DIR/E2E_PASSED"
printf '%s' "$TASK_RUN_ID" > "$DIR/TASK_RUN_ID"
printf '%s' "$TASK_ATTEMPT" > "$DIR/TASK_ATTEMPT"
printf '%s' "$TASK_DRY_RUN" > "$DIR/TASK_DRY_RUN""#,
    )
    .pass_env(["E2E_PASSED", "E2E_NOT_SET"])
    .env("DIR", input.text)
}

/// Takes its input as one argument.
#[program]
pub fn takes_a_value(input: Text) -> Program {
    shell("exit 0").args(["sh"]).arg(input.text)
}

/// Takes its input as one argument, which may be an option.
#[program]
pub fn takes_an_option(input: Text) -> Program {
    shell("exit 0").args(["sh"]).arg(input.text).values_may_be_options()
}

/// Fails with the value of `E2E_SECRET`, which it passes as a secret, on standard error.
#[program]
pub fn fails_with_a_secret() -> Program {
    shell("echo \"the password is $E2E_SECRET\" >&2; exit 4").pass_secret_env(["E2E_SECRET"])
}

/// Scheduled with `.unless_already_done()`. Waits while a `hold-tries` file is in the app's finished
/// directory, then fails while a `fail-tries` file is there.
#[task]
pub async fn tries_unless_already_done(_run: Run, _dry_run: DryRun, input: Text) -> TaskResult<Text> {
    if let Some(dir) = std::env::var_os(FINISHED_DIR).map(std::path::PathBuf::from) {
        while dir.join("hold-tries").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        if dir.join("fail-tries").exists() {
            return Err(TaskError::msg("told to fail"));
        }
    }
    Ok(input)
}

/// Follows `tries_unless_already_done`, so it runs once for each success of it.
#[task]
pub async fn after_tries_unless_already_done(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Hands the text `same` to `linked_unless_already_done`.
#[task]
pub async fn hands_over_same(_run: Run) -> TaskResult<Text> {
    Ok(Text { text: "same".into() })
}

/// Linked after `hands_over_same`, and also scheduled with `.unless_already_done()` and the same input.
#[task]
pub async fn linked_unless_already_done(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// A dated task scheduled with `.unless_already_done()`.
#[task]
pub async fn dated_tries_unless_already_done(_run: Run, date: ForDate) -> TaskResult<()> {
    let _ = date;
    Ok(())
}

pub(crate) fn condition_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup) {
    const RULES: &[ScheduleGroup] = &[ScheduleGroup::Rules];
    pipeline.task(done_recently);
    pipeline.task(needs_recent_success).needs(done_recently.done_within(4.seconds()));
    pipeline.task(counts_its_tests).accepts(counted_accepts).needs(done_recently.done_within(4.seconds()));
    pipeline.task(order_parent);
    pipeline
        .task(checked_in_order)
        .accepts(passes)
        .after(order_parent.when_changed())
        .needs(done_recently.done_within(10.seconds()));
    pipeline.task(keyed_parent);
    pipeline.task(changed_per_key).one_at_a_time_per("key").after(keyed_parent.when_changed());
    pipeline.task(reads_source);
    pipeline.task(reads_other_source);
    pipeline
        .task(rebuilds_when_changed)
        .after(reads_source.with_input(Text { text: "rebuild".into() }).when_changed())
        .or_after(reads_other_source.with_input(Text { text: "rebuild".into() }));
    pipeline.task(shows_what_it_gets);
    pipeline.task(takes_a_value);
    pipeline.task(takes_an_option);
    pipeline.task(fails_with_a_secret);
    // Daily at midnight, so they fire only when a test moves their state back.
    pipeline.task(tries_unless_already_done).schedule(
        schedules
            .when_in(RULES, daily_at(time!("00:00")).with_input(Text { text: "same".into() }).unless_already_done()),
    );
    pipeline
        .task(dated_tries_unless_already_done)
        .schedule(schedules.when_in(RULES, daily_at(time!("00:00")).unless_already_done()));
    pipeline.task(after_tries_unless_already_done).after(tries_unless_already_done);
    pipeline.task(hands_over_same);
    pipeline.task(linked_unless_already_done).after(hands_over_same).schedule(
        schedules
            .when_in(RULES, daily_at(time!("00:00")).with_input(Text { text: "same".into() }).unless_already_done()),
    );
}
