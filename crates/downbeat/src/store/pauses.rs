//! Pauses: every statement that reads or writes `pause`, and the one rule for when a pause is in
//! force.

use chrono::{DateTime, Utc};
use downbeat_api::types::{PauseKind, PauseView};
use downbeat_api::with_defaults;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

/// A pause is in force until its `until`, which may be none. Pruning removes ended pauses only
/// hourly, so every statement that reads pauses tests this. The argument is the table's alias with
/// its dot (`"p."`), or `""`. A macro, not a constant, so each statement stays one literal text.
macro_rules! pause_active {
    ($alias:literal) => {
        concat!("(", $alias, "until IS NULL OR ", $alias, "until > now())")
    };
}
pub(crate) use pause_active;

/// A pause, as stored.
#[derive(Debug, Clone)]
pub(crate) struct PauseRow {
    pub(crate) kind: PauseKind,
    pub(crate) name: String,
    pub(crate) paused_by: String,
    pub(crate) note: String,
    pub(crate) until: Option<DateTime<Utc>>,
    pub(crate) created_at: DateTime<Utc>,
}

impl PauseRow {
    pub(crate) fn into_view(self) -> PauseView {
        with_defaults!(PauseView {
            paused_by: self.paused_by,
            note: self.note,
            until: self.until,
            paused_at: self.created_at
        })
    }
}

impl sqlx::FromRow<'_, PgRow> for PauseRow {
    fn from_row(row: &PgRow) -> sqlx::Result<Self> {
        let word: String = row.try_get("kind")?;
        // The table's check allows only these words.
        let kind = match word.as_str() {
            "schedule" => PauseKind::Schedule,
            "job" => PauseKind::Job,
            "queue" => PauseKind::Queue,
            "all" => PauseKind::All,
            _ => {
                return Err(sqlx::Error::ColumnDecode {
                    index: "kind".to_owned(),
                    source: format!("the database holds a pause of an unknown kind {word}").into(),
                });
            }
        };
        Ok(PauseRow {
            kind,
            name: row.try_get("name")?,
            paused_by: row.try_get("paused_by")?,
            note: row.try_get("note")?,
            until: row.try_get("until")?,
            created_at: row.try_get("created_at")?,
        })
    }
}

/// The pauses in force among these kinds and names, in one statement.
pub(crate) async fn active_among(
    executor: impl sqlx::PgExecutor<'_>,
    asked: &[(PauseKind, String)],
) -> sqlx::Result<Vec<PauseRow>> {
    let (kinds, names): (Vec<&str>, Vec<&str>) =
        asked.iter().map(|(kind, name)| (kind.as_str(), name.as_str())).unzip();
    sqlx::query_as(concat!(
        "SELECT kind, name, paused_by, note, until, created_at FROM downbeat.pause
          WHERE (kind, name) IN (SELECT * FROM unnest($1::text[], $2::text[]))
            AND ",
        pause_active!("")
    ))
    .bind(&kinds)
    .bind(&names)
    .fetch_all(executor)
    .await
}

/// One page of the pauses in force, by kind and then name, after the `(kind, name)` cursor;
/// `limit` rows at most.
pub(crate) async fn active_page(
    executor: impl sqlx::PgExecutor<'_>,
    after: Option<(&str, &str)>,
    limit: i64,
) -> sqlx::Result<Vec<PauseRow>> {
    sqlx::query_as(concat!(
        "SELECT kind, name, paused_by, note, until, created_at FROM downbeat.pause
          WHERE ",
        pause_active!(""),
        "
            AND ($1::text IS NULL OR (kind, name) > ($1, $2::text))
          ORDER BY kind, name LIMIT $3"
    ))
    .bind(after.map(|(kind, _)| kind))
    .bind(after.map(|(_, name)| name))
    .bind(limit)
    .fetch_all(executor)
    .await
}

/// Whether a pause of this schedule is in force now.
pub(crate) async fn schedule_paused(executor: impl sqlx::PgExecutor<'_>, schedule: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.pause WHERE kind = 'schedule' AND name = $1 AND ",
        pause_active!(""),
        ")"
    ))
    .bind(schedule)
    .fetch_one(executor)
    .await
}

/// Which of these schedules a pause holds now: one statement for all.
pub(crate) async fn schedules_paused(
    executor: impl sqlx::PgExecutor<'_>,
    schedules: &[&str],
) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(concat!(
        "SELECT name FROM downbeat.pause WHERE kind = 'schedule' AND name = ANY($1) AND ",
        pause_active!(""),
    ))
    .bind(schedules)
    .fetch_all(executor)
    .await
}

/// Whether this pause is in force now.
pub(crate) async fn is_active(executor: impl sqlx::PgExecutor<'_>, kind: PauseKind, name: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.pause WHERE kind = $1 AND name = $2 AND ",
        pause_active!(""),
        ")"
    ))
    .bind(kind.as_str())
    .bind(name)
    .fetch_one(executor)
    .await
}

/// Pauses one target, replacing any pause it had.
pub(crate) async fn pause(
    connection: &mut PgConnection,
    kind: PauseKind,
    name: &str,
    until: Option<DateTime<Utc>>,
    by: &str,
    note: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, until, paused_by, note) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (kind, name) DO UPDATE SET until = EXCLUDED.until, paused_by = EXCLUDED.paused_by, note = EXCLUDED.note, created_at = now()",
    )
    .bind(kind.as_str())
    .bind(name)
    .bind(until)
    .bind(by)
    .bind(note)
    .execute(connection)
    .await?;
    Ok(())
}

/// Ends a pause in force; false when there was none. A pause whose end time has passed no longer
/// holds anything, so it cannot be resumed.
pub(crate) async fn resume(connection: &mut PgConnection, kind: PauseKind, name: &str) -> sqlx::Result<bool> {
    let removed =
        sqlx::query(concat!("DELETE FROM downbeat.pause WHERE kind = $1 AND name = $2 AND ", pause_active!("")))
            .bind(kind.as_str())
            .bind(name)
            .execute(connection)
            .await?;
    Ok(removed.rows_affected() != 0)
}
