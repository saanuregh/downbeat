//! Firing schedules: once a second, lock the schedules that are due, decide what each comes to
//! ([`crate::schedule::firing`]: the run for the most recent occurrence that runs, the occurrences
//! dropped, the watermark and the next due time), and store it. Any number of servers may do this
//! at once; a row lock on each schedule's state keeps them from firing it twice. The rules are asked
//! apart from this loop ([`super::decisions`]), so a slow one holds up no other schedule for long.

use std::collections::HashSet;
use std::sync::Arc;

use jiff::Timestamp;
use sqlx::{Acquire, PgConnection, PgPool};
use tokio_util::sync::CancellationToken;

use super::decisions::{Decisions, Question};
use crate::registry::Registry;
use crate::schedule::CompiledSchedule;
use crate::schedule::ScheduledRun;
use crate::schedule::firing::Fired;
use crate::schedule::plan;
use crate::store::audit;
use crate::store::overrides;
use crate::store::runs::{self, Created, NewRun, TakenFrom};
use crate::store::schedules::NoRunBecause;
use crate::store::{history, pauses, schedules};

/// Records that this server has the definition's schedules ([`schedules::register`]). Always runs
/// even when the definition has zero schedules so the `gone` CTE still clears `next_due_at` when
/// the last schedule is removed.
pub(crate) async fn register(pool: &PgPool, registry: &Registry, build: &str, refresh_due: bool) -> sqlx::Result<()> {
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
/// short or shutdown is requested. A schedule that falls due again during the pass, as one every
/// second does when the pass takes longer, waits for the next pass, so a pass always ends.
pub(crate) async fn fire_due(
    pool: &PgPool,
    registry: &Arc<Registry>,
    decisions: &Decisions,
    build: &str,
    stop: &CancellationToken,
) -> sqlx::Result<()> {
    if registry.schedules.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = registry.schedules.keys().cloned().collect();
    let began = crate::store::database_now(pool).await?;
    while !stop.is_cancelled() && fire_batch(pool, registry, decisions, &names, began, build).await? == BATCH {}
    Ok(())
}

/// Locks up to a batch of the schedules due by `due_by`, fires each, and commits. Returns how many
/// it locked.
async fn fire_batch(
    pool: &PgPool,
    registry: &Arc<Registry>,
    decisions: &Decisions,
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
    // pass, as one saved after the lock always was. Firing looks at dates from the oldest
    // watermark to the next run ahead, so the overrides of those dates are all it can use.
    let locked_names: Vec<&str> = due.iter().map(|(name, _, _)| name.as_str()).collect();
    let oldest = due.iter().map(|(_, watermark, _)| *watermark).min().unwrap_or(now);
    let (from, _) = overrides::look_ahead(oldest);
    let (_, to) = overrides::look_ahead(now);
    let mut by_schedule = plan::by_schedule(overrides::in_range(&mut *transaction, &locked_names, from, to).await?);
    let paused: HashSet<String> =
        pauses::schedules_paused(&mut *transaction, &locked_names).await?.into_iter().collect();
    let questions = due.into_iter().map(|(name, watermark, _)| {
        let mut own_overrides = by_schedule.remove(&name).unwrap_or_default();
        // The same ones whichever schedules share its batch, so a late answer still fits its question.
        let (from, _) = overrides::look_ahead(watermark);
        own_overrides.retain(|own| own.date >= from);
        let question = Question { watermark, paused: paused.contains(&name), overrides: own_overrides };
        (name, question)
    });
    for (name, watermark, fired) in decisions.decide(registry, questions.collect(), now).await {
        let Some(schedule) = registry.schedules.get(&name) else { continue };
        let mut savepoint = transaction.begin().await?;
        let fired = match store(&mut savepoint, registry, schedule, &fired, build).await {
            Ok(()) => {
                savepoint.commit().await?;
                fired
            }
            // A run that could not be stored, for a rule or a database error, leaves nothing of the
            // firing behind.
            Err(error) => {
                if let Err(rollback_error) = savepoint.rollback().await {
                    tracing::warn!(
                        schedule = name,
                        %error,
                        %rollback_error,
                        "savepoint rollback failed after storing a schedule firing failed"
                    );
                    return Err(rollback_error);
                }
                let fired = Fired::could_not_fire(watermark, now, error);
                schedules::fired(&mut transaction, &name, fired.watermark, fired.next_due_at, build).await?;
                fired
            }
        };
        if let Some(event) = fired.failed_event(&name) {
            tracing::warn!(
                schedule = name,
                error = fired.failed,
                "a schedule could not fire; it is tried again within a minute"
            );
            audit::event(&mut transaction, &event, Some(schedule.task), None, Some(&name), registry.on_event.is_some())
                .await?;
        }
    }
    transaction.commit().await?;
    Ok(locked)
}

/// Stores what firing a schedule came to: its run, its dropped occurrences and its state. The
/// caller records its failure, if any, whether this is kept or rolled back.
async fn store(
    connection: &mut PgConnection,
    registry: &Registry,
    schedule: &CompiledSchedule,
    fired: &Fired,
    build: &str,
) -> Result<(), String> {
    if let Some(run) = &fired.run {
        create_run(connection, registry, schedule, run).await?;
    }
    if let Some(event) = fired.dropped_event(&schedule.name) {
        audit::event(connection, &event, Some(schedule.task), None, Some(&schedule.name), registry.on_event.is_some())
            .await
            .map_err(|error| error.to_string())?;
    }
    schedules::fired(connection, &schedule.name, fired.watermark, fired.next_due_at, build)
        .await
        .map_err(|error| error.to_string())
}

/// Creates the run for an occurrence, applying the same-work rule: a request for work already
/// queued joins it, and the occurrence is recorded as having made no run. When the queued run is
/// another scheduled occurrence's, due no later than this one, and has not been claimed, this
/// occurrence takes it over instead, and the earlier occurrence is the one recorded. For a `.unless_already_done()` schedule, work
/// that has already succeeded for the date makes no run. The schedule's own window is stored on
/// the run: its latest start as the run's expiry.
async fn create_run(
    connection: &mut PgConnection,
    registry: &Registry,
    schedule: &CompiledSchedule,
    scheduled: &ScheduledRun,
) -> Result<(), String> {
    let ScheduledRun { occurrence, for_date, .. } = scheduled;
    let task = registry.task_of(schedule)?;
    let work = task.spec.keyed(schedule.input.clone(), false)?;
    if schedule.unless_already_done {
        let done = history::done_for(&mut *connection, schedule.task, &work.hash, *for_date).await;
        if let Some(by) = done.map_err(|error| error.to_string())? {
            // Wake any parked `not_ready` run for the same work so it does not stay stranded until
            // expiry; a scheduled run from an `.unless_already_done()` schedule will then end as
            // `already_done` on claim rather than re-running.
            if task.spec.limits.if_not_ready_wait_for_next_scheduled_time() {
                let turn_key = crate::starting::turn_key(
                    schedule.task,
                    &task.spec.limits,
                    *for_date,
                    &work.hash,
                    work.turn_value.as_deref(),
                );
                runs::wake_waiting_for(connection, schedule.task, *for_date, &work.hash, &turn_key)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            return schedules::record_no_run(connection, &schedule.name, occurrence.at, by, NoRunBecause::AlreadyDone)
                .await
                .map_err(|error| error.to_string());
        }
    }
    let run = NewRun::scheduled(registry, schedule, scheduled, work)?;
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
