//! Firing schedules one engine step at a time against a real database, with no app running: a test
//! moves a schedule's watermark into the past to stand for missed time, then fires once.

use std::collections::BTreeMap;

use downbeat::measure;
use downbeat::rpc::methods;
use downbeat::rpc::types::{
    CalendarEntry, OutcomeCount, PageRequest, RunStatus, RunSummary, ScheduleDay, ScheduleDayState,
};
use downbeat_e2e::{AppState, ScheduleGroup, definition_for};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use jiff_sqlx::ToSqlx;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::rpc::Rpc;
use super::{Database, utc_date};

/// The test product with the schedules that fire all day, among them the three midnight schedules
/// of `has_a_schedule_window`, which share its one kind of work for a date.
pub fn firing() -> downbeat::Definition<AppState> {
    definition_for(ScheduleGroup::Firing)
}

/// A fresh database with this group's schedules registered.
pub async fn registered(group: ScheduleGroup) -> Database {
    let database = Database::fresh().await;
    register(&database.pool, group).await;
    database
}

pub async fn register(pool: &PgPool, group: ScheduleGroup) {
    measure::register_schedules(pool, definition_for(group)).await.unwrap();
}

pub async fn fire(pool: &PgPool, group: ScheduleGroup) {
    measure::fire_due_schedules(pool, definition_for(group)).await.unwrap();
}

/// Makes only these schedules due, each with this watermark.
pub async fn due_only(pool: &PgPool, schedules: &[&str], watermark: Timestamp) {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> ALL($1)")
        .bind(schedules)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $2 WHERE schedule = ANY($1)")
        .bind(schedules)
        .bind(watermark.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
}

/// This many minutes ago, to the whole second. The definition's zone is UTC.
pub fn ago(minutes: i64) -> Timestamp {
    let at = Timestamp::now() - SignedDuration::from_mins(minutes);
    Timestamp::from_second(at.as_second()).unwrap()
}

/// The latest ten-minute mark, the latest occurrence of the schedules that fire every ten
/// minutes. Waits briefly only when now is within a few seconds of a mark, so a test that fires
/// soon after sees the same latest occurrence.
pub async fn latest_mark() -> Timestamp {
    let now = Timestamp::now();
    let dt = TimeZone::UTC.to_datetime(now);
    let into = i64::from(dt.minute() % 10) * 60 + i64::from(dt.second());
    if !(2..=595).contains(&into) {
        let wait = u64::try_from((602 - into).rem_euclid(600)).unwrap().max(1);
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
    let now = Timestamp::now();
    let dt = TimeZone::UTC.to_datetime(now);
    let into = i64::from(dt.minute() % 10) * 60 + i64::from(dt.second());
    Timestamp::from_second(now.as_second() - into).unwrap()
}

/// Turns a schedule off on these dates, straight into the override table.
pub async fn turn_off(pool: &PgPool, schedule: &str, dates: &[Date]) {
    for date in dates {
        sqlx::query(
            "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
             VALUES ($1, $2, 'test', 'test') ON CONFLICT DO NOTHING",
        )
        .bind(schedule)
        .bind(date.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
    }
}

/// The `due_at` and `expires_at` of each run a schedule created, in order.
pub async fn runs(pool: &PgPool, schedule: &str) -> Vec<(Timestamp, Option<Timestamp>)> {
    let rows: Vec<(jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>)> = sqlx::query_as(
        "SELECT due_at, expires_at FROM downbeat.run WHERE finished_at IS NULL AND schedule = $1 ORDER BY due_at",
    )
    .bind(schedule)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(due_at, expires_at)| (due_at.to_jiff(), expires_at.map(jiff_sqlx::Timestamp::to_jiff)))
        .collect()
}

/// The details of the events of this kind recorded for a schedule.
pub async fn events(pool: &PgPool, schedule: &str, event: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT detail FROM downbeat.audit WHERE action = 'event' AND schedule = $1 AND detail->>'event' = $2 ORDER BY audit_id",
    )
    .bind(schedule)
    .bind(event)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// A column of the schedule's state, in seconds after the database's now; `None` when null.
pub async fn seconds_from_now(pool: &PgPool, schedule: &str, column: &str) -> Option<f64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT extract(epoch FROM {column} - now())::float8 FROM downbeat.schedule_state WHERE schedule = $1"
    )))
    .bind(schedule)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub async fn state(pool: &PgPool, schedule: &str) -> (Timestamp, Option<Timestamp>) {
    let (watermark, next_due_at): (jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>) =
        sqlx::query_as("SELECT watermark, next_due_at FROM downbeat.schedule_state WHERE schedule = $1")
            .bind(schedule)
            .fetch_one(pool)
            .await
            .unwrap();
    (watermark.to_jiff(), next_due_at.map(jiff_sqlx::Timestamp::to_jiff))
}

