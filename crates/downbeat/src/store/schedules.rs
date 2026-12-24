//! Schedules' state: each schedule's watermark and next due time in `schedule_state`, and the
//! scheduled requests that made no run, in `occurrence_without_run`.

use std::time::Duration;

use jiff::Timestamp;
use jiff_sqlx::ToSqlx;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::pg_time;

/// A full outage longer than this starts every schedule again from now, so catching up never walks
/// a stale database snapshot's whole past. The simulator caps its outages the same.
pub(crate) const OUTAGE_CATCH_UP_LIMIT: Duration = Duration::from_hours(7 * 24);

/// A schedule no server has registered for this long is gone from every build: it is no longer
/// due, so firing stops looking at it, until a build that has it registers it again.
pub(crate) const GONE_AFTER: Duration = Duration::from_hours(24);

/// Records that a server has these schedules, with each one's times hash, off status, and build.
/// A new active schedule starts from now (an off task's schedule stays dormant with `next_due_at`
/// null). A schedule absent for ten minutes while other schedules kept registering starts fresh
/// from now, as does one after a full outage past [`OUTAGE_CATCH_UP_LIMIT`]. Startup
/// (`refresh_due`) and build changes (`planned_build <> $4`) wake stale `next_due_at` values without
/// moving the watermark; a schedule that was gone ([`GONE_AFTER`]) and is back wakes at once. One
/// statement for every schedule: thousands of schedules register in one round trip.
pub(crate) async fn register(
    pool: &PgPool,
    names: &[&str],
    hashes: &[String],
    is_off: &[bool],
    build: &str,
    refresh_due: bool,
) -> sqlx::Result<()> {
    sqlx::query(
        "WITH fleet AS (
            SELECT max(last_registered_at) AS latest FROM downbeat.schedule_state
         ), gone AS (
            UPDATE downbeat.schedule_state SET next_due_at = NULL
             WHERE next_due_at IS NOT NULL AND last_registered_at < now() - $7 AND schedule <> ALL($1)
         )
         INSERT INTO downbeat.schedule_state (schedule, watermark, next_due_at, times_hash, planned_build)
         SELECT name, now(), CASE WHEN is_off THEN NULL ELSE now() END, hash, $4
           FROM unnest($1::text[], $2::text[], $3::boolean[]) AS s(name, hash, is_off)
         ON CONFLICT (schedule) DO UPDATE SET
            watermark = CASE
                -- A schedule whose task is switched off advances its watermark so re-enabling it
                -- later never fires a stale run or drops occurrences from the disabled period.
                WHEN excluded.next_due_at IS NULL
                THEN GREATEST(schedule_state.watermark, now())
                -- A schedule removed while servers kept registering other schedules starts fresh.
                WHEN schedule_state.last_registered_at < (SELECT latest FROM fleet) - interval '10 minutes'
                THEN GREATEST(schedule_state.watermark, now())
                -- Cap catch-up after a week-long outage or a stale database snapshot. The missed
                -- occurrences are reported nowhere: counting them needs the firing walk over the
                -- old watermark, which would also run the newest of them.
                WHEN schedule_state.last_registered_at < now() - $6
                THEN GREATEST(schedule_state.watermark, now())
                -- Changed times start from when a server last registered the schedule, so an
                -- occurrence of the new times due between the old server's stop and this one's start
                -- still fires, and at least a few seconds ago, for one due just before. Builds that
                -- alternate during a rolling deploy each start it again so, and a build that fires it
                -- by its own times can still pass over an occurrence of the other's.
                WHEN schedule_state.times_hash <> excluded.times_hash
                THEN GREATEST(schedule_state.watermark,
                              LEAST(schedule_state.last_registered_at, now() - interval '5 seconds'))
                ELSE schedule_state.watermark END,
            next_due_at = CASE
                WHEN excluded.next_due_at IS NULL THEN NULL
                -- Back after it was gone, whichever build registers it.
                WHEN schedule_state.next_due_at IS NULL THEN now()
                WHEN schedule_state.times_hash <> excluded.times_hash THEN now()
                WHEN $5 OR schedule_state.planned_build <> $4
                THEN COALESCE(LEAST(schedule_state.next_due_at, now()), now())
                ELSE schedule_state.next_due_at END,
            planned_build = CASE
                WHEN excluded.next_due_at IS NULL THEN $4
                ELSE schedule_state.planned_build END,
            times_hash = excluded.times_hash,
            last_registered_at = now()",
    )
    .bind(names)
    .bind(hashes)
    .bind(is_off)
    .bind(build)
    .bind(refresh_due)
    .bind(super::interval(OUTAGE_CATCH_UP_LIMIT))
    .bind(super::interval(GONE_AFTER))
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
    due_by: Timestamp,
) -> sqlx::Result<Vec<(String, Timestamp, Timestamp)>> {
    let rows: Vec<(String, jiff_sqlx::Timestamp, jiff_sqlx::Timestamp)> = sqlx::query_as(
        "SELECT schedule, watermark, now() FROM downbeat.schedule_state
          WHERE schedule = ANY($1) AND next_due_at <= $3
          ORDER BY next_due_at LIMIT $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(names)
    .bind(limit)
    .bind(due_by.to_sqlx())
    .fetch_all(connection)
    .await?;
    Ok(rows.into_iter().map(|(schedule, watermark, now)| (schedule, watermark.to_jiff(), now.to_jiff())).collect())
}

/// Makes a schedule due now, so its next time is worked out again.
pub(crate) async fn due_now(connection: &mut PgConnection, schedule: &str) -> sqlx::Result<()> {
    due_now_many(connection, &[schedule]).await
}

/// Makes every schedule in `schedules` due now in one statement, so their next times are worked
/// out again.
pub(crate) async fn due_now_many(connection: &mut PgConnection, schedules: &[&str]) -> sqlx::Result<()> {
    if schedules.is_empty() {
        return Ok(());
    }
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = ANY($1)")
        .bind(schedules)
        .execute(connection)
        .await?;
    Ok(())
}

/// Records a schedule's firing ([`crate::schedule::firing::Fired`]): its watermark, never moved
/// back, when it is next due, and which build planned it, so the 60-second heartbeat keeps a retry's
/// backoff instead of waking the schedule early.
pub(crate) async fn fired(
    connection: &mut PgConnection,
    schedule: &str,
    watermark: Timestamp,
    next: Option<Timestamp>,
    build: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE downbeat.schedule_state
            SET watermark = GREATEST(watermark, $2), next_due_at = $3, planned_build = $4
          WHERE schedule = $1",
    )
    .bind(schedule)
    .bind(watermark.to_sqlx())
    .bind(next.map(ToSqlx::to_sqlx))
    .bind(build)
    .execute(connection)
    .await?;
    Ok(())
}

