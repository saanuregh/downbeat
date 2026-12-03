//! Pruning works through any number of old chains in one pass, and removes the other rows that
//! expire. Needs the throwaway Postgres cluster `mise-tasks/test-rust` starts.

use downbeat_e2e::definition;
use sqlx::PgPool;

use crate::support::Database;

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn one_pass_removes_more_old_chains_than_one_batch_holds() {
    let pool = Database::fresh().await.pool;
    // Pruning deletes 500 chains per statement; 1,201 needs three statements in the same pass.
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_job, started_at)
         SELECT gen_random_uuid(), 'echoes', 'echo', now() - interval '10 years'
           FROM generate_series(1, 1201)",
    )
    .execute(&pool)
    .await
    .unwrap();

    downbeat::measure::prune(&pool, definition()).await.unwrap();

    assert_eq!(count(&pool, "SELECT count(*) FROM downbeat.chain").await, 0);
}

#[tokio::test]
async fn pruning_removes_expired_keys_tokens_overrides_audit_rows_pauses_and_workers() {
    let pool = Database::fresh().await.pool;
    for statement in [
        "INSERT INTO downbeat.idempotency (actor, job_name, key, run_id, created_at) VALUES
            ('local/local', 'echo', 'old', gen_random_uuid(), now() - interval '8 days'),
            ('local/local', 'echo', 'recent', gen_random_uuid(), now() - interval '6 days')",
        "INSERT INTO downbeat.schedule_override (schedule, date, change, note, created_by) VALUES
            ('old', (now() - interval '40 days')::date, 'off', 'gone', 'test'),
            ('recent', (now() - interval '10 days')::date, 'off', 'kept', 'test')",
        "WITH a AS (
             INSERT INTO downbeat.audit (at, actor, action) VALUES
                (now() - interval '13 months', 'old delivered', 'test'),
                (now() - interval '13 months', 'old undelivered', 'test'),
                (now() - interval '11 months', 'recent delivered', 'test')
             RETURNING audit_id, actor)
         INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a WHERE actor = 'old undelivered'",
        "INSERT INTO downbeat.pause (kind, name, until, paused_by, note) VALUES
            ('job', 'ended', now() - interval '1 minute', 'test', 'over'),
            ('job', 'later', now() + interval '1 day', 'test', 'still on'),
            ('job', 'until_resumed', NULL, 'test', 'still on')",
        "INSERT INTO downbeat.worker (worker_id, build, last_seen_at) VALUES
            ('gone', 'test', now() - interval '25 hours'),
            ('seen', 'test', now() - interval '1 hour')",
        "INSERT INTO downbeat.used_token (caller, jti, expires_at) VALUES
            ('console', 'expired', now() - interval '1 second'),
            ('console', 'live', now() + interval '1 minute')",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }

    downbeat::measure::prune(&pool, definition()).await.unwrap();

    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM downbeat.idempotency").fetch_all(&pool).await.unwrap();
    assert_eq!(keys, ["recent"], "idempotency keys go after seven days");
    let overrides: Vec<String> =
        sqlx::query_scalar("SELECT schedule FROM downbeat.schedule_override").fetch_all(&pool).await.unwrap();
    assert_eq!(overrides, ["recent"], "overrides go 30 days after their date");
    let mut audit: Vec<String> =
        sqlx::query_scalar("SELECT actor FROM downbeat.audit WHERE action = 'test'").fetch_all(&pool).await.unwrap();
    audit.sort();
    assert_eq!(audit, ["old undelivered", "recent delivered"], "delivered audit rows go after a year");
    let mut pauses: Vec<String> = sqlx::query_scalar("SELECT name FROM downbeat.pause").fetch_all(&pool).await.unwrap();
    pauses.sort();
    assert_eq!(pauses, ["later", "until_resumed"], "pauses that have ended go");
    let workers: Vec<String> =
        sqlx::query_scalar("SELECT worker_id FROM downbeat.worker").fetch_all(&pool).await.unwrap();
    assert_eq!(workers, ["seen"], "workers unseen for a day go");
    let tokens: Vec<String> = sqlx::query_scalar("SELECT jti FROM downbeat.used_token").fetch_all(&pool).await.unwrap();
    assert_eq!(tokens, ["live"], "used tokens go once they expire");
}

#[tokio::test]
async fn pruning_removes_old_finished_backfills_and_keeps_running_ones() {
    let pool = Database::fresh().await.pool;
    sqlx::query(
        "INSERT INTO downbeat.backfill (job_name, from_date, to_date, reached, state, created_by, created_at) VALUES
            ('echo', '2026-01-01', '2026-01-02', '2026-01-03', 'done', 'test', now() - interval '31 days'),
            ('echo', '2026-01-01', '2026-01-02', '2026-01-01', 'running', 'test', now() - interval '31 days')",
    )
    .execute(&pool)
    .await
    .unwrap();

    downbeat::measure::prune(&pool, definition()).await.unwrap();

    let states: Vec<String> = sqlx::query_scalar("SELECT state FROM downbeat.backfill").fetch_all(&pool).await.unwrap();
    assert_eq!(states, ["running"], "a finished backfill goes after 30 days; a running one stays");
}
