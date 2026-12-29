//! Questions about runs: what conditions, waits, backfills and expectations ask, and what the views
//! read.

use std::time::Duration;

use crate::conditions::{HandOverStream, SameInput};
use crate::rpc::types::SkippedBecause;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::backfill_results::not_done;
use super::interval;

mod views;
pub(crate) use views::{
    OutcomeRow, Wait, Watched, expected_durations, latest_by_date, latest_of_tasks, latest_retries, of_occurrence_keys,
    outcomes_by_status, waits_for_success,
};

/// A success that says how fresh its task's work is, for `done_within`, `expect_success_every` and
/// what pruning keeps: not a dry run, which does no work, nor a backfill's, which redoes a past date.
/// Compare and order by [`succeeded_at`]. The argument is the run's alias. A macro, not a constant, so
/// each statement stays one literal text.
macro_rules! fresh_success {
    ($run:literal) => {
        concat!(
            $run,
            ".status = 'succeeded' AND NOT ",
            $run,
            ".dry_run AND NOT EXISTS (SELECT 1 FROM downbeat.chain fresh WHERE fresh.chain_id = ",
            $run,
            ".chain_id AND fresh.backfill_id IS NOT NULL)"
        )
    };
}
pub(super) use fresh_success;

/// When a run succeeded: when it ended, or when a person marked it as succeeded. The `run_success`
/// index is on this expression.
macro_rules! succeeded_at {
    ($run:literal) => {
        concat!("GREATEST(", $run, ".finished_at, ", $run, ".marked_at)")
    };
}
pub(super) use succeeded_at;

/// The task's latest real success, not a dry run, for this date, through the link after
/// `parents`: when it finished, and what its parent runs handed over, in the link's order. A
/// success came through the link when its parent runs are of the link's tasks, in its order.
/// `outputs` is `None` when a parent run is gone, so the link cannot be told and nothing is
/// compared. With a turn key, only runs that held that turn count (for `one_at_a_time_per`, "the
/// same value"). One statement; served by `run_by_date` and the primary key.
pub(crate) async fn last_success_through(
    pool: &PgPool,
    task: &str,
    for_date: Date,
    turn_key: Option<&str>,
    parents: &[&str],
) -> sqlx::Result<Option<LastSuccess>> {
    sqlx::query_as(
        "SELECT child.finished_at, CASE WHEN handed.complete THEN handed.outputs END AS outputs
           FROM downbeat.run child
          CROSS JOIN LATERAL (
                SELECT array_agg(COALESCE(parent.output, 'null'::jsonb) ORDER BY p.position) AS outputs,
                       count(parent.run_id) = count(*) AS complete,
                       bool_and(parent.run_id IS NULL OR parent.task_name = ($5::text[])[p.position]) AS through
                  FROM unnest(child.parents) WITH ORDINALITY AS p(run_id, position)
                  LEFT JOIN downbeat.run parent ON parent.run_id = p.run_id) AS handed
          WHERE child.task_name = $1 AND child.for_date = $2 AND child.finished_at IS NOT NULL
            AND child.status = 'succeeded' AND NOT child.dry_run
            AND ($3::text IS NULL OR child.turn_key = $3)
            AND cardinality(child.parents) = $4 AND handed.through
          ORDER BY child.finished_at DESC LIMIT 1",
    )
    .bind(task)
    .bind(for_date.to_sqlx())
    .bind(turn_key)
    .bind(i32::try_from(parents.len()).unwrap_or(i32::MAX))
    .bind(parents)
    .fetch_optional(pool)
    .await
}

/// A child's last success through a link, for `.when_changed()`.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct LastSuccess {
    #[sqlx(try_from = "jiff_sqlx::Timestamp")]
    pub(crate) finished_at: Timestamp,
    /// What its parent runs handed over, in the link's order; `None` when one of them is gone.
    pub(crate) outputs: Option<Vec<serde_json::Value>>,
}