/// The database's now, then a schedule and, while it cannot fire, its first failure and latest
/// error; all but now are null when no schedule has state.
pub(crate) type StateRow = (Timestamp, Option<String>, Option<Timestamp>, Option<String>);

type RawStateRow = (jiff_sqlx::Timestamp, Option<String>, Option<jiff_sqlx::Timestamp>, Option<String>);

/// Each of these schedules (with its task, in the same order) that cannot fire, with when it began
/// failing and its latest error, and the database's now.
///
/// One row at least, so the database's now comes back with no schedule state too. A schedule
/// cannot fire while it has `schedule_failed` events after its watermark: a firing that works out
/// its next time moves the watermark to its own time, past them, while one that fails keeps it no
/// later than its event (at the event's own time while the schedule is paused); each lookup reads one entry of the
/// `audit_lapses` index.
pub(crate) async fn states(
    executor: impl sqlx::PgExecutor<'_>,
    names: &[&str],
    tasks: &[&str],
) -> sqlx::Result<Vec<StateRow>> {
    let rows: Vec<RawStateRow> = sqlx::query_as(
        "SELECT now(), state.schedule, first_failure.at, latest_failure.detail->>'error'
               FROM (SELECT 1) AS one
               LEFT JOIN (downbeat.schedule_state AS state
                          JOIN unnest($1::text[], $2::text[]) AS registered(schedule, task)
                            ON registered.schedule = state.schedule) ON true
               LEFT JOIN LATERAL (
                    SELECT at FROM downbeat.audit
                     WHERE action = 'event' AND detail->>'event' = 'schedule_failed'
                       AND task_name = registered.task AND schedule = state.schedule AND at >= state.watermark
                     ORDER BY at LIMIT 1) AS first_failure ON true
               LEFT JOIN LATERAL (
                    SELECT detail FROM downbeat.audit
                     WHERE action = 'event' AND detail->>'event' = 'schedule_failed'
                       AND task_name = registered.task AND schedule = state.schedule AND at >= state.watermark
                     ORDER BY at DESC LIMIT 1) AS latest_failure ON true",
    )
    .bind(names)
    .bind(tasks)
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(now, schedule, first_failure, error)| {
            (now.to_jiff(), schedule, first_failure.map(jiff_sqlx::Timestamp::to_jiff), error)
        })
        .collect())
}

