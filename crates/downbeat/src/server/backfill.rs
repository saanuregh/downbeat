//! Driving backfills: a task run for each of its dates in a range, one date at a time, in order. On
//! each date the tasks chosen to run first ([`crate::backfill::choices`]) go before it, one after
//! another, where they have not succeeded for the date. Each task it starts begins a chain of its own.
//! While a person retries a run of an earlier date, the backfill waits for it. A chain whose runs all
//! wait for a task nothing left will run is skipped, so it does not hold the backfill until it expires
//! ([`crate::task_waits`]). A date that is not done stops the backfill,
//! unless it continues on failure ([`crate::backfill`]).

use std::collections::HashSet;
use std::sync::Arc;

use crate::rpc::types::{BackfillState, SkippedBecause, StartedBy};
use jiff::civil::Date;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::backfill::asked::Asked;
use crate::backfill::choices::first_input;
use crate::backfill::input_of;
use crate::chain_plan::NotAnswered;
use crate::reasons;
use crate::registry::Registry;
use crate::store::audit::{self, StoredEvent};
use crate::store::backfills::{self, BackfillRow};
use crate::store::ending::{self, Ending};
use crate::store::runs::{self, NewRun};
use crate::store::{backfill_results, history};
use crate::task::KeyedInput;
use crate::task_waits::{self, BackfillWaiter};
use crate::worker::StoreHistory;

/// Moves every ready running backfill one step, each in its own transaction so one backfill's date
/// rule never holds locks for the others. Active backfills whose current chain is still executing
/// non-waiting runs are filtered out in Postgres. Stops between backfills on shutdown.
pub(crate) async fn drive(pool: &PgPool, registry: &Arc<Registry>, stop: &CancellationToken) -> sqlx::Result<()> {
    let tasks: Vec<&str> = registry.tasks.keys().copied().collect();
    let schedules: Vec<&str> = registry.schedules.keys().map(String::as_str).collect();
    let reason = reasons::backfill_not_in_any_build(backfills::UNKNOWN_GIVEN_UP_AFTER);
    if let Err(error) = fail_unknown_and_stalled(pool, registry, &tasks, &schedules, &reason).await {
        tracing::warn!(%error, "looking for backfills no build can drive failed; trying again at the next poll");
    }
    let ids = backfills::running_ready(pool, &tasks, &schedules).await?;
    for id in ids {
        if stop.is_cancelled() {
            break;
        }
        if let Err(error) = drive_one(pool, registry, id).await {
            tracing::warn!(backfill_id = id, %error, "a backfill could not move on; trying again at the next poll");
        }
    }
    Ok(())
}

/// Fails the running backfills no running build can drive, and tells of each.
async fn fail_unknown_and_stalled(
    pool: &PgPool,
    registry: &Registry,
    tasks: &[&str],
    schedules: &[&str],
    reason: &str,
) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    for backfill in backfills::fail_unknown_and_stalled(&mut *transaction, tasks, schedules, reason).await? {
        tell_ended(&mut transaction, registry, &backfill, BackfillState::Failed, reason).await?;
    }
    transaction.commit().await
}

/// Ends the backfill in this state, saying why, and tells the product (`Event::BackfillEnded`).
async fn finish(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
    state: BackfillState,
    reason: &str,
) -> sqlx::Result<()> {
    backfills::finish(connection, backfill.backfill_id, state, reason).await?;
    tell_ended(connection, registry, backfill, state, reason).await
}

async fn tell_ended(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
    state: BackfillState,
    reason: &str,
) -> sqlx::Result<()> {
    let event = StoredEvent::BackfillEnded {
        backfill_id: backfill.backfill_id,
        task: backfill.task_name.clone(),
        from: backfill.from_date,
        to: backfill.to_date,
        state,
        reason: reason.to_owned(),
    };
    audit::event(connection, &event, Some(&backfill.task_name), None, None, registry.on_event.is_some()).await
}

/// Ends a backfill that has gone through every date: `done` when every one is. A retry that began since
/// its runs were looked at leaves a date's outcome unknown, so then it waits for the next poll.
async fn finish_after_last(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
) -> sqlx::Result<()> {
    let tally = backfill_results::tally(&mut *connection, backfill.backfill_id, true).await?;
    if tally.unfinished > 0 {
        return Ok(());
    }
    let (state, reason) = tally.ending();
    finish(connection, registry, backfill, state, &reason).await
}

