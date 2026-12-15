//! Dated overrides of schedules: what firing, the calendar, the previews and the API read and
//! write in `schedule_override`.

use crate::schedule::plan::ScheduleOverride;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff_sqlx::ToSqlx;
use sqlx::PgConnection;

/// A dated override, as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct OverrideRow {
    pub(crate) override_id: i64,
    pub(crate) schedule: String,
    #[sqlx(try_from = "jiff_sqlx::Date")]
    pub(crate) date: Date,
    pub(crate) note: String,
    pub(crate) created_by: String,
}

impl From<OverrideRow> for ScheduleOverride {
    fn from(row: OverrideRow) -> Self {
        ScheduleOverride { schedule: row.schedule, date: row.date, note: row.note }
    }
}

/// Every override of each of these schedules, by schedule and then date: one statement for all.
pub(crate) async fn of_schedules(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
) -> sqlx::Result<Vec<OverrideRow>> {
    sqlx::query_as("SELECT * FROM downbeat.schedule_override WHERE schedule = ANY($1) ORDER BY schedule, date")
        .bind(schedules)
        .fetch_all(executor)
        .await
}

/// The overrides of these schedules in the 400 days after `after`, as far as the lists look for
/// their next runs ([`crate::schedule::plan::MOST_DAYS_AHEAD`]): one statement for all of them.
pub(crate) async fn in_look_ahead(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    after: Timestamp,
) -> sqlx::Result<Vec<OverrideRow>> {
    // A day either side of the look-ahead covers every zone's local dates.
    sqlx::query_as(
        "SELECT * FROM downbeat.schedule_override
          WHERE schedule = ANY($1) AND date BETWEEN $2::date - 2 AND $2::date + 402",
    )
    .bind(schedules)
    .bind(TimeZone::UTC.to_datetime(after).date().to_sqlx())
    .fetch_all(executor)
    .await
}

/// The overrides of these schedules between `from` and `to` inclusive: one bounded statement for
/// all schedules, using the `(schedule, date)` unique index.
pub(crate) async fn in_range(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    from: Date,
    to: Date,
) -> sqlx::Result<Vec<OverrideRow>> {
    sqlx::query_as(
        "SELECT * FROM downbeat.schedule_override
          WHERE schedule = ANY($1) AND date BETWEEN $2 AND $3
          ORDER BY schedule, date",
    )
    .bind(schedules)
    .bind(from.to_sqlx())
    .bind(to.to_sqlx())
    .fetch_all(executor)
    .await
}

/// The overrides of these schedules on one date.
pub(crate) async fn on_date(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    date: Date,
) -> sqlx::Result<Vec<OverrideRow>> {
    sqlx::query_as("SELECT * FROM downbeat.schedule_override WHERE schedule = ANY($1) AND date = $2")
        .bind(schedules)
        .bind(date.to_sqlx())
        .fetch_all(executor)
        .await
}

/// One page of the overrides of these schedules from 30 days ago on, by date and then schedule,
/// after the `(date, schedule)` cursor; `limit` rows at most.
pub(crate) async fn page(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    date: Option<Date>,
    after: Option<&(Date, String)>,
    limit: i64,
) -> sqlx::Result<Vec<OverrideRow>> {
    sqlx::query_as(
        "SELECT * FROM downbeat.schedule_override
          WHERE date >= (now() - interval '30 days')::date AND schedule = ANY($1)
            AND ($2::date IS NULL OR date = $2) AND ($3::date IS NULL OR (date, schedule) > ($3, $4::text))
          ORDER BY date, schedule LIMIT $5",
    )
    .bind(schedules)
    .bind(date.map(ToSqlx::to_sqlx))
    .bind(after.map(|(date, _)| date.to_sqlx()))
    .bind(after.map(|(_, schedule)| schedule.as_str()))
    .bind(limit)
    .fetch_all(executor)
    .await
}

/// One override, by id.
pub(crate) async fn get(executor: impl sqlx::PgExecutor<'_>, id: i64) -> sqlx::Result<Option<OverrideRow>> {
    sqlx::query_as("SELECT * FROM downbeat.schedule_override WHERE override_id = $1")
        .bind(id)
        .fetch_optional(executor)
        .await
}

/// Saves a schedule's override of a date, replacing any it had; returns its id.
pub(crate) async fn save(
    connection: &mut PgConnection,
    schedule: &str,
    date: Date,
    note: &str,
    by: &str,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by) VALUES ($1, $2, $3, $4)
             ON CONFLICT (schedule, date) DO UPDATE SET note = EXCLUDED.note, created_by = EXCLUDED.created_by
             RETURNING override_id",
    )
    .bind(schedule)
    .bind(date.to_sqlx())
    .bind(note)
    .bind(by)
    .fetch_one(connection)
    .await
}

/// Removes one override, by id.
pub(crate) async fn remove(connection: &mut PgConnection, id: i64) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM downbeat.schedule_override WHERE override_id = $1").bind(id).execute(connection).await?;
    Ok(())
}