/// Records a scheduled request that made no run, apart from runs, so the calendar can show where
/// the occurrence went: the run it joined, the run a later occurrence took over from it, or the
/// run that had already done its work.
pub(crate) async fn record_no_run(
    connection: &mut PgConnection,
    schedule: &str,
    due_at: Timestamp,
    run_id: Uuid,
    because: NoRunBecause,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO downbeat.occurrence_without_run (schedule, due_at, run_id, skipped_because) VALUES ($1, $2, $3, $4)
         ON CONFLICT (schedule, due_at) DO UPDATE
            SET run_id = EXCLUDED.run_id, recorded_at = now(), skipped_because = EXCLUDED.skipped_because",
    )
    .bind(schedule)
    .bind(due_at.to_sqlx())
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

    const ALL: [NoRunBecause; 3] = [NoRunBecause::Joined, NoRunBecause::TakenOver, NoRunBecause::AlreadyDone];

    /// Reads a stored word; `None` for one a newer build wrote, which this build does not know.
    fn from_stored(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|because| because.as_str() == word)
    }

    /// Every word this build knows, for a statement that leaves out the ones it does not.
    pub(crate) fn known_words() -> Vec<&'static str> {
        Self::ALL.map(Self::as_str).to_vec()
    }
}

/// A scheduled request that made no run, as the calendar reads it.
pub(crate) struct NoRun {
    pub(crate) schedule: String,
    pub(crate) due_at: Timestamp,
    pub(crate) run_id: Uuid,
    pub(crate) at: Timestamp,
    pub(crate) because: NoRunBecause,
    /// For [`NoRunBecause::TakenOver`], the schedule and due time of the occurrence the run is
    /// now for; `None` once the run is no longer kept.
    pub(crate) taken_by: Option<(String, Timestamp)>,
}

/// An `occurrence_without_run` row as read: schedule, due time, run, when, why it made no run, and
/// for a run taken over, the schedule and due time the run now has.
type NoRunRow =
    (String, jiff_sqlx::Timestamp, Uuid, jiff_sqlx::Timestamp, String, Option<String>, Option<jiff_sqlx::Timestamp>);

/// The request of each of these occurrences, given as schedules and due times, pair by pair, that
/// made no run, each run taken over with the occurrence it is now for. A row whose reason this
/// build does not know, written by a newer one during a rolling deploy, is left out, so one new
/// word never fails the calendar: its occurrence shows without what it became.
pub(crate) async fn no_runs_at(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    due_ats: &[Timestamp],
) -> sqlx::Result<Vec<NoRun>> {
    let rows: Vec<NoRunRow> = sqlx::query_as(
        "SELECT o.schedule, o.due_at, o.run_id, o.recorded_at, o.skipped_because,
                r.schedule, r.due_at
           FROM unnest($1::text[], $2::timestamptz[]) AS k(schedule, due_at)
           JOIN downbeat.occurrence_without_run o ON o.schedule = k.schedule AND o.due_at = k.due_at
           LEFT JOIN downbeat.run r ON r.run_id = o.run_id AND o.skipped_because = 'taken_over'",
    )
    .bind(schedules)
    .bind(pg_time::timestamps(due_ats))
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(schedule, due_at, run_id, at, because, taken_by, taken_due_at)| {
            let because = NoRunBecause::from_stored(&because)?;
            Some(NoRun {
                schedule,
                due_at: due_at.to_jiff(),
                run_id,
                at: at.to_jiff(),
                because,
                taken_by: taken_by.zip(taken_due_at.map(jiff_sqlx::Timestamp::to_jiff)),
            })
        })
        .collect())
}
