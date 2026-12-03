//! Firing schedules: once a second, lock the schedules that are due, create the run for the most
//! recent occurrence, and move each schedule's watermark. Any number of schedulers may do this at
//! once; a row lock on each schedule's state keeps them from firing it twice.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use downbeat_api::types::StartedBy;
use sqlx::{Acquire, PgConnection, PgPool};

use crate::events::Event;
use crate::job::KeyedInput;
use crate::registry::Registry;
use crate::schedule::plan;
use crate::schedule::{CompiledSchedule, Occurrence};
use crate::starting::turn_key;
use crate::store::overrides::{self, OverrideRow};
use crate::store::runs::{self, Created, NewRun, Place};
use crate::store::{audit, pauses, schedules};

/// Missed occurrences older than this are reported as dropped; younger ones were only a tick apart.
const REPORT_DROPPED_AFTER: TimeDelta = TimeDelta::seconds(10);
/// A schedule whose run could not be created is tried again this much later.
const RETRY_FAILED_AFTER: Duration = Duration::from_secs(60);

/// Records that this scheduler has the definition's schedules ([`schedules::register`]).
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
    let mut overrides: HashMap<String, Vec<OverrideRow>> = HashMap::new();
    for row in overrides::of_schedules(&mut *transaction, &locked_names).await? {
        overrides.entry(row.schedule.clone()).or_default().push(row);
    }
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
                audit::event(&mut transaction, &event, Some(schedule.job), None, Some(&name)).await?;
            }
        }
    }
    transaction.commit().await?;
    Ok(locked)
}

/// What the batch read about one schedule before firing it.
#[derive(Clone, Copy)]
struct Found<'a> {
    overrides: &'a [OverrideRow],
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
        let missed = plan::occurrences_between(registry, schedule, overrides, watermark, now).await?;
        if let Some((latest, earlier)) = missed.split_last() {
            let expired = plan::expires_at(schedule, latest.at).is_some_and(|at| at < now);
            let mut dropped: Vec<&Occurrence> = earlier.iter().filter(|o| now - o.at > REPORT_DROPPED_AFTER).collect();
            if expired {
                dropped.push(latest);
            } else {
                create_run(connection, registry, schedule, latest).await?;
            }
            if let (Some(first), Some(last)) = (dropped.first(), dropped.last()) {
                let event = Event::OccurrencesDropped {
                    schedule: schedule.name.clone(),
                    count: i64::try_from(dropped.len()).unwrap_or(i64::MAX),
                    first: first.at,
                    last: last.at,
                };
                audit::event(connection, &event, Some(schedule.job), None, Some(&schedule.name))
                    .await
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    let next = plan::next_after(registry, schedule, overrides, now).await?;
    schedules::fired(connection, &schedule.name, now, next).await.map_err(|error| error.to_string())
}

/// Creates the run for an occurrence, applying rule 1: a request for work already queued joins it.
async fn create_run(
    connection: &mut PgConnection,
    registry: &Registry,
    schedule: &CompiledSchedule,
    occurrence: &Occurrence,
) -> Result<Created, String> {
    let job = registry.job(schedule.job).ok_or_else(|| format!("there is no job named {}", schedule.job))?;
    let input = schedule.input_for(occurrence)?;
    let KeyedInput { input, hash: input_hash, turn_value } = job.spec.input_ops.keyed(schedule.job, input, false)?;
    let for_date = registry.occurrence_date(job, schedule, occurrence).await?;
    let policy = &job.spec.policy;
    let expires_at = plan::expires_at(schedule, occurrence.at);
    let run = NewRun {
        turn_key: Some(turn_key(schedule.job, policy, for_date, &input_hash, turn_value.as_deref())),
        input: Some(input),
        input_hash: Some(input_hash),
        for_date,
        joins_queued_work: true,
        due_at: Some(occurrence.at),
        expires_at,
        schedule: Some(schedule.name.clone()),
        ..NewRun::new(
            schedule.job,
            policy,
            StartedBy::Schedule,
            Place::NewChain { pipeline: job.pipeline.clone(), backfill_id: None },
        )
    };
    let created = runs::create(connection, &run).await.map_err(|error| error.to_string())?;
    if let Created::Joined { run_id, .. } = created {
        schedules::record_joined(connection, &schedule.name, occurrence.at, run_id)
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(created)
}