/// What the newer runs of a hand-over's stream ([`HandOverStream`]) say about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewerHandOver {
    /// This newer run counts, the newest that does: it has passed its first look, so it waits for
    /// a task, has begun, ended succeeded or failed, or ended skipped as `parent_output_unchanged`.
    Counts(Uuid),
    /// None counts, but a newer one is not judged yet: unfinished, neither waiting for a task nor
    /// begun.
    NotJudgedYet,
    /// No newer run counts or is still to be judged: the others ended skipped for another reason,
    /// expired, or were cancelled.
    Neither,
}

/// The one question about newer hand-overs, in one statement: the stream's runs created after this
/// one, by `created_at` and then `run_id`. Its finished runs that count are read through
/// `run_by_date`, its unfinished ones through `run_unfinished`; a run with no turn key yet, not
/// prepared, may be of any value, so it is a newer one not judged yet.
pub(crate) async fn newer_hand_over(pool: &PgPool, stream: &HandOverStream<'_>) -> sqlx::Result<NewerHandOver> {
    let (counts, not_judged): (Option<Uuid>, bool) = sqlx::query_as(
        "SELECT (array_agg(n.run_id ORDER BY n.created_at DESC, n.run_id DESC) FILTER (WHERE n.counts))[1],
                COALESCE(bool_or(NOT n.counts), false)
           FROM downbeat.run me
          CROSS JOIN LATERAL (
                SELECT c.run_id, c.created_at, c.parents, c.turn_key, c.dry_run, c.started_by, c.actor, true AS counts
                  FROM downbeat.run c
                 WHERE c.task_name = $2 AND c.for_date = $3 AND c.finished_at IS NOT NULL
                   AND (c.status IN ('succeeded', 'failed') OR c.skipped_because = 'parent_output_unchanged')
                   AND (c.created_at, c.run_id) > (me.created_at, me.run_id)
                UNION ALL
                SELECT c.run_id, c.created_at, c.parents, c.turn_key, c.dry_run, c.started_by, c.actor,
                       c.calls > 0 OR (c.status = 'queued' AND c.queued_because = 'waiting_for_task')
                  FROM downbeat.run c
                 WHERE c.finished_at IS NULL AND (c.created_at, c.run_id) > (me.created_at, me.run_id)
                   AND c.task_name = $2 AND c.for_date = $3) n
          WHERE me.run_id = $1 AND n.dry_run = me.dry_run AND n.started_by = 'link' AND n.actor IS NULL
            AND ($4::text IS NULL OR n.turn_key = $4 OR (n.turn_key IS NULL AND NOT n.counts))
            AND NOT EXISTS (
                SELECT 1 FROM unnest(n.parents, $5::text[], $6::text[]) AS p(run_id, task, input_hash)
                  LEFT JOIN downbeat.run parent ON parent.run_id = p.run_id
                 WHERE parent.task_name IS DISTINCT FROM p.task OR parent.input_hash IS DISTINCT FROM p.input_hash)",
    )
    .bind(stream.run_id)
    .bind(stream.task)
    .bind(stream.date.to_sqlx())
    .bind(stream.turn_key)
    .bind(stream.parents)
    .bind(stream.parent_input_hashes)
    .fetch_one(pool)
    .await?;
    Ok(match (counts, not_judged) {
        (Some(run_id), _) => NewerHandOver::Counts(run_id),
        (None, true) => NewerHandOver::NotJudgedYet,
        (None, false) => NewerHandOver::Neither,
    })
}

/// Whether the task has succeeded for this date, not as a dry run.
pub(crate) async fn succeeded_on_date(pool: &PgPool, task: &str, for_date: Date) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run
                         WHERE task_name = $1 AND for_date = $2 AND finished_at IS NOT NULL
                           AND status = 'succeeded' AND NOT dry_run)",
    )
    .bind(task)
    .bind(for_date.to_sqlx())
    .fetch_one(pool)
    .await
}

/// Of `tasks`, those with an unfinished run for `for_date` other than the runs `excluding` and dry runs,
/// whose success ends no wait, each with its newest: for a backfill's waiting runs
/// ([`crate::task_waits::stuck_in_backfill`]), and for what a waiting run waits for. It reads only
/// unfinished runs of these tasks and that date.
pub(crate) async fn unfinished_on_date(
    pool: &PgPool,
    tasks: &[&str],
    for_date: Date,
    excluding: &[Uuid],
) -> sqlx::Result<Vec<(String, Uuid)>> {
    sqlx::query_as(
        "SELECT DISTINCT ON (task_name) task_name, run_id FROM downbeat.run
          WHERE task_name = ANY($1) AND for_date = $2 AND finished_at IS NULL AND NOT dry_run
            AND run_id <> ALL($3)
          ORDER BY task_name, run_id DESC",
    )
    .bind(tasks)
    .bind(for_date.to_sqlx())
    .bind(excluding)
    .fetch_all(pool)
    .await
}