pub fn close_to(seconds: Option<f64>, expected: f64) -> bool {
    seconds.is_some_and(|seconds| (seconds - expected).abs() < 3.0)
}

/// Makes only these schedules due, as if they had missed the last day, so the next firing makes
/// or joins today's midnight run.
pub async fn due_today(pool: &PgPool, schedules: &[&str]) {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> ALL($1)")
        .bind(schedules)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '1 day'
          WHERE schedule = ANY($1)",
    )
    .bind(schedules)
    .execute(pool)
    .await
    .unwrap();
}

/// Fires only `schedule` of the `Firing` group, for today's midnight occurrence.
pub async fn fire_today(pool: &PgPool, schedule: &str) {
    due_today(pool, &[schedule]).await;
    fire(pool, ScheduleGroup::Firing).await;
}

/// The run the calendar shows for `schedule`'s occurrence at `at`, on its UTC date.
pub async fn calendar_run(rpc: &Rpc, schedule: &str, at: Timestamp) -> RunSummary {
    let page = rpc
        .call(methods::CalendarOccurrences {
            date: Some(utc_date(at)),
            schedule: Some(schedule.to_owned()),
            from: Some(at),
            page: PageRequest::new().limit(1),
        })
        .await;
    let entry = page.items.first().filter(|entry| entry.at == at);
    entry.and_then(|entry| entry.run.clone()).unwrap_or_else(|| panic!("{schedule} at {at}: {page:?}"))
}

/// Every occurrence on `date`, or only `schedule`'s, read page by page.
pub async fn occurrences(rpc: &Rpc, date: Date, schedule: Option<&str>) -> Vec<CalendarEntry> {
    let mut entries = Vec::new();
    let mut cursor = None;
    loop {
        let page = rpc
            .call(methods::CalendarOccurrences {
                date: Some(date),
                schedule: schedule.map(str::to_owned),
                from: None,
                page: PageRequest { limit: Some(200), cursor },
            })
            .await;
        entries.extend(page.items);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return entries,
        }
    }
}

/// Each schedule's day on `date`, read page by page.
pub async fn schedule_days(rpc: &Rpc, date: Date, limit: u32) -> Vec<ScheduleDay> {
    let mut days = Vec::new();
    let mut cursor = None;
    loop {
        let page = rpc
            .call(methods::CalendarSchedules { date: Some(date), page: PageRequest { limit: Some(limit), cursor } })
            .await;
        assert_eq!(page.date, date);
        days.extend(page.items);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return days,
        }
    }
}

/// Checks that `calendar.schedules` counts each of these schedules' occurrences on `date` as
/// `calendar.occurrences` lists them: how many, the first and last, one count per status, the
/// latest outcome, and those with none split at the server's now into no run and upcoming. What
/// the schedules became must not change while it reads.
pub async fn assert_each_day_tallies_its_occurrences(rpc: &Rpc, date: Date, schedules: &[&str]) {
    let before = Timestamp::now();
    let days = schedule_days(rpc, date, 200).await;
    let after = Timestamp::now();
    for name in schedules {
        let day = days.iter().find(|day| day.schedule == *name).unwrap_or_else(|| panic!("{name}: {days:?}"));
        let ScheduleDayState::Runs {
            occurrences: count,
            first,
            last,
            outcomes,
            no_run,
            upcoming,
            latest,
            latest_retried_by,
        } = &day.day
        else {
            panic!("{name} fires on {date}: {day:?}")
        };
        let entries = occurrences(rpc, date, Some(name)).await;
        let times: Vec<Timestamp> = entries.iter().map(|entry| entry.at).collect();
        assert_eq!(
            (usize::try_from(*count).unwrap(), Some(first), Some(last)),
            (entries.len(), times.first(), times.last()),
            "{name}"
        );
        let mut tally: BTreeMap<RunStatus, u32> = BTreeMap::new();
        for run in entries.iter().filter_map(|entry| entry.run.as_ref()) {
            *tally.entry(run.status).or_default() += 1;
        }
        let tally: Vec<OutcomeCount> =
            tally.into_iter().map(|(status, count)| OutcomeCount { status, count }).collect();
        assert_eq!(outcomes, &tally, "{name}: one count per status, in the statuses' order");
        let none: Vec<Timestamp> = entries.iter().filter(|entry| entry.run.is_none()).map(|entry| entry.at).collect();
        assert_eq!(usize::try_from(no_run + upcoming).unwrap(), none.len(), "{name}: {day:?}");
        let surely_past = none.iter().filter(|at| **at <= before).count();
        let maybe_past = none.iter().filter(|at| **at <= after).count();
        let no_run = usize::try_from(*no_run).unwrap();
        assert!((surely_past..=maybe_past).contains(&no_run), "{name}: {no_run} not in {surely_past}..={maybe_past}");
        let newest = entries.iter().rev().find(|entry| entry.run.is_some());
        let newest = newest.map_or((None, None), |entry| (entry.run.as_ref(), entry.retried_by.as_ref()));
        assert_eq!((latest.as_ref(), latest_retried_by.as_ref()), newest, "{name}: the latest with an outcome");
    }
}

