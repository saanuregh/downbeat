//! Driving backfills: a task run for each of its dates in a range, one date at a time, in order,
//! each date its own chain. A date's chain whose runs all wait for a task nothing left will run is
//! skipped, so it does not hold the backfill until it expires ([`crate::task_waits`]). A date that is
//! not done stops the backfill, unless it continues on failure ([`crate::backfill`]).

use std::collections::HashSet;
use std::sync::Arc;

use crate::rpc::types::{BackfillState, SkippedBecause, StartedBy};
use jiff::civil::Date;
use serde_json::Value;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::reasons;
use crate::registry::Registry;
use crate::store::audit::{self, StoredEvent};
use crate::store::backfills::{self, BackfillRow};
use crate::store::ending::{self, Ending};
use crate::store::history;
use crate::store::runs::{self, NewRun};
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

/// Ends a backfill that has gone through every date: `done` when every one is.
async fn finish_after_last(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
) -> sqlx::Result<()> {
    let (state, reason) = backfills::tally(&mut *connection, backfill.backfill_id).await?.ending();
    finish(connection, registry, backfill, state, &reason).await
}

/// Moves the backfill on when its current date's chain has finished. When the chain is unfinished
/// and its waiting runs are all stuck, it skips them and then moves on.
async fn drive_one(pool: &PgPool, registry: &Arc<Registry>, backfill_id: i64) -> sqlx::Result<()> {
    if let Some(chain) = move_on(pool, registry, backfill_id).await?
        && skip_stuck_waiters(pool, registry, backfill_id, chain).await?
    {
        move_on(pool, registry, backfill_id).await?;
    }
    Ok(())
}

/// Outcome of inspecting a backfill's current chain inside its `FOR UPDATE` transaction.
enum ChainCheck {
    /// No current chain, or the current chain finished and does not stop the backfill.
    Ready,
    /// The current chain still has unfinished runs; wait for it before starting another date.
    Unfinished(Uuid),
    /// The backfill was marked `Failed` or `Done` in this transaction and needs commit + return.
    Finished,
}

/// Checks whether `backfill.current_chain_id` is still running, left its date not done
/// ([`crate::backfill`]) in a backfill that stops there, or completed `Date::MAX`.
async fn check_current_chain(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
) -> sqlx::Result<ChainCheck> {
    let Some(chain) = backfill.current_chain_id else {
        return Ok(ChainCheck::Ready);
    };
    if runs::chain_unfinished(&mut *connection, chain).await? {
        return Ok(ChainCheck::Unfinished(chain));
    }
    // `started_date` stores `date.tomorrow()`, which saturates at `Date::MAX`. When
    // `reached == Date::MAX`, inspect the chain's `for_date` to tell whether `Date::MAX`
    // itself just finished or `Date::MAX - 1` did.
    let (last_date, finished_date_max) = if backfill.reached == Date::MAX {
        match backfills::chain_for_date(connection, chain).await? {
            Some(Date::MAX) | None => (Date::MAX, true),
            Some(date) => (date, false),
        }
    } else {
        (backfill.reached.yesterday().unwrap_or(backfill.reached), false)
    };
    if !backfill.continue_on_failure
        && let Some(left) = backfills::left_not_done(connection, chain).await?
    {
        let reason = reasons::backfill_stopped_at(last_date, &left);
        finish(connection, registry, backfill, BackfillState::Failed, &reason).await?;
        return Ok(ChainCheck::Finished);
    }
    if finished_date_max {
        finish_after_last(connection, registry, backfill).await?;
        return Ok(ChainCheck::Finished);
    }
    Ok(ChainCheck::Ready)
}