/// Moves the backfill on when none of its runs is unfinished. When some are and they are all stuck
/// waiting, it skips them and then moves on.
async fn drive_one(pool: &PgPool, registry: &Arc<Registry>, backfill_id: i64) -> sqlx::Result<()> {
    if move_on(pool, registry, backfill_id).await? == Moved::HasUnfinishedRuns
        && skip_stuck_waiters(pool, registry, backfill_id).await?
    {
        move_on(pool, registry, backfill_id).await?;
    }
    Ok(())
}

/// What one step of a backfill found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moved {
    /// It has runs to wait for, unless they are stuck.
    HasUnfinishedRuns,
    /// It moved on or ended, or another server or a later poll sees to it.
    OnOrLater,
}

/// Outcome of inspecting a backfill's runs inside its `FOR UPDATE` transaction.
enum ChainCheck {
    /// No current chain, or the current chain finished and does not stop the backfill: the task it began
    /// with and its date.
    Ready(Option<(String, Date)>),
    /// It still has unfinished runs; wait for them before starting another date.
    Unfinished,
    /// The backfill was marked `Failed` or `Done` in this transaction and needs commit + return.
    Finished,
}

/// Checks whether a run of the backfill is unfinished, or its current chain left its date not done
/// ([`crate::backfill`]) in a backfill that stops there. A run of an earlier date that a person retried
/// counts too, because dates run one at a time and the backfill's end counts how each came out.
async fn check_current_chain(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
) -> sqlx::Result<ChainCheck> {
    if backfills::has_unfinished_run(&mut *connection, backfill.backfill_id).await? {
        return Ok(ChainCheck::Unfinished);
    }
    let Some(chain) = backfill.current_chain_id else {
        return Ok(ChainCheck::Ready(None));
    };
    let begun = backfills::chain_begun(connection, chain).await?;
    if !backfill.continue_on_failure
        && let Some((_, date)) = begun
        && let Some(left) = backfill_results::left_not_done(connection, chain).await?
    {
        let reason = reasons::backfill_stopped_at(date, &left);
        finish(connection, registry, backfill, BackfillState::Failed, &reason).await?;
        return Ok(ChainCheck::Finished);
    }
    Ok(ChainCheck::Ready(begun))
}

/// One step of the backfill.
///
/// When one of its tasks has a `dates` rule (product code that may scan up to 3,660 dates), or it runs
/// only what is missing, the transaction is released before evaluating [`next_step`] on a blocking
/// thread, then re-acquired and checked optimistically against `(reached, current_chain_id)` and
/// [`check_current_chain`] so no `FOR UPDATE` lock or async worker thread is held across user code,
/// while concurrent retries or manual completions on the current chain still preserve
/// one-date-at-a-time ordering.
async fn move_on(pool: &PgPool, registry: &Arc<Registry>, backfill_id: i64) -> sqlx::Result<Moved> {
    let mut transaction = pool.begin().await?;
    let Some(backfill) = backfills::lock_one(&mut transaction, backfill_id).await? else {
        return Ok(Moved::OnOrLater);
    };
    let begun = match check_current_chain(&mut transaction, registry, &backfill).await? {
        ChainCheck::Unfinished => return Ok(Moved::HasUnfinishedRuns),
        ChainCheck::Finished => {
            transaction.commit().await?;
            return Ok(Moved::OnOrLater);
        }
        ChainCheck::Ready(begun) => begun,
    };

    let has_dates_rule = std::iter::once(&backfill.task_name)
        .chain(&backfill.choices.run_first)
        .any(|name| registry.task(name).is_some_and(|task| task.spec.dates.is_some()));
    if !has_dates_rule && !backfill.only_missing {
        let next = next_step(registry, &backfill, begun.as_ref());
        apply_next_step(&mut transaction, registry, &backfill, next).await?;
        transaction.commit().await?;
        return Ok(Moved::OnOrLater);
    }

    // Release the DB lock before evaluating user `dates` rules on the blocking pool.
    let expected = (backfill.reached, backfill.current_chain_id);
    drop(transaction);
    // `reached` moves on to the first date something is missing on, or past the last date.
    let mut row = backfill;
    if row.only_missing && begun.as_ref().is_none_or(|(task, _)| !row.choices.run_first.contains(task)) {
        match first_missing(pool, registry, &row).await {
            Ok(Some(date)) => row.reached = date,
            Ok(None) => return apply_unless_moved(pool, registry, backfill_id, expected, Ok(None)).await,
            Err(NotAnswered::Rule(error)) => {
                return apply_unless_moved(pool, registry, backfill_id, expected, Err(error)).await;
            }
            Err(NotAnswered::Database(error)) => return Err(error),
            Err(NotAnswered::Stopping) => return Ok(Moved::OnOrLater),
        }
    }
    let reg = Arc::clone(registry);
    let next = match tokio::task::spawn_blocking(move || next_step(&reg, &row, begun.as_ref())).await {
        Ok(result) => result,
        Err(join) if join.is_cancelled() => return Ok(Moved::OnOrLater),
        Err(join) => Err(join.to_string()),
    };

    apply_unless_moved(pool, registry, backfill_id, expected, next).await
}