/// Puts a run of `task` that `schedule` started for its occurrence at `due_at` straight into the table, in a
/// chain of its own: queued, or with a finished status, made when it was due. Answers its id.
pub async fn seed_occurrence(pool: &PgPool, schedule: &str, task: &str, due_at: Timestamp, status: RunStatus) -> Uuid {
    sqlx::query_scalar(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
                    VALUES (gen_random_uuid(), 'clock', $2) RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, task_name, queue, due_at, started_by, schedule, chain_id, for_date,
                                   created_at, status, reason, started_at, finished_at)
         SELECT gen_random_uuid(), $2, 'default', $3, 'schedule', $1, chain_id, ($3 AT TIME ZONE 'UTC')::date,
                $3, $4, CASE WHEN $4 <> 'queued' THEN initcap($4) || '.' END,
                CASE WHEN $4 <> 'queued' THEN $3 END, CASE WHEN $4 <> 'queued' THEN $3 + interval '1 minute' END
           FROM c
         RETURNING run_id",
    )
    .bind(schedule)
    .bind(task)
    .bind(due_at.to_sqlx())
    .bind(status.as_str())
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Puts a finished run of `task` straight into the chain of the run `after`, as a link would have started it.
pub async fn seed_follow_on(pool: &PgPool, after: Uuid, task: &str, status: RunStatus) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO downbeat.run (run_id, task_name, queue, due_at, started_by, chain_id, parents, for_date,
                                   status, reason, started_at, finished_at)
         SELECT gen_random_uuid(), $2, queue, finished_at, 'link', chain_id, ARRAY[run_id], for_date,
                $3, initcap($3) || '.', finished_at, finished_at + interval '1 minute'
           FROM downbeat.run WHERE run_id = $1
         RETURNING run_id",
    )
    .bind(after)
    .bind(task)
    .bind(status.as_str())
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Puts a run straight into the chain of the run `of`, of the same task and an hour after it was created: a
/// retry `actor` made, queued or with a finished status. Answers its id.
pub async fn seed_retry(pool: &PgPool, of: Uuid, actor: &str, status: RunStatus) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO downbeat.run (run_id, task_name, queue, due_at, started_by, actor, chain_id, for_date,
                                   status, reason, created_at, started_at, finished_at)
         SELECT gen_random_uuid(), task_name, queue, at, 'person', $2, chain_id, for_date,
                $3, CASE WHEN $3 <> 'queued' THEN initcap($3) || '.' END, at,
                CASE WHEN $3 <> 'queued' THEN at END, CASE WHEN $3 <> 'queued' THEN at + interval '1 minute' END
           FROM (SELECT *, created_at + interval '1 hour' AS at FROM downbeat.run WHERE run_id = $1) retried
         RETURNING run_id",
    )
    .bind(of)
    .bind(actor)
    .bind(status.as_str())
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A finished run of `task` that no schedule started, to put straight into the table with [`seed_start`].
#[derive(Clone, Copy)]
pub struct Start<'a> {
    pub task: &'a str,
    /// The schedule it was a Run now of.
    pub schedule: Option<&'a str>,
    /// `person` or `client`.
    pub by: &'a str,
    pub dry_run: bool,
    pub status: RunStatus,
}

/// Puts this run, made at `at` and finished a minute later, into a chain of its own. Answers its id.
pub async fn seed_start(pool: &PgPool, start: Start<'_>, at: Timestamp) -> Uuid {
    sqlx::query_scalar(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
                    VALUES (gen_random_uuid(), 'clock', $1) RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, task_name, queue, due_at, started_by, actor, schedule, dry_run, chain_id,
                                   for_date, status, reason, created_at, started_at, finished_at)
         SELECT gen_random_uuid(), $1, 'default', $2, $3, 'asha@example.com', $4, $5, chain_id,
                ($2 AT TIME ZONE 'UTC')::date, $6, initcap($6) || '.', $2, $2, $2 + interval '1 minute'
           FROM c
         RETURNING run_id",
    )
    .bind(start.task)
    .bind(at.to_sqlx())
    .bind(start.by)
    .bind(start.schedule)
    .bind(start.dry_run)
    .bind(start.status.as_str())
    .fetch_one(pool)
    .await
    .unwrap()
}
