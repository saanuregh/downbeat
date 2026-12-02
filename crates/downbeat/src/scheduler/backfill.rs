//! Driving backfills: a dated job run for each of its dates in a range, one date at a time, in
//! order, each date its own chain.

use chrono::{NaiveDate, NaiveTime, TimeZone as _, Utc};
use downbeat_api::types::StartedBy;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::plan;
use crate::job::KeyedInput;
use crate::registry::Registry;
use crate::schedule::{CompiledSchedule, DayPlan, Occurrence};
use crate::starting::turn_key;
use crate::store::runs::{self, Created, NewRun, Place};

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct BackfillRow {
    pub(crate) backfill_id: i64,
    pub(crate) job_name: String,
    /// The schedule each date's input (unless `input` is given) and expiry come from.
    pub(crate) schedule: Option<String>,
    /// The job's input for every date.
    pub(crate) input: Option<Value>,
    pub(crate) from_date: NaiveDate,
    pub(crate) to_date: NaiveDate,
    pub(crate) next_date: NaiveDate,
    pub(crate) current_chain: Option<Uuid>,
    pub(crate) continue_on_failure: bool,
    pub(crate) state: String,
    pub(crate) reason: Option<String>,
    pub(crate) created_by: String,
    pub(crate) created_at: chrono::DateTime<Utc>,
}

/// Moves every running backfill one step, when its current date has finished.
pub(crate) async fn drive(pool: &PgPool, registry: &Registry) -> sqlx::Result<()> {
    let mut transaction = pool.begin().await?;
    let backfills: Vec<BackfillRow> =
        sqlx::query_as("SELECT * FROM downbeat.backfill WHERE state = 'running' FOR UPDATE SKIP LOCKED")
            .fetch_all(&mut *transaction)
            .await?;
    for backfill in backfills {
        if let Some(chain) = backfill.current_chain {
            let unfinished: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE chain_id = $1)")
                .bind(chain)
                .fetch_one(&mut *transaction)
                .await?;
            if unfinished {
                continue;
            }
            let failed: Option<String> = sqlx::query_scalar(
                "SELECT job_name || ' ' || status FROM downbeat.run_history
                  WHERE chain_id = $1 AND status IN ('failed', 'expired', 'cancelled') LIMIT 1",
            )
            .bind(chain)
            .fetch_optional(&mut *transaction)
            .await?;
            if let Some(failed) = failed
                && !backfill.continue_on_failure
            {
                let reason =
                    format!("Stopped at {}: {failed}.", backfill.next_date.pred_opt().unwrap_or(backfill.next_date));
                finish(&mut transaction, backfill.backfill_id, "failed", &reason).await?;
                continue;
            }
        }
        // A savepoint per backfill: one that fails part way leaves nothing behind, and the others
        // still go ahead in this transaction.
        let mut savepoint = sqlx::Acquire::begin(&mut transaction).await?;
        let next = start_next_date(&mut savepoint, registry, &backfill).await;
        match next {
            Ok(Some((chain, date))) => {
                sqlx::query("UPDATE downbeat.backfill SET current_chain = $2, next_date = $3 WHERE backfill_id = $1")
                    .bind(backfill.backfill_id)
                    .bind(chain)
                    .bind(date.succ_opt().unwrap_or(date))
                    .execute(&mut *savepoint)
                    .await?;
                savepoint.commit().await?;
            }
            Ok(None) => {
                savepoint.commit().await?;
                finish(&mut transaction, backfill.backfill_id, "done", "Every date has run.").await?;
            }
            Err(error) => {
                savepoint.rollback().await?;
                finish(&mut transaction, backfill.backfill_id, "failed", &format!("Stopped: {error}.")).await?;
            }
        }
    }
    transaction.commit().await
}

async fn finish(connection: &mut sqlx::PgConnection, backfill_id: i64, state: &str, reason: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.backfill SET state = $2, reason = $3, current_chain = NULL WHERE backfill_id = $1")
        .bind(backfill_id)
        .bind(state)
        .bind(reason)
        .execute(connection)
        .await?;
    Ok(())
}

/// Creates the run for the next of the job's dates. `None` once past the end.
async fn start_next_date(
    connection: &mut sqlx::PgConnection,
    registry: &Registry,
    backfill: &BackfillRow,
) -> Result<Option<(Uuid, NaiveDate)>, String> {
    let name = &backfill.job_name;
    let job = registry.job(name).ok_or_else(|| format!("job {name} is not in this build"))?;
    let schedule = match &backfill.schedule {
        Some(schedule) => {
            Some(registry.schedules.get(schedule).ok_or_else(|| format!("schedule {schedule} is not in this build"))?)
        }
        None => None,
    };
    let mut date = backfill.next_date;
    while date <= backfill.to_date {
        // A date the job's `.dates` rule turns off is passed over; dated overrides of its schedules
        // do not apply to the past.
        if registry.has_date(job, date).await? {
            let input = match (&backfill.input, schedule) {
                (Some(input), _) => input.clone(),
                (None, Some(schedule)) => schedule.input_for(&first_occurrence(schedule, date))?,
                (None, None) => Value::Null,
            };
            let KeyedInput { input, hash: input_hash, turn_value } = job.spec.input_ops.keyed(name, input, false)?;
            let policy = &job.spec.policy;
            let now = crate::store::database_now(&mut *connection).await.map_err(|error| error.to_string())?;
            let run = NewRun {
                turn_key: Some(turn_key(name, policy, Some(date), &input_hash, turn_value.as_deref())),
                input: Some(input),
                input_hash: Some(input_hash),
                for_date: Some(date),
                expires_at: schedule.and_then(|schedule| plan::expires_at(schedule, now)),
                schedule: backfill.schedule.clone(),
                actor: Some(backfill.created_by.clone()),
                ..NewRun::new(
                    name,
                    policy,
                    StartedBy::Backfill,
                    Place::NewChain { pipeline: job.pipeline.clone(), backfill_id: Some(backfill.backfill_id) },
                )
            };
            let (Created::New { chain_id, .. } | Created::Joined { chain_id, .. }) =
                runs::create(connection, &run).await.map_err(|error| error.to_string())?;
            return Ok(Some((chain_id, date)));
        }
        date = date.succ_opt().unwrap_or(date);
        if date == NaiveDate::MAX {
            break;
        }
    }
    Ok(None)
}

/// The occurrence a schedule's input is computed from for a backfilled date: the date's first at
/// its usual times, or its local midnight when the schedule has none that day (its weekdays or
/// days of the month leave it out).
fn first_occurrence(schedule: &CompiledSchedule, date: NaiveDate) -> Occurrence {
    schedule.occurrences_on(date, &DayPlan::Normal).into_iter().next().unwrap_or_else(|| {
        let midnight = date.and_time(NaiveTime::MIN);
        let at = schedule
            .zone
            .from_local_datetime(&midnight)
            .earliest()
            .map_or_else(|| midnight.and_utc(), |at| at.to_utc());
        Occurrence::at_instant(at, schedule.zone)
    })
}
