//! Firing schedules: once a second, lock the schedules that are due, create the run for the most
//! recent occurrence that runs, and move each schedule's watermark. Any number of servers may do
//! this at once; a row lock on each schedule's state keeps them from firing it twice.

use std::collections::HashSet;
use std::time::Duration;

use crate::rpc::types::StartedBy;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use sqlx::{Acquire, PgConnection, PgPool};

use crate::events::Event;
use crate::registry::Registry;
use crate::schedule::plan::{self, ScheduleOverride};
use crate::schedule::{CompiledSchedule, Occurrence};
use crate::starting::turn_key;
use crate::store::overrides;
use crate::store::runs::{self, Created, NewRun, Place};
use crate::store::schedules::NoRunBecause;
use crate::store::{audit, history, pauses, schedules};
use crate::task::KeyedInput;

/// A schedule whose run could not be created is tried again this much later.
const RETRY_FAILED_AFTER: Duration = Duration::from_secs(60);

/// Records that this server has the definition's schedules ([`schedules::register`]).
pub(crate) async fn register(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    if registry.schedules.is_empty() {
        return Ok(());
    }
    let (names, hashes): (Vec<&str>, Vec<String>) =
        registry.schedules.values().map(|schedule| (schedule.name.as_str(), plan::times_hash(schedule))).unzip();
    schedules::register(pool, &names, &hashes).await
}

/// How many due schedules one transaction locks and fires.
const BATCH: i64 = 50;

/// Fires every schedule due when the pass began once, a batch at a time, until a batch comes back
/// short. A schedule that falls due again during the pass, as one every second does when the pass
/// takes longer, waits for the next pass, so a pass always ends.
pub(crate) async fn fire_due(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let names: Vec<String> = registry.schedules.keys().cloned().collect();
    let began = crate::store::database_now(pool).await?;
    while fire_batch(pool, registry, &names, began).await? == BATCH {}
    Ok(())
}

/// Locks up to a batch of the schedules due by `due_by`, fires each, and commits. Returns how many
/// it locked.
async fn fire_batch(pool: &PgPool, registry: &Registry, names: &[String], due_by: DateTime<Utc>) -> sqlx::Result<i64> {
    let mut transaction = pool.begin().await?;
    let due = schedules::lock_due(&mut transaction, names, BATCH, due_by).await?;
    if due.is_empty() {
        return Ok(0);
    }
    let locked = i64::try_from(due.len()).unwrap_or(BATCH);
    let now = due.first().map_or(due_by, |(_, _, now)| *now);
    // The batch's overrides and pauses, read once: one saved after this read is seen on the next
    // pass, as one saved after the lock always was.
    let locked_names: Vec<&str> = due.iter().map(|(name, _, _)| name.as_str()).collect();
    let rows = overrides::of_schedules(&mut *transaction, &locked_names).await?;
    let overrides = plan::by_schedule(rows.into_iter().map(ScheduleOverride::from).collect());
    let paused: HashSet<String> =
        pauses::schedules_paused(&mut *transaction, &locked_names).await?.into_iter().collect();
    for (name, watermark, _) in due {
        let Some(schedule) = registry.schedules.get(&name) else { continue };
        let found =
            Found { overrides: overrides.get(&name).map_or(&[], Vec::as_slice), paused: paused.contains(&name) };
        let mut savepoint = transaction.begin().await?;
        match fire(&mut savepoint, registry, schedule, watermark, now, found).await {
            Ok(()) => savepoint.commit().await?,
            Err(error) => {
                savepoint.rollback().await?;
                tracing::warn!(schedule = name, %error, "a schedule could not fire; trying again in a minute");
                schedules::due_again_after(&mut transaction, &name, RETRY_FAILED_AFTER).await?;
                let event = Event::ScheduleFailed { schedule: name.clone(), error };
                audit::event(&mut transaction, &event, Some(schedule.task), None, Some(&name)).await?;
            }
        }
    }
    transaction.commit().await?;
    Ok(locked)
}

/// What the batch read about one schedule before firing it.
#[derive(Clone, Copy)]
struct Found<'a> {
    overrides: &'a [ScheduleOverride],
    paused: bool,
}

