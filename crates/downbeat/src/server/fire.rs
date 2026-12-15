//! Firing schedules: once a second, lock the schedules that are due, create the run for the most
//! recent occurrence that runs, and move each schedule's watermark. Any number of servers may do
//! this at once; a row lock on each schedule's state keeps them from firing it twice.

use std::collections::HashSet;
use std::time::Duration;

use crate::rpc::types::StartedBy;
use jiff::Timestamp;
use jiff::civil::Date;
use sqlx::{Acquire, PgConnection, PgPool};

use crate::registry::Registry;
use crate::schedule::plan::{self, ScheduleOverride};
use crate::schedule::{CompiledSchedule, Occurrence};
use crate::starting::turn_key;
use crate::store::audit::{self, StoredEvent};
use crate::store::overrides;
use crate::store::runs::{self, Created, NewRun, Place, TakenFrom};
use crate::store::schedules::NoRunBecause;
use crate::store::{history, pauses, schedules};
use crate::task::KeyedInput;

/// A schedule whose run could not be created is tried again this much later.
const RETRY_FAILED_AFTER: Duration = Duration::from_secs(60);

/// When an active schedule has no occurrence within the 370-day look-ahead (e.g. a Feb 29 date or
/// a dormant `.instead_on` replacement), re-check once a day instead of storing `NULL` forever.
const RECHECK_WHEN_NONE: Duration = Duration::from_hours(24);

/// Records that this server has the definition's schedules ([`schedules::register`]).
pub(crate) async fn register(pool: &PgPool, registry: &Registry, build: &str, refresh_due: bool) -> sqlx::Result<()> {
    if registry.schedules.is_empty() {
        return Ok(());
    }
    let mut names = Vec::with_capacity(registry.schedules.len());
    let mut hashes = Vec::with_capacity(registry.schedules.len());
    let mut is_off = Vec::with_capacity(registry.schedules.len());
    for schedule in registry.schedules.values() {
        names.push(schedule.name.as_str());
        hashes.push(plan::times_hash(schedule));
        is_off.push(registry.task(schedule.task).is_some_and(|task| task.off().is_some()));
    }
    schedules::register(pool, &names, &hashes, &is_off, build, refresh_due).await
}

/// How many due schedules one transaction locks and fires.
const BATCH: i64 = 50;

/// Fires every schedule due when the pass began once, a batch at a time, until a batch comes back
/// short. A schedule that falls due again during the pass, as one every second does when the pass
/// takes longer, waits for the next pass, so a pass always ends.
pub(crate) async fn fire_due(pool: &PgPool, registry: &Registry, build: &str) -> sqlx::Result<()> {
    let names: Vec<String> = registry.schedules.keys().cloned().collect();
    let began = crate::store::database_now(pool).await?;
    while fire_batch(pool, registry, &names, began, build).await? == BATCH {}
    Ok(())
}

/// Locks up to a batch of the schedules due by `due_by`, fires each, and commits. Returns how many
/// it locked.
async fn fire_batch(
    pool: &PgPool,
    registry: &Registry,
    names: &[String],
    due_by: Timestamp,
    build: &str,
) -> sqlx::Result<i64> {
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
        match fire(&mut savepoint, registry, schedule, watermark, now, build, found).await {
            Ok(()) => savepoint.commit().await?,
            Err(error) => {
                savepoint.rollback().await?;
                tracing::warn!(schedule = name, %error, "a schedule could not fire; trying again in a minute");
                schedules::due_again_after(&mut transaction, &name, RETRY_FAILED_AFTER, build).await?;
                let event = StoredEvent::ScheduleFailed { schedule: name.clone(), error };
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
    watermark: Timestamp,
    now: Timestamp,
    build: &str,
    Found { overrides, paused }: Found<'_>,
) -> Result<(), String> {
    if registry.task_of(schedule)?.off().is_some() {
        return schedules::fired(connection, &schedule.name, now, None, build).await.map_err(|error| error.to_string());
    }
    if !paused {
        let caught_up = plan::catch_up_between(registry, schedule, overrides, watermark, now)?;
        if let Some((occurrence, for_date)) = &caught_up.runs {
            create_run(connection, registry, schedule, occurrence, *for_date).await?;
        }
        // Newest first, so the first dropped is the last in the list.
        if let (Some(first), Some(last)) = (caught_up.dropped.last(), caught_up.dropped.first()) {
            let event = StoredEvent::OccurrencesDropped {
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
    let next = plan::next_after(registry, schedule, overrides, now)?
        .or_else(|| Some(crate::time::plus(now, RECHECK_WHEN_NONE)));
    schedules::fired(connection, &schedule.name, now, next, build).await.map_err(|error| error.to_string())
}

/// Creates the run for an occurrence, for `for_date`, applying rule 1: a request for work already
/// queued joins it, and the occurrence is recorded as having made no run. When the queued run is
/// another scheduled occurrence's, due no later than this one, and has not been claimed, this
/// occurrence takes it over instead, and the earlier occurrence is the one recorded. For a `.unless_already_done()` schedule, work
/// that has already succeeded for the date makes no run. The schedule's own window is stored on
/// the run: its latest start as the run's expiry.
async fn create_run(
    connection: &mut PgConnection,
    registry: &Registry,
    schedule: &CompiledSchedule,
    occurrence: &Occurrence,
    for_date: Date,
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
    let expires_at = plan::run_expiry(registry, schedule, occurrence, for_date)?;
    let run = NewRun {
        turn_key: Some(turn_key(schedule.task, limits, for_date, &input_hash, turn_value.as_deref())),
        input: Some(input),
        input_hash: Some(input_hash),
        joins_queued_work: true,
        due_at: Some(occurrence.at),
        expires_at,
        schedule: Some(schedule.name.clone()),
        ..NewRun::new(
            schedule.task,
            limits,
            StartedBy::Schedule,
            Place::NewChain { pipeline: task.pipeline.clone(), backfill_id: None },
            for_date,
        )
    };
    let incoming_quiet = registry.expires_quietly(schedule.task, Some(&schedule.name));
    let created = runs::create_with_takeover(connection, &run, incoming_quiet, |existing| {
        registry.expires_quietly(schedule.task, Some(existing))
    })
    .await
    .map_err(|error| error.to_string())?;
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