/// One step of the backfill; returns the current chain when it is still unfinished.
///
/// When the task has a `dates` rule (product code that may scan up to 3,660 dates), the transaction
/// is released before evaluating [`next_date`] on a blocking thread, then re-acquired and checked
/// optimistically against `(reached, current_chain_id)` and [`check_current_chain`] so no
/// `FOR UPDATE` lock or async worker thread is held across user code, while concurrent retries or
/// manual completions on the current chain still preserve one-date-at-a-time ordering.
async fn move_on(pool: &PgPool, registry: &Arc<Registry>, backfill_id: i64) -> sqlx::Result<Option<Uuid>> {
    let mut transaction = pool.begin().await?;
    let Some(backfill) = backfills::lock_one(&mut transaction, backfill_id).await? else {
        return Ok(None);
    };
    match check_current_chain(&mut transaction, registry, &backfill).await? {
        ChainCheck::Unfinished(chain) => return Ok(Some(chain)),
        ChainCheck::Finished => {
            transaction.commit().await?;
            return Ok(None);
        }
        ChainCheck::Ready => {}
    }

    let has_dates_rule = registry.task(&backfill.task_name).is_some_and(|task| task.spec.dates.is_some());
    if !has_dates_rule || backfill.reached > backfill.to_date {
        let next = next_date(registry, &backfill);
        apply_next_date(&mut transaction, registry, &backfill, next).await?;
        transaction.commit().await?;
        return Ok(None);
    }

    // Release the DB lock before evaluating user `dates` rules on the blocking pool.
    let expected = (backfill.reached, backfill.current_chain_id);
    drop(transaction);
    let (reg, row) = (Arc::clone(registry), backfill);
    let next = match tokio::task::spawn_blocking(move || next_date(&reg, &row)).await {
        Ok(result) => result,
        Err(join) if join.is_cancelled() => return Ok(None),
        Err(join) => Err(join.to_string()),
    };

    let mut transaction = pool.begin().await?;
    let Some(fresh) = backfills::lock_one(&mut transaction, backfill_id).await? else {
        return Ok(None);
    };
    if (fresh.reached, fresh.current_chain_id) != expected {
        return Ok(None);
    }
    match check_current_chain(&mut transaction, registry, &fresh).await? {
        ChainCheck::Unfinished(chain) => return Ok(Some(chain)),
        ChainCheck::Finished => {
            transaction.commit().await?;
            return Ok(None);
        }
        ChainCheck::Ready => {}
    }
    apply_next_date(&mut transaction, registry, &fresh, next).await?;
    transaction.commit().await?;
    Ok(None)
}

/// Applies the result of [`next_date`] inside the caller's locked backfill transaction.
async fn apply_next_date(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
    next: Result<Option<(Date, KeyedInput)>, String>,
) -> sqlx::Result<()> {
    match next {
        Ok(Some((date, work))) => {
            let Some(task) = registry.task(&backfill.task_name) else {
                let error = format!("task {} is not in this build", backfill.task_name);
                let reason = reasons::backfill_failed(&error);
                return finish(connection, registry, backfill, BackfillState::Failed, &reason).await;
            };
            // A person asked for this date, so no occurrence expiry applies; `start_within` does.
            let run = NewRun {
                schedule: backfill.schedule.clone(),
                actor: Some(backfill.created_by.clone()),
                ..NewRun::of_work(task, work, StartedBy::Backfill, Some(backfill.backfill_id), date)
            };
            let chain = runs::create(connection, &run).await?.chain_id();
            backfills::started_date(connection, backfill.backfill_id, chain, date.tomorrow().unwrap_or(date)).await
        }
        Ok(None) => finish_after_last(connection, registry, backfill).await,
        Err(error) => {
            finish(connection, registry, backfill, BackfillState::Failed, &reasons::backfill_failed(&error)).await
        }
    }
}

/// The rule for a chain this backfill made whose unfinished runs all wait for a task
/// ([`task_waits::stuck_in_backfill`]): when nothing left can run what any of them waits for, it
/// ends them all as `need_not_met`.
async fn skip_stuck_waiters(pool: &PgPool, registry: &Registry, backfill_id: i64, chain: Uuid) -> sqlx::Result<bool> {
    let unfinished = backfills::unfinished_in_own_chain(pool, backfill_id, chain).await?;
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
            tasks.into_iter().filter(|task| with_a_run.iter().any(|name| name == task)).map(|task| (task, date)),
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
        let ended = ending::end(pool, registry, &run.task_name, run.run_id, chain, run.fence, ending).await?;
        ended_all &= ended.is_some();
    }
    Ok(ended_all)
}

/// The backfill's next date the task's `dates` rule has, from where it reached, with its run's
/// input; `None` once past the end. An error is a rule or an input that fails.
fn next_date(registry: &Registry, backfill: &BackfillRow) -> Result<Option<(Date, KeyedInput)>, String> {
    let name = &backfill.task_name;
    let Some(task) = registry.task(name) else {
        return Err(format!("task {name} is not in this build"));
    };
    if let Some(reason) = task.off() {
        return Err(reasons::off(name, reason));
    }
    let schedule = match &backfill.schedule {
        Some(schedule) => {
            Some(registry.schedules.get(schedule).ok_or_else(|| format!("schedule {schedule} is not in this build"))?)
        }
        None => None,
    };
    // The backfill's own input, else its schedule's; a schedule's rule is not asked, since a person
    // chose the dates and the task's own dates rule decides which of them run.
    let input = match (&backfill.input, schedule) {
        (Some(input), _) => input.clone(),
        (None, Some(schedule)) => schedule.input.clone(),
        (None, None) => Value::Null,
    };
    let mut date = backfill.reached;
    while date <= backfill.to_date {
        // A date the task's `dates` rule turns off is passed over; dated overrides of its schedules
        // do not apply to the past.
        if task.has_date(date, Some(&input))? {
            return Ok(Some((date, task.spec.keyed(input, false)?)));
        }
        let Ok(next) = date.tomorrow() else {
            break;
        };
        date = next;
    }
    Ok(None)
}