/// For a backfill and its preview: which of `tasks` has a success, not as a dry run, or an unfinished run
/// for which of `dates`; a pair with neither has no row. Each pair looks its success up alone, through
/// `run_by_date`: the `LIMIT` keeps Postgres from reading every run of the tasks instead, as it does for
/// an `EXISTS`. The unfinished runs are few.
pub(crate) async fn stands_on_dates(
    executor: impl sqlx::PgExecutor<'_>,
    tasks: &[&str],
    dates: &[Date],
) -> sqlx::Result<Vec<(String, Date, bool)>> {
    let rows: Vec<(String, jiff_sqlx::Date, bool)> = sqlx::query_as(
        "SELECT t.name, d.date, true AS done
           FROM unnest($1::text[]) AS t(name) CROSS JOIN unnest($2::date[]) AS d(date)
          CROSS JOIN LATERAL (SELECT FROM downbeat.run
                               WHERE task_name = t.name AND for_date = d.date AND finished_at IS NOT NULL
                                 AND status = 'succeeded' AND NOT dry_run LIMIT 1) success
         UNION ALL
         SELECT DISTINCT task_name, for_date, false FROM downbeat.run
          WHERE task_name = ANY($1) AND for_date = ANY($2) AND finished_at IS NULL AND NOT dry_run",
    )
    .bind(tasks)
    .bind(super::pg_time::dates(dates))
    .fetch_all(executor)
    .await?;
    Ok(rows.into_iter().map(|(task, date, done)| (task, date.to_jiff(), done)).collect())
}

/// A finished run of task `t.name` for date `d.date` that [`settled_on_dates`] counts.
macro_rules! ended_on {
    () => {
        "r.task_name = t.name AND r.for_date = d.date AND r.finished_at IS NOT NULL AND NOT r.dry_run
         AND ($3::text IS NULL OR (
              SELECT true FROM downbeat.run own
               WHERE own.chain_id = r.chain_id AND own.task_name = $3 AND own.input_hash = $4 LIMIT 1))"
    };
}