/// The first date from where the backfill reached on which something it would run is missing.
async fn first_missing(
    pool: &PgPool,
    registry: &Arc<Registry>,
    backfill: &BackfillRow,
) -> Result<Option<Date>, NotAnswered> {
    let input = input_of(registry, backfill.input.as_ref(), backfill.schedule.as_deref()).map_err(NotAnswered::Rule)?;
    let asked = Asked::new(Arc::clone(registry), backfill.task_name.clone(), input, backfill.choices.clone());
    asked.first_missing(pool, backfill.reached, backfill.to_date).await
}

/// Applies `next`, worked out while the backfill was not locked, unless it has moved from `expected`
/// since.
async fn apply_unless_moved(
    pool: &PgPool,
    registry: &Registry,
    backfill_id: i64,
    expected: (Date, Option<Uuid>),
    next: Result<Option<NextStep>, String>,
) -> sqlx::Result<Moved> {
    let mut transaction = pool.begin().await?;
    let Some(fresh) = backfills::lock_one(&mut transaction, backfill_id).await? else {
        return Ok(Moved::OnOrLater);
    };
    if (fresh.reached, fresh.current_chain_id) != expected {
        return Ok(Moved::OnOrLater);
    }
    match check_current_chain(&mut transaction, registry, &fresh).await? {
        ChainCheck::Unfinished => return Ok(Moved::HasUnfinishedRuns),
        ChainCheck::Finished => {
            transaction.commit().await?;
            return Ok(Moved::OnOrLater);
        }
        ChainCheck::Ready(_) => {}
    }
    apply_next_step(&mut transaction, registry, &fresh, next).await?;
    transaction.commit().await?;
    Ok(Moved::OnOrLater)
}

/// Applies the result of [`next_step`] inside the caller's locked backfill transaction.
async fn apply_next_step(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
    next: Result<Option<NextStep>, String>,
) -> sqlx::Result<()> {
    let NextStep { date, first, last } = match next {
        Ok(Some(step)) => step,
        Ok(None) => return finish_after_last(connection, registry, backfill).await,
        Err(error) => {
            let reason = reasons::backfill_failed(&error);
            return finish(connection, registry, backfill, BackfillState::Failed, &reason).await;
        }
    };
    let names: Vec<&str> = first.iter().map(|(task, _)| *task).collect();
    let stands =
        if names.is_empty() { Vec::new() } else { history::stands_on_dates(&mut *connection, &names, &[date]).await? };
    let done = |task: &str| stands.iter().any(|(name, _, done)| *done && name == task);
    let (name, work) = first.into_iter().find(|(task, _)| !done(task)).unwrap_or(last);
    let task = &registry.tasks[name];
    // A person asked for this date, so no occurrence expiry applies; `start_within` does.
    let run = NewRun {
        schedule: backfill.schedule.clone().filter(|_| name == backfill.task_name),
        actor: Some(backfill.created_by.clone()),
        ignore_conditions: backfill.choices.ignores_conditions_of(name),
        ..NewRun::of_work(task, work, StartedBy::Backfill, Some(backfill.backfill_id), date)
    };
    let chain = runs::create(connection, &run).await?.chain_id();
    backfills::started_date(connection, backfill.backfill_id, chain, date.tomorrow().unwrap_or(date)).await
}

