//! Dated overrides of schedules: what firing, the calendar, the previews and the API read and
//! write in `schedule_override`.

use crate::schedule::plan::ScheduleOverride;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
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

/// The dates to read overrides between to look as far ahead from `after` as the lists do for their
/// next runs ([`crate::schedule::plan::MOST_DAYS_AHEAD`]): a day either side more than that covers
/// every zone's local dates.
pub(crate) fn look_ahead(after: Timestamp) -> (Date, Date) {
    let today = TimeZone::UTC.to_datetime(after).date();
    let from = today.checked_sub(Span::new().days(2)).unwrap_or(Date::MIN);
    let to = today.checked_add(Span::new().days(402)).unwrap_or(Date::MAX);
    (from, to)
}

/// The overrides of these schedules between `from` and `to` inclusive: one bounded statement for
/// all schedules, using the `(schedule, date)` unique index.
pub(crate) async fn in_range(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
    from: Date,
    to: Date,
) -> sqlx::Result<Vec<ScheduleOverride>> {
    let rows = rows_in_range(executor, schedules, from, to).await?;
    Ok(rows.into_iter().map(ScheduleOverride::from).collect())
}

/// As [`in_range`], with who added each and its id.
pub(crate) async fn rows_in_range(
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

/// Saves a date's override for every schedule in `schedules` in one statement, replacing any they
/// had; returns each override's id in the same order as `schedules`.
pub(crate) async fn save_many(
    connection: &mut PgConnection,
    schedules: &[&str],
    date: Date,
    note: &str,
    by: &str,
) -> sqlx::Result<Vec<i64>> {
    if schedules.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar(
        "WITH saved AS (
            INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
            SELECT schedule, $2, $3, $4 FROM unnest($1::text[]) AS schedule
                ON CONFLICT (schedule, date) DO UPDATE SET note = EXCLUDED.note, created_by = EXCLUDED.created_by
            RETURNING schedule, override_id
         )
         SELECT s.override_id
           FROM unnest($1::text[]) WITH ORDINALITY AS wanted(schedule, pos)
           JOIN saved s ON s.schedule = wanted.schedule
          ORDER BY wanted.pos",
    )
    .bind(schedules)
    .bind(date.to_sqlx())
    .bind(note)
    .bind(by)
    .fetch_all(connection)
    .await
}

/// Removes one override, by id; false when there was none to remove.
pub(crate) async fn remove(connection: &mut PgConnection, id: i64) -> sqlx::Result<bool> {
    let removed = sqlx::query("DELETE FROM downbeat.schedule_override WHERE override_id = $1")
        .bind(id)
        .execute(connection)
        .await?;
    Ok(removed.rows_affected() > 0)
}