async fn fire(
    connection: &mut PgConnection,
    registry: &Registry,
    schedule: &CompiledSchedule,
    watermark: DateTime<Utc>,
    now: DateTime<Utc>,
    Found { overrides, paused }: Found<'_>,
) -> Result<(), String> {
    if !paused {
        let missed = plan::occurrences_between(registry, schedule, overrides, watermark, now)?;
        let caught_up = plan::catch_up(
            &missed,
            now,
            |occurrence| plan::expires_at(schedule, occurrence.at),
            |occurrence| plan::decide(registry, schedule, occurrence),
        )?;
        if let Some((occurrence, for_date, delay)) = &caught_up.runs {
            create_run(connection, registry, schedule, occurrence, *for_date, *delay).await?;
        }
        // Newest first, so the first dropped is the last in the list.
        if let (Some(first), Some(last)) = (caught_up.dropped.last(), caught_up.dropped.first()) {
            let event = Event::OccurrencesDropped {
                schedule: schedule.name.clone(),
                count: i64::try_from(caught_up.dropped.len()).unwrap_or(i64::MAX),
                at_least: caught_up.dropped_at_least,
                first: first.at,
                last: last.at,
            };
            audit::event(connection, &event, Some(schedule.task), None, Some(&schedule.name))
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    let next = plan::next_after(registry, schedule, overrides, now)?;
    schedules::fired(connection, &schedule.name, now, next).await.map_err(|error| error.to_string())
}

/// Creates the run for an occurrence, for `for_date`, to start `delay` after the occurrence,
/// applying rule 1: a request for work already queued joins it. A delayed run waits as scheduled
/// for later; its due time stays the occurrence's, and its expiry counts from its delayed start. For a `.until_done()` schedule, work that has
/// already succeeded for the date makes no run.
async fn create_run(
    connection: &mut PgConnection,
    registry: &Registry,
    schedule: &CompiledSchedule,
    occurrence: &Occurrence,
    for_date: Option<NaiveDate>,
    delay: Duration,
) -> Result<(), String> {
    let task = registry.task_of(schedule)?;
    let KeyedInput { input, hash: input_hash, turn_value } =
        task.spec.input_ops.keyed(schedule.task, schedule.input.clone(), false)?;
    if schedule.until_done {
        let day = registry.work_day(for_date, occurrence.at);
        let done = history::done_for(&mut *connection, schedule.task, &input_hash, day).await;
        if let Some(by) = done.map_err(|error| error.to_string())? {
            return schedules::record_no_run(connection, &schedule.name, occurrence.at, by, NoRunBecause::AlreadyDone)
                .await
                .map_err(|error| error.to_string());
        }
    }
    let limits = &task.spec.limits;
    let not_before = if delay.is_zero() { None } else { Some(delayed(occurrence.at, delay)?) };
    // A delayed run's expiry counts from when it may start, so a long stagger still leaves it a
    // whole interval; the next occurrence joins it while it waits, so nothing piles up.
    let expires_at = plan::expires_at(schedule, not_before.unwrap_or(occurrence.at));
    let run = NewRun {
        turn_key: Some(turn_key(schedule.task, limits, for_date, &input_hash, turn_value.as_deref())),
        input: Some(input),
        input_hash: Some(input_hash),
        for_date,
        joins_queued_work: true,
        due_at: Some(occurrence.at),
        expires_at,
        not_before,
        schedule: Some(schedule.name.clone()),
        ..NewRun::new(
            schedule.task,
            limits,
            StartedBy::Schedule,
            Place::NewChain { pipeline: task.pipeline.clone(), backfill_id: None },
        )
    };
    let created = runs::create(connection, &run).await.map_err(|error| error.to_string())?;
    if let Created::Joined { run_id, .. } = created {
        schedules::record_no_run(connection, &schedule.name, occurrence.at, run_id, NoRunBecause::Joined)
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// `delay` after `at`, the start of a delayed run.
fn delayed(at: DateTime<Utc>, delay: Duration) -> Result<DateTime<Utc>, String> {
    let too_long = || format!("its rule's delay of {delay:?} is too long");
    let delay = TimeDelta::from_std(delay).map_err(|error| format!("{}: {error}", too_long()))?;
    at.checked_add_signed(delay).ok_or_else(too_long)
}