/// The rule for a backfill whose unfinished runs all wait for a task ([`task_waits::stuck_in_backfill`]):
/// when nothing left can run what any of them waits for, it ends them all as `need_not_met`. They are
/// judged together, whatever their chains, because one may wait for another.
async fn skip_stuck_waiters(pool: &PgPool, registry: &Registry, backfill_id: i64) -> sqlx::Result<bool> {
    let unfinished = backfills::unfinished_runs(pool, backfill_id).await?;
    if unfinished.is_empty() || !unfinished.iter().all(|run| run.waits_for_a_task) {
        return Ok(false);
    }
    let waiters: Vec<BackfillWaiter<'_>> =
        unfinished.iter().map(|run| BackfillWaiter { task: &run.task_name, date: run.for_date }).collect();
    let waiting_ids: Vec<Uuid> = unfinished.iter().map(|run| run.run_id).collect();
    let mut still_to_run: HashSet<(&str, Date)> = HashSet::new();
    for (date, tasks) in task_waits::awaited_by(registry, &waiters) {
        let with_a_run = history::unfinished_on_date(pool, &tasks, date, &waiting_ids).await?;
        still_to_run.extend(
            tasks.into_iter().filter(|task| with_a_run.iter().any(|(name, _)| name == task)).map(|task| (task, date)),
        );
    }
    let Some(stuck) = task_waits::stuck_in_backfill(registry, &waiters, &still_to_run, &StoreHistory(pool)).await?
    else {
        return Ok(false);
    };
    let mut ended_all = true;
    for (run, awaited) in unfinished.iter().zip(stuck) {
        let reason = reasons::skipped_wait_in_backfill(awaited, run.for_date);
        let ending = Ending::skipped(SkippedBecause::NeedNotMet, reason);
        let ended = ending::end(pool, registry, &run.task_name, run.run_id, run.chain_id, run.fence, ending).await?;
        ended_all &= ended.is_some();
    }
    Ok(ended_all)
}

/// What a backfill starts next, for one date: the first of `first` that has not succeeded for it, else
/// `last`, the backfill's own task.
struct NextStep {
    date: Date,
    first: Vec<(&'static str, KeyedInput)>,
    last: (&'static str, KeyedInput),
}

/// What follows the chain that `begun` says the task and date of: the same date's next task, or after
/// the backfill's own, the next date its `dates` rule has, from where the backfill reached; `None` once
/// past the end. A task that runs first is passed over on a date its own rule turns off. An error is a
/// rule or an input that fails, or a task this build does not have.
fn next_step(
    registry: &Registry,
    backfill: &BackfillRow,
    begun: Option<&(String, Date)>,
) -> Result<Option<NextStep>, String> {
    let known = |name: &str| {
        let task = registry.task(name).ok_or_else(|| format!("task {name} is not in this build"))?;
        task.off().map_or(Ok(task), |reason| Err(reasons::off(name, reason)))
    };
    let task = known(&backfill.task_name)?;
    // A schedule's rule is not asked, since a person chose the dates and the task's own dates rule
    // decides which of them run.
    let input = input_of(registry, backfill.input.as_ref(), backfill.schedule.as_deref())?;
    let run_first = &backfill.choices.run_first;
    let begun_at = |(name, date): &(String, Date)| Some((run_first.iter().position(|first| first == name)?, *date));
    let (date, left) = if let Some((nth, date)) = begun.and_then(begun_at) {
        (date, &run_first[nth + 1..])
    } else {
        // `reached` stays at `Date::MAX` once that date has started.
        if begun.is_some_and(|(_, date)| *date == Date::MAX) {
            return Ok(None);
        }
        // A date the task's `dates` rule turns off is passed over; dated overrides of its schedules do
        // not apply to the past.
        let next = task.dates_in(backfill.reached, backfill.to_date, Some(&input)).next().transpose()?;
        let Some(next) = next else { return Ok(None) };
        (next, &run_first[..])
    };
    let mut first = Vec::new();
    for name in left {
        let task = known(name)?;
        let input = first_input(registry, task);
        if task.has_date(date, Some(&input))? {
            first.push((task.spec.name, task.spec.keyed(input, false)?));
        }
    }
    Ok(Some(NextStep { date, first, last: (task.spec.name, task.spec.keyed(input, false)?) }))
}
