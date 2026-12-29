//! How a backfill's dates came out, from its chains and their runs: nothing about it is stored. A
//! backfill has at most ten years of dates with a few runs each, read through `chain_backfill` and
//! `run_chain`.

use crate::backfill::Tally;
#[cfg(doc)]
use crate::backfill::leaves_not_done;
use crate::reasons;
use crate::rpc::types::{RunStatus, SkippedBecause};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use sqlx::PgConnection;
use uuid::Uuid;

/// Whether a task's latest run, of the alias, leaves its date not done: [`leaves_not_done`]
/// in SQL; change them together.
macro_rules! not_done {
    ($run:literal) => {
        concat!(
            "(",
            $run,
            ".status IN ('failed', 'expired', 'cancelled') OR ",
            $run,
            ".skipped_because IS NOT DISTINCT FROM 'need_not_met')"
        )
    };
}
pub(super) use not_done;

/// What leaves a finished chain's date not done, by [`leaves_not_done`]: the first of its tasks to
/// end so, and how, in [`reasons::left_not_done`]'s words; `None` when none does. Of a task's runs in the
/// chain, the latest counts; a run marked as succeeded counts from the marking.
pub(crate) async fn left_not_done(connection: &mut PgConnection, chain_id: Uuid) -> sqlx::Result<Option<String>> {
    let first: Option<(String, String)> = sqlx::query_as(concat!(
        "SELECT l.task_name, l.reason
           FROM (SELECT DISTINCT ON (task_name) task_name, status, skipped_because, reason,
                        GREATEST(finished_at, marked_at) AS ended_at
                   FROM downbeat.run WHERE chain_id = $1
                  ORDER BY task_name, GREATEST(finished_at, marked_at) DESC NULLS FIRST) l
          WHERE ",
        not_done!("l"),
        " ORDER BY l.ended_at, l.task_name LIMIT 1"
    ))
    .bind(chain_id)
    .fetch_optional(connection)
    .await?;
    Ok(first.map(|(task, reason)| reasons::left_not_done(&task, &reason)))
}

/// `WITH latest AS (…)`: for each date of backfill `$1`, each task's latest run in any of the date's
/// chains, an unfinished one first, and whether it leaves the date not done (`bad`).
macro_rules! with_latest {
    () => {
        concat!(
            "WITH latest AS MATERIALIZED (
                SELECT l.*, l.ended_at IS NULL AS unfinished, ",
            not_done!("l"),
            " AS bad
                  FROM (SELECT DISTINCT ON (r.for_date, r.task_name) r.for_date, r.task_name, r.run_id, r.chain_id,
                               r.status, r.skipped_because, r.reason, r.started_at,
                               GREATEST(r.finished_at, r.marked_at) AS ended_at
                          FROM downbeat.chain c JOIN downbeat.run r ON r.chain_id = c.chain_id
                         WHERE c.backfill_id = $1
                         ORDER BY r.for_date, r.task_name, GREATEST(r.finished_at, r.marked_at) DESC NULLS FIRST) l) "
        )
    };
}

/// Whether a date is the one the backfill is on: it has not moved on from it, though its runs may all
/// have ended, as between the chains of a date with a task that runs first.
macro_rules! is_on_date {
    () => {
        "for_date IS NOT DISTINCT FROM (SELECT reached - 1 FROM downbeat.backfill
                                         WHERE backfill_id = $1 AND state = 'running' AND reached > from_date)"
    };
}

/// Whether a date, in a query grouped by it, is unfinished: one of its runs is, or the backfill is on it.
macro_rules! date_unfinished {
    () => {
        concat!("(bool_or(unfinished) OR ", is_on_date!(), ")")
    };
}

/// How the dates the backfill started came out so far; `ending` when it has moved on from its last date, so
/// that only a run being retried leaves a date unfinished.
pub(crate) async fn tally(executor: impl sqlx::PgExecutor<'_>, backfill_id: i64, ending: bool) -> sqlx::Result<Tally> {
    let row: (i64, i64, i64, Option<jiff_sqlx::Date>, Option<String>, Option<String>) = sqlx::query_as(concat!(
        with_latest!(),
        ", dates AS (SELECT for_date, bool_or(unfinished) OR (NOT $2 AND ",
        is_on_date!(),
        ") AS unfinished, bool_or(bad) AS bad FROM latest GROUP BY for_date)
         SELECT (SELECT count(*) FROM dates), (SELECT count(*) FROM dates WHERE bad AND NOT unfinished),
                (SELECT count(*) FROM dates WHERE unfinished), first.for_date, first.task_name, first.reason
           FROM (SELECT 1) one
           LEFT JOIN (SELECT * FROM latest WHERE bad ORDER BY for_date, ended_at, task_name LIMIT 1) first ON true"
    ))
    .bind(backfill_id)
    .bind(ending)
    .fetch_one(executor)
    .await?;
    let (dates, not_done, unfinished, date, task, reason) = row;
    let first = date
        .zip(task)
        .zip(reason)
        .map(|((date, task), reason)| format!("{}: {}", date.to_jiff(), reasons::left_not_done(&task, &reason)));
    Ok(Tally { dates, not_done, unfinished, first })
}

