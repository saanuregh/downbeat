//! Firing schedules: once a second, lock the schedules that are due, create the run for the most
//! recent occurrence that runs, and move each schedule's watermark. Any number of servers may do
//! this at once; a row lock on each schedule's state keeps them from firing it twice.

use std::collections::HashSet;
use std::time::Duration;

use crate::rpc::types::StartedBy;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::{Acquire, PgConnection, PgPool};

use crate::events::Event;
use crate::registry::Registry;
use crate::schedule::plan::{self, ScheduleOverride};
use crate::schedule::{CompiledSchedule, Occurrence};
use crate::starting::turn_key;
use crate::store::overrides;
use crate::store::runs::{self, Created, NewRun, Place, TakenFrom};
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
            |occurrence| plan::expires_at(registry, schedule, occurrence),
            |occurrence| plan::decide(registry, schedule, occurrence),
        )?;
        if let Some((occurrence, for_date)) = &caught_up.runs {
            create_run(connection, registry, schedule, occurrence, *for_date).await?;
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

/// Creates the run for an occurrence, for `for_date`, applying rule 1: a request for work already
/// queued joins it, and the occurrence is recorded as having made no run. When the queued run is
/// another scheduled occurrence's, due no later than this one, and has not been claimed, this
/// occurrence takes it over instead, and the earlier occurrence is the one recorded. For a `.unless_already_done()` schedule, work
/// that has already succeeded for the date makes no run. The schedule's own window is stored on
/// the run: its `not_before` as the run's earliest start, and its latest start as the run's expiry.
async fn create_run(
    connection: &mut PgConnection,
    registry: &Registry,
    schedule: &CompiledSchedule,
    occurrence: &Occurrence,
    for_date: NaiveDate,
) -> Result<(), String> {
    let task = registry.task_of(schedule)?;
    let KeyedInput { input, hash: input_hash, turn_value } = task.spec.keyed(schedule.input.clone(), false)?;
    if schedule.unless_already_done {
        let done = history::done_for(&mut *connection, schedule.task, &input_hash, for_date).await;
        if let Some(by) = done.map_err(|error| error.to_string())? {
            return schedules::record_no_run(connection, &schedule.name, occurrence.at, by, NoRunBecause::AlreadyDone)
                .await
                .map_err(|error| error.to_string());
        }
    }
    let limits = &task.spec.limits;
    let window = plan::run_window(registry, schedule, occurrence, for_date)?;
    let run = NewRun {
        turn_key: Some(turn_key(schedule.task, limits, for_date, &input_hash, turn_value.as_deref())),
        input: Some(input),
        input_hash: Some(input_hash),
        joins_queued_work: true,
        due_at: Some(occurrence.at),
        not_before: window.not_before,
        expires_at: window.expires_at,
        schedule: Some(schedule.name.clone()),
        ..NewRun::new(
            schedule.task,
            limits,
            StartedBy::Schedule,
            Place::NewChain { pipeline: task.pipeline.clone(), backfill_id: None },
            for_date,
        )
    };
    let created = runs::create(connection, &run).await.map_err(|error| error.to_string())?;
    let Created::Joined { run_id, taken_from, .. } = created else { return Ok(()) };
    // The occurrence that made no run: this one, or the earlier one whose run this one took over.
    let ((made_no_run, due_at), because) = match taken_from {
        // The same occurrence fired again, as builds that alternate during a deploy may do: it
        // still has the run.
        Some(TakenFrom { schedule: earlier, due_at }) if earlier == schedule.name && due_at == occurrence.at => {
            return Ok(());
        }
        Some(TakenFrom { schedule: earlier, due_at }) => ((earlier, due_at), NoRunBecause::TakenOver),
        None => ((schedule.name.clone(), occurrence.at), NoRunBecause::Joined),
    };
    schedules::record_no_run(connection, &made_no_run, due_at, run_id, because).await.map_err(|error| error.to_string())
}
