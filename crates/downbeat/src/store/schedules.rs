//! Schedules' state: each schedule's watermark and next due time in `schedule_state`, and the
//! scheduled requests that made no run, in `occurrence_without_run`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Records that a server has these schedules, with each one's times hash. A new one starts
/// from now, and so does one whose times changed or that no server has registered for ten
/// minutes. One statement for every schedule: thousands of schedules register in one round trip.
pub(crate) async fn register(pool: &PgPool, names: &[&str], hashes: &[String]) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO downbeat.schedule_state (schedule, watermark, next_due_at, times_hash)
         SELECT name, now(), now(), hash FROM unnest($1::text[], $2::text[]) AS s(name, hash)
         ON CONFLICT (schedule) DO UPDATE SET
            watermark = CASE WHEN schedule_state.last_registered_at < now() - interval '10 minutes'
                             THEN GREATEST(schedule_state.watermark, now())
                             -- Changed times start from now, less a few seconds, so builds that
                             -- alternate during a rolling deploy never skip an occurrence just due.
                             WHEN schedule_state.times_hash <> excluded.times_hash
                             THEN GREATEST(schedule_state.watermark, now() - interval '5 seconds')
                             ELSE schedule_state.watermark END,
            next_due_at = CASE WHEN schedule_state.times_hash <> excluded.times_hash THEN now() ELSE schedule_state.next_due_at END,
            times_hash = excluded.times_hash,
            last_registered_at = now()",
    )
    .bind(names)
    .bind(hashes)
    .execute(pool)
    .await?;
    Ok(())
}

/// Locks up to `limit` of these schedules due by `due_by`, soonest first, passing over those
/// another server holds: each one's name and watermark, and the database's time of the lock.
pub(crate) async fn lock_due(
    connection: &mut PgConnection,
    names: &[String],
    limit: i64,
    due_by: DateTime<Utc>,
) -> sqlx::Result<Vec<(String, DateTime<Utc>, DateTime<Utc>)>> {
    sqlx::query_as(
        "SELECT schedule, watermark, now() FROM downbeat.schedule_state
          WHERE schedule = ANY($1) AND next_due_at <= $3
          ORDER BY next_due_at LIMIT $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(names)
    .bind(limit)
    .bind(due_by)
    .fetch_all(connection)
    .await
}

/// Makes a schedule due again `after` from now.
pub(crate) async fn due_again_after(
    connection: &mut PgConnection,
    schedule: &str,
    after: Duration,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() + $2 WHERE schedule = $1")
        .bind(schedule)
        .bind(super::interval(after))
        .execute(connection)
        .await?;
    Ok(())
}

/// Makes a schedule due now, so its next time is worked out again.
pub(crate) async fn due_now(connection: &mut PgConnection, schedule: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = $1")
        .bind(schedule)
        .execute(connection)
        .await?;
    Ok(())
}

/// Records that a schedule has fired up to `now`, and when it is next due.
pub(crate) async fn fired(
    connection: &mut PgConnection,
    schedule: &str,
    now: DateTime<Utc>,
    next: Option<DateTime<Utc>>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE downbeat.schedule_state SET watermark = GREATEST(watermark, $2), next_due_at = $3 WHERE schedule = $1",
    )
    .bind(schedule)
    .bind(now)
    .bind(next)
    .execute(connection)
    .await?;
    Ok(())
}

/// The database's now, then a schedule and, while it cannot fire, its first failure and latest
/// error; all but now are null when no schedule has state.
pub(crate) type StateRow = (DateTime<Utc>, Option<String>, Option<DateTime<Utc>>, Option<String>);

/// Each of these schedules (with its task, in the same order) that cannot fire, with when it began
/// failing and its latest error, and the database's now.
///
/// One row at least, so the database's now comes back with no schedule state too. A schedule
/// cannot fire while it has `schedule_failed` events after its watermark, which only a fire that
/// succeeds moves; each lookup reads one entry of the `audit_lapses` index.
pub(crate) async fn states(
    executor: impl sqlx::PgExecutor<'_>,
    names: &[&str],
    tasks: &[&str],
) -> sqlx::Result<Vec<StateRow>> {
    sqlx::query_as(
        "SELECT now(), state.schedule, first_failure.at, latest_failure.detail->>'error'
           FROM (SELECT 1) AS one
           LEFT JOIN (downbeat.schedule_state AS state
                      JOIN unnest($1::text[], $2::text[]) AS registered(schedule, task)
                        ON registered.schedule = state.schedule) ON true
           LEFT JOIN LATERAL (
                SELECT at FROM downbeat.audit
                 WHERE action = 'event' AND detail->>'event' = 'schedule_failed'
                   AND task_name = registered.task AND schedule = state.schedule AND at > state.watermark
                 ORDER BY at LIMIT 1) AS first_failure ON true
           LEFT JOIN LATERAL (
                SELECT detail FROM downbeat.audit
                 WHERE action = 'event' AND detail->>'event' = 'schedule_failed'
                   AND task_name = registered.task AND schedule = state.schedule AND at > state.watermark
                 ORDER BY at DESC LIMIT 1) AS latest_failure ON true",
    )
    .bind(names)
    .bind(tasks)
    .fetch_all(executor)
    .await
}

