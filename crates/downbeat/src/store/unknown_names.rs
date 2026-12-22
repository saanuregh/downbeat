//! The stored pauses, schedule overrides and queued runs that name a task or schedule this build
//! does not have, read once when a server starts, so a task renamed by renaming its function is
//! noticed rather than silently left behind.

use sqlx::PgPool;

use super::{ANSWER_WITHIN, answered};

/// At most this many of each kind are read and listed: names, or overrides.
const MOST_OF_EACH: i64 = 20;

/// Logs one warning listing what [`read`] finds, if anything. A newer build running beside this
/// one during a rolling deploy may have those names, so it is only a warning; a failure to read
/// them is logged too and stops nothing.
pub(crate) async fn warn_about(pool: PgPool, tasks: Vec<String>, schedules: Vec<String>) {
    match answered(ANSWER_WITHIN, read(&pool, &tasks, &schedules)).await {
        Ok(found) if found.is_empty() => {}
        Ok(found) => {
            let listed: Vec<String> = found.iter().map(|(what, name)| format!("{what} {name}")).collect();
            tracing::warn!(
                "the database holds {}, which name tasks or schedules this build does not have. A newer build \
                 running beside this one may have them; otherwise they were renamed or removed and these no longer \
                 apply. A task's name is its function's name unless #[task(name = \"…\")] keeps the old one; a \
                 schedule's is its task's name, then `_` and its label when it has one",
                listed.join(", ")
            );
        }
        Err(error) => {
            tracing::warn!(%error, "could not read which stored pauses, overrides and queued runs name unknown tasks");
        }
    }
}

/// What names a task outside `tasks` or a schedule outside `schedules`, each as what it is and the
/// name: a pause in effect, an override for a date not yet past in any zone, with its id so it can
/// be removed, and a queued run, at most [`MOST_OF_EACH`] of each.
async fn read(pool: &PgPool, tasks: &[String], schedules: &[String]) -> sqlx::Result<Vec<(String, String)>> {
    sqlx::query_as(
        "(SELECT 'a pause of task'::text, name FROM downbeat.pause
           WHERE kind = 'task' AND name <> ALL($1) AND (until IS NULL OR until > now()) ORDER BY name LIMIT $3)
         UNION ALL
         (SELECT 'a pause of schedule', name FROM downbeat.pause
           WHERE kind = 'schedule' AND name <> ALL($2) AND (until IS NULL OR until > now()) ORDER BY name LIMIT $3)
         UNION ALL
         (SELECT 'an override of schedule', format('%s (id %s)', schedule, override_id) FROM downbeat.schedule_override
           WHERE schedule <> ALL($2) AND date >= current_date - 1 ORDER BY schedule, date LIMIT $3)
         UNION ALL
         (SELECT DISTINCT 'a queued run of task', task_name FROM downbeat.run
           WHERE status = 'queued' AND task_name <> ALL($1) ORDER BY 2 LIMIT $3)
         UNION ALL
         (SELECT DISTINCT 'a queued run of schedule', schedule FROM downbeat.run
           WHERE status = 'queued' AND schedule IS NOT NULL AND schedule <> ALL($2) ORDER BY 2 LIMIT $3)",
    )
    .bind(tasks)
    .bind(schedules)
    .bind(MOST_OF_EACH)
    .fetch_all(pool)
    .await
}