/// For a backfill of what is missing: which of `tasks` need no run for which of `dates`, as their latest
/// run does not leave the date not done ([`crate::backfill`]), whether one succeeded, and why the latest
/// was skipped, when it was. With `own_input`, a task and its input's hash, only runs in the chain of a run of that
/// task with that input count. Dry runs never do. Each pair reads its runs through `run_by_date`, as in
/// [`stands_on_dates`], in its order: by when they ended. A run marked as succeeded since the latest ended
/// is newer than that one, which only matters when that one leaves the date not done.
pub(crate) async fn settled_on_dates(
    executor: impl sqlx::PgExecutor<'_>,
    tasks: &[&str],
    dates: &[Date],
    own_input: Option<(&str, &str)>,
) -> sqlx::Result<Vec<(String, Date, bool, Option<SkippedBecause>)>> {
    let rows: Vec<(String, jiff_sqlx::Date, bool, Option<SkippedBecause>)> = sqlx::query_as(concat!(
        "SELECT t.name, d.date, latest.status = 'succeeded' OR success.found IS NOT NULL, latest.skipped_because
           FROM unnest($1::text[]) AS t(name) CROSS JOIN unnest($2::date[]) AS d(date)
          CROSS JOIN LATERAL (
                SELECT r.status, r.skipped_because, r.finished_at, ",
        not_done!("r"),
        " AS bad
                  FROM downbeat.run r WHERE ",
        ended_on!(),
        " ORDER BY r.finished_at DESC LIMIT 1) latest
           LEFT JOIN LATERAL (
                SELECT true AS found FROM downbeat.run r WHERE latest.status <> 'succeeded' AND ",
        ended_on!(),
        " AND r.status = 'succeeded' AND (NOT latest.bad OR r.marked_at > latest.finished_at) LIMIT 1) success ON true
          WHERE success.found OR NOT latest.bad"
    ))
    .bind(tasks)
    .bind(super::pg_time::dates(dates))
    .bind(own_input.map(|(task, _)| task))
    .bind(own_input.map(|(_, hash)| hash))
    .fetch_all(executor)
    .await?;
    Ok(rows.into_iter().map(|(task, date, succeeded, because)| (task, date.to_jiff(), succeeded, because)).collect())
}

/// The newest date after `for_date` the task has succeeded for with the `same` input, not as a dry
/// run, if any.
pub(crate) async fn newest_success_after(
    pool: &PgPool,
    task: &str,
    for_date: Date,
    same: SameInput<'_>,
) -> sqlx::Result<Option<Date>> {
    let (turn_key, input_hash) = match same {
        SameInput::Turn(key) => (Some(key), None),
        SameInput::Hash(hash) => (None, Some(hash)),
    };
    let newest: Option<jiff_sqlx::Date> = sqlx::query_scalar(
        "SELECT max(for_date) FROM downbeat.run
          WHERE task_name = $1 AND for_date > $2 AND finished_at IS NOT NULL AND status = 'succeeded' AND NOT dry_run
            AND (turn_key = $3 OR input_hash = $4)",
    )
    .bind(task)
    .bind(for_date.to_sqlx())
    .bind(turn_key)
    .bind(input_hash)
    .fetch_one(pool)
    .await?;
    Ok(newest.map(jiff_sqlx::Date::to_jiff))
}

/// The latest run that did this work, not as a dry run: the same task and input, succeeded, for
/// the same date. For `.unless_already_done()`. Served by `run_by_date`.
pub(crate) async fn done_for(
    executor: impl sqlx::PgExecutor<'_>,
    task: &str,
    input_hash: &str,
    for_date: Date,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run
          WHERE task_name = $1 AND for_date = $2 AND finished_at IS NOT NULL AND status = 'succeeded'
            AND NOT dry_run AND input_hash = $3
          ORDER BY finished_at DESC LIMIT 1",
    )
    .bind(task)
    .bind(for_date.to_sqlx())
    .bind(input_hash)
    .fetch_optional(executor)
    .await
}

/// Whether `task` has recorded a fresh success after `after` (or any fresh success when `after` is
/// `None`). Used under `audit::lock_lapses` so a task that succeeded concurrently is never marked
/// overdue after its recovery.
pub(crate) async fn succeeded_after(
    connection: &mut PgConnection,
    task: &str,
    after: Option<Timestamp>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run h WHERE h.task_name = $1 AND ",
        fresh_success!("h"),
        " AND ",
        succeeded_at!("h"),
        " > COALESCE($2, '-infinity'::timestamptz))"
    ))
    .bind(task)
    .bind(after.map(ToSqlx::to_sqlx))
    .fetch_one(connection)
    .await
}

/// Whether the task has had a [`fresh_success`] within this long.
pub(crate) async fn succeeded_within(pool: &PgPool, task: &str, within: Duration) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run h WHERE h.task_name = $1 AND ",
        succeeded_at!("h"),
        " > now() - $2 AND ",
        fresh_success!("h"),
        ")"
    ))
    .bind(task)
    .bind(interval(within))
    .fetch_one(pool)
    .await
}

/// The columns a worker reads from each finished parent run during link hand-over.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct ParentHandOverRow {
    pub(crate) task_name: String,
    pub(crate) output: Option<serde_json::Value>,
    pub(crate) input_hash: Option<String>,
}

/// Finished parent runs by id, in the link order given, reading only the columns needed to
/// prepare a linked child run.
pub(crate) async fn parents_for_hand_over(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<Vec<ParentHandOverRow>> {
    sqlx::query_as(
        "SELECT r.task_name, r.output, r.input_hash
           FROM unnest($1::uuid[]) WITH ORDINALITY AS p(run_id, position)
           JOIN downbeat.run r ON r.run_id = p.run_id
          WHERE r.finished_at IS NOT NULL
          ORDER BY p.position",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
}