/// On how many of the backfill's dates each task's latest run came out each way.
pub(crate) async fn outcomes(
    executor: impl sqlx::PgExecutor<'_>,
    backfill_id: i64,
) -> sqlx::Result<Vec<(String, RunStatus, Option<SkippedBecause>, i64)>> {
    sqlx::query_as(concat!(
        with_latest!(),
        "SELECT task_name, status, skipped_because, count(*) FROM latest GROUP BY 1, 2, 3 ORDER BY 1, 4 DESC, 2, 3"
    ))
    .bind(backfill_id)
    .fetch_all(executor)
    .await
}

/// One date a backfill started.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct DateRow {
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) for_date: Date,
    pub(crate) unfinished: bool,
    pub(crate) bad: bool,
    pub(crate) succeeded: i64,
    pub(crate) skipped: i64,
    /// The newest of its chains, which its own task began unless it never got that far.
    pub(crate) chain_id: Uuid,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) started_at: Option<Timestamp>,
    #[sqlx(try_from = "super::pg_time::OptTimestamp")]
    pub(crate) ended_at: Option<Timestamp>,
    /// The run to tell of: one that has not ended, a running one first, else the first that left the date
    /// not done.
    pub(crate) run_id: Option<Uuid>,
    pub(crate) task_name: Option<String>,
    pub(crate) status: Option<RunStatus>,
    pub(crate) reason: Option<String>,
}

/// A column of [`DateRow`]'s run to tell of.
macro_rules! told {
    ($column:literal) => {
        concat!(
            "(array_agg(",
            $column,
            " ORDER BY unfinished DESC, status = 'running' DESC, ended_at, task_name) FILTER (WHERE unfinished OR bad))[1] AS ",
            $column
        )
    };
}

/// The dates the backfill started, newest first, before `before`, `limit` of them; with `only_not_done`,
/// only those that ended not done.
pub(crate) async fn dates(
    executor: impl sqlx::PgExecutor<'_>,
    backfill_id: i64,
    only_not_done: bool,
    before: Option<Date>,
    limit: i64,
) -> sqlx::Result<Vec<DateRow>> {
    sqlx::query_as(concat!(
        with_latest!(),
        "SELECT for_date, ",
        date_unfinished!(),
        " AS unfinished, bool_or(bad) AS bad,
                count(*) FILTER (WHERE status = 'succeeded') AS succeeded,
                count(*) FILTER (WHERE status = 'skipped') AS skipped,
                (array_agg(chain_id ORDER BY chain_id DESC))[1] AS chain_id,
                min(started_at) AS started_at, max(ended_at) AS ended_at, ",
        told!("run_id"),
        ", ",
        told!("task_name"),
        ", ",
        told!("status"),
        ", ",
        told!("reason"),
        " FROM latest WHERE $3::date IS NULL OR for_date < $3
          GROUP BY for_date HAVING NOT $2 OR (bool_or(bad) AND NOT ",
        date_unfinished!(),
        ")
          ORDER BY for_date DESC LIMIT $4"
    ))
    .bind(backfill_id)
    .bind(only_not_done)
    .bind(before.map(ToSqlx::to_sqlx))
    .bind(limit)
    .fetch_all(executor)
    .await
}

/// The newest `limit` dates the backfill started, oldest first, each with whether it is unfinished and
/// whether it is not done.
#[cfg(feature = "console")]
pub(crate) async fn marks(
    executor: impl sqlx::PgExecutor<'_>,
    backfill_id: i64,
    limit: i64,
) -> sqlx::Result<Vec<(Date, bool, bool, Uuid)>> {
    let mut rows: Vec<(jiff_sqlx::Date, bool, bool, Uuid)> = sqlx::query_as(concat!(
        with_latest!(),
        "SELECT for_date, ",
        date_unfinished!(),
        ", bool_or(bad), (array_agg(chain_id ORDER BY chain_id DESC))[1]
           FROM latest GROUP BY for_date ORDER BY for_date DESC LIMIT $2"
    ))
    .bind(backfill_id)
    .bind(limit)
    .fetch_all(executor)
    .await?;
    rows.reverse();
    Ok(rows.into_iter().map(|(date, unfinished, bad, chain)| (date.to_jiff(), unfinished, bad, chain)).collect())
}
