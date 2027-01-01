//! Tasks for tests of conditions, needs and programs.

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
        return fail("told to fail");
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
        return fail("told to fail");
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
#[task]
pub async fn shows_what_it_gets(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(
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
        .stdin(serde_json::to_value(&input)?)
        .env("DIR", input.text),
    )
    .await
}

/// Takes its input as one argument, which may be an option.
#[task]
pub async fn takes_an_option(run: Run, input: Text) -> TaskResult<()> {
    run.run_program(shell("exit 0").args(["sh"]).arg(input.text).values_may_be_options()).await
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
            return fail("told to fail");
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

/// Awaited by `waits_for_awaited`, for the same date.
#[task]
pub async fn awaited_by_a_waiter(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Waits for `awaited_by_a_waiter` to succeed for its date before it is called.
#[task]
pub async fn waits_for_awaited(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Waits for `waits_for_awaited`, a task that waits itself.
#[task]
pub async fn waits_for_a_waiter(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Awaited by `waits_for_two`, beside `awaited_by_a_waiter`.
#[task]
pub async fn also_awaited(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Waits for both `awaited_by_a_waiter` and `also_awaited`; each input is a run of its own.
#[task]
pub async fn waits_for_two(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

/// Awaited by `waits_for_a_parent`; its success starts `follows_an_awaited_parent`.
#[task]
pub async fn awaited_parent(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Follows `awaited_parent`.
#[task]
pub async fn follows_an_awaited_parent(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Waits for `awaited_parent`, a task with a child.
#[task]
pub async fn waits_for_a_parent(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Starts two runs in its chain that wait for `awaited_by_a_waiter`.
#[task]
pub async fn starts_two_waiters(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Follows `starts_two_waiters`, and waits for `awaited_by_a_waiter`.
#[task]
pub async fn first_chained_waiter(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Follows `starts_two_waiters`, and waits for `awaited_by_a_waiter`.
#[task]
pub async fn second_chained_waiter(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Hands over its own run id, so each success hands over something new for the same input.
#[task]
pub async fn hands_over_its_id(run: Run) -> TaskResult<Text> {
    Ok(Text { text: run.id().to_string() })
}

/// Awaited by `applies_the_newest`.
#[task]
pub async fn awaited_by_the_newest(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Follows `hands_over_its_id` through `.when_changed()`, and waits for `awaited_by_the_newest`:
/// only the newest hand-over runs.
#[task]
pub async fn applies_the_newest(_run: Run, input: Text) -> TaskResult<Text> {
    Ok(input)
}

pub(crate) fn condition_rules_tasks(pipeline: &mut Pipeline<AppState>, schedules: ScheduleGroup, custom_access: bool) {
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
    let awaited = pipeline.task(awaited_by_a_waiter);
    if custom_access {
        let _ = awaited.access_area(crate::DOWNSTREAM_AREA);
    }
    let waiter = pipeline.task(waits_for_awaited).waits_for(awaited_by_a_waiter.done_on_same_date());
    if custom_access {
        let _ = waiter.access_area(crate::UPSTREAM_AREA);
    }
    pipeline.task(waits_for_a_waiter).waits_for(waits_for_awaited.done_on_same_date());
    pipeline.task(also_awaited);
    pipeline
        .task(waits_for_two)
        .waits_for(awaited_by_a_waiter.done_on_same_date())
        .waits_for(also_awaited.done_on_same_date());
    pipeline.task(awaited_parent);
    pipeline.task(follows_an_awaited_parent).after(awaited_parent);
    pipeline.task(waits_for_a_parent).waits_for(awaited_parent.done_on_same_date());
    let two = pipeline.task(starts_two_waiters);
    if custom_access {
        let _ = two.access_area(crate::UPSTREAM_AREA);
    }
    let first_waiter = pipeline
        .task(first_chained_waiter)
        .after(starts_two_waiters)
        .waits_for(awaited_by_a_waiter.done_on_same_date());
    if custom_access {
        let _ = first_waiter.access_area(crate::DOWNSTREAM_AREA);
    }
    pipeline.task(second_chained_waiter).after(starts_two_waiters).waits_for(awaited_by_a_waiter.done_on_same_date());
    pipeline.task(hands_over_its_id);
    pipeline.task(awaited_by_the_newest);
    pipeline
        .task(applies_the_newest)
        .after(hands_over_its_id.when_changed())
        .waits_for(awaited_by_the_newest.done_on_same_date());
    pipeline.task(takes_an_option);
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