/// Records a scheduled request that made no run, apart from runs, so the calendar can show where
/// the occurrence went: the run it joined, the run a later occurrence took over from it, or the
/// run that had already done its work.
pub(crate) async fn record_no_run(
    connection: &mut PgConnection,
    schedule: &str,
    due_at: DateTime<Utc>,
    run_id: Uuid,
    because: NoRunBecause,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO downbeat.occurrence_without_run (schedule, due_at, run_id, skipped_because) VALUES ($1, $2, $3, $4)
         ON CONFLICT (schedule, due_at) DO UPDATE
            SET run_id = EXCLUDED.run_id, recorded_at = now(), skipped_because = EXCLUDED.skipped_because",
    )
    .bind(schedule)
    .bind(due_at)
    .bind(run_id)
    .bind(because.as_str())
    .execute(connection)
    .await?;
    Ok(())
}

/// Why a scheduled request made no run; `run_id` in [`record_no_run`] names the run it refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoRunBecause {
    /// It joined that queued run of the same work.
    Joined,
    /// Its run, still queued, was taken over by a later scheduled occurrence of the same work, and
    /// is now that occurrence's.
    TakenOver,
    /// `.unless_already_done()`: that run already did the same work for the date.
    AlreadyDone,
}

impl NoRunBecause {
    fn as_str(self) -> &'static str {
        match self {
            NoRunBecause::Joined => "joined",
            NoRunBecause::TakenOver => "taken_over",
            NoRunBecause::AlreadyDone => "already_done",
        }
    }

    /// Reads a stored word; `None` for one a newer build wrote, which this build does not know.
    fn from_stored(word: &str) -> Option<Self> {
        [NoRunBecause::Joined, NoRunBecause::TakenOver, NoRunBecause::AlreadyDone]
            .into_iter()
            .find(|because| because.as_str() == word)
    }
}

/// A scheduled request that made no run, as the calendar reads it.
pub(crate) struct NoRun {
    pub(crate) schedule: String,
    pub(crate) due_at: DateTime<Utc>,
    pub(crate) run_id: Uuid,
    pub(crate) at: DateTime<Utc>,
    pub(crate) because: NoRunBecause,
    /// For [`NoRunBecause::TakenOver`], the schedule and due time of the occurrence the run is
    /// now for; `None` once the run is no longer kept.
    pub(crate) taken_by: Option<(String, DateTime<Utc>)>,
}

/// An `occurrence_without_run` row as read: schedule, due time, run, when, why it made no run, and
/// for a run taken over, the schedule and due time the run now has.
type NoRunRow = (String, DateTime<Utc>, Uuid, DateTime<Utc>, String, Option<String>, Option<DateTime<Utc>>);

/// The requests of each schedule due between its first and last time that made no run, each run
/// taken over with the occurrence it is now for, read from the run wherever it is. A row whose
/// reason this build does not know, written by a newer one during a rolling deploy, is left out,
/// so one new word never fails the calendar: its occurrence shows without what it became.
pub(crate) async fn no_runs_between(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    firsts: &[DateTime<Utc>],
    lasts: &[DateTime<Utc>],
) -> sqlx::Result<Vec<NoRun>> {
    let rows: Vec<NoRunRow> = sqlx::query_as(
        "SELECT o.schedule, o.due_at, o.run_id, o.recorded_at, o.skipped_because,
                COALESCE(r.schedule, h.schedule), COALESCE(r.due_at, h.due_at)
           FROM unnest($1::text[], $2::timestamptz[], $3::timestamptz[]) AS w(schedule, first_at, last_at)
           JOIN downbeat.occurrence_without_run o ON o.schedule = w.schedule AND o.due_at BETWEEN w.first_at AND w.last_at
           LEFT JOIN downbeat.run r ON r.run_id = o.run_id AND o.skipped_because = 'taken_over'
           LEFT JOIN downbeat.run_history h ON h.run_id = o.run_id AND o.skipped_because = 'taken_over'",
    )
    .bind(schedules)
    .bind(firsts)
    .bind(lasts)
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(schedule, due_at, run_id, at, because, taken_by, taken_due_at)| {
            let because = NoRunBecause::from_stored(&because)?;
            Some(NoRun { schedule, due_at, run_id, at, because, taken_by: taken_by.zip(taken_due_at) })
        })
        .collect())
}
