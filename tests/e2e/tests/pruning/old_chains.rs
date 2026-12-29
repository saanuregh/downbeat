//! Pruning removes old history a whole chain at a time, in any role, in batches, and never a chain
//! that is still in use; it removes the other rows that expire too.

use crate::support;

use super::chains;

use downbeat::measure;
use downbeat_e2e::{definition, *};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use support::rpc::{fresh_local_rpc, input};
use support::{
    ALL_DELIVERED, App, Database, SOON, age_ended_runs, age_every_chain, chain_of, eventually, finished,
    finished_chain, started_app, until_run,
};
use uuid::Uuid;

#[tokio::test]
async fn old_chains_go_unless_they_are_unfinished_awaiting_a_callback_or_a_latest_success() {
    let (database, client, app) = started_app().await;

    let mut echoes = Vec::new();
    for text in ["first", "second", "latest"] {
        let run = client.start(echo, Text { text: text.into() }).await.unwrap();
        finished(&database.pool, run.run_id(), SOON).await;
        echoes.push(run.run_id());
    }
    let waiting = client.start(waits_for_file, Text { text: "/nonexistent/downbeat-test".into() }).await.unwrap();
    until_run(&database.pool, waiting.run_id(), "calls > 0").await;
    eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)", SOON).await;
    app.stop();

    let [first, second, latest, unfinished] = [
        chain_of(&database, echoes[0]).await,
        chain_of(&database, echoes[1]).await,
        chain_of(&database, echoes[2]).await,
        chain_of(&database, waiting.run_id()).await,
    ];

    // Everything is far past its retention; the second echo's callback has not been delivered.
    age_every_chain(&database).await;
    sqlx::query(
        "INSERT INTO downbeat.run_delivery (run_id, deliver_after) VALUES ($1, now() + interval '1 day')
         ON CONFLICT (run_id) DO UPDATE SET deliver_after = excluded.deliver_after",
    )
    .bind(echoes[1])
    .execute(&database.pool)
    .await
    .unwrap();

    downbeat::measure::prune(&database.pool, definition()).await.unwrap();

    let kept: Vec<Uuid> =
        sqlx::query_scalar("SELECT chain_id FROM downbeat.chain").fetch_all(&database.pool).await.unwrap();
    assert!(!kept.contains(&first), "an old, finished, delivered chain goes");
    assert!(kept.contains(&second), "a chain awaiting its callback stays");
    assert!(kept.contains(&latest), "a chain holding the task's latest success stays");
    assert!(kept.contains(&unfinished), "a chain with an unfinished run stays");
    let first_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL AND chain_id = $1")
            .bind(first)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(first_rows, 0, "a pruned chain's history goes with it");
}

// The latest success is dated by when it was marked, if later.
#[tokio::test]
async fn the_latest_success_kept_is_the_one_overdue_checks_read() {
    let database = Database::fresh().await;
    let marked = finished_chain(&database.pool, "basics", "echo", &[2], false).await;
    let older = finished_chain(&database.pool, "basics", "echo", &[1], false).await;
    sqlx::query(
        "UPDATE downbeat.run SET marked_by = 'alice', marked_at = now() + interval '1 minute' WHERE chain_id = $1",
    )
    .bind(marked)
    .execute(&database.pool)
    .await
    .unwrap();
    age_every_chain(&database).await;

    downbeat::measure::prune(&database.pool, definition()).await.unwrap();

    let kept: Vec<Uuid> =
        sqlx::query_scalar("SELECT chain_id FROM downbeat.chain").fetch_all(&database.pool).await.unwrap();
    assert!(kept.contains(&marked), "the success marked last stays");
    assert!(!kept.contains(&older), "an older success goes");
}

#[tokio::test]
async fn a_dry_run_that_ended_last_does_not_replace_the_latest_success() {
    let database = Database::fresh().await;
    let real = finished_chain(&database.pool, "basics", "echo", &[2], false).await;
    let dry = finished_chain(&database.pool, "basics", "echo", &[1], false).await;
    sqlx::query("UPDATE downbeat.run SET dry_run = true WHERE chain_id = $1")
        .bind(dry)
        .execute(&database.pool)
        .await
        .unwrap();
    age_every_chain(&database).await;

    downbeat::measure::prune(&database.pool, definition()).await.unwrap();

    let kept: Vec<Uuid> =
        sqlx::query_scalar("SELECT chain_id FROM downbeat.chain").fetch_all(&database.pool).await.unwrap();
    assert!(kept.contains(&real), "the last real success stays");
    assert!(!kept.contains(&dry), "the dry run goes");
}

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn pruning_removes_expired_keys_overrides_audit_rows_pauses_and_workers() {
    let database = Database::fresh().await;
    let pool = database.pool.clone();
    for statement in [
        "INSERT INTO downbeat.idempotency (actor, task_name, key, run_id, request_hash, created_at) VALUES
            ('local/local', 'echo', 'old', gen_random_uuid(), 'h', now() - interval '8 days'),
            ('local/local', 'echo', 'recent', gen_random_uuid(), 'h', now() - interval '6 days')",
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by) VALUES
            ('old', (now() - interval '40 days')::date, 'gone', 'test'),
            ('recent', (now() - interval '10 days')::date, 'kept', 'test')",
        "WITH a AS (
             INSERT INTO downbeat.audit (at, actor, action) VALUES
                (now() - interval '13 months', 'old delivered', 'test'),
                (now() - interval '13 months', 'old undelivered', 'test'),
                (now() - interval '11 months', 'recent delivered', 'test')
             RETURNING audit_id, actor)
         INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a WHERE actor = 'old undelivered'",
        "INSERT INTO downbeat.pause (kind, name, until, paused_by, note) VALUES
            ('task', 'ended', now() - interval '1 minute', 'test', 'over'),
            ('task', 'later', now() + interval '1 day', 'test', 'still on'),
            ('task', 'until_resumed', NULL, 'test', 'still on')",
        "INSERT INTO downbeat.worker (worker_id, build, last_seen_at) VALUES
            ('gone', 'test', now() - interval '25 hours'),
            ('seen', 'test', now() - interval '1 hour')",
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
}

#[tokio::test]
async fn pruning_removes_old_finished_backfills_and_keeps_running_ones() {
    let database = Database::fresh().await;
    let pool = database.pool.clone();
    sqlx::query(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, state, created_by, created_at) VALUES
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

// A backfill counts how its dates came out from its chains when it ends, and what a person does to one of
// them later goes by the choices the backfill holds.
#[tokio::test]
async fn a_running_backfill_keeps_its_chains_and_an_ended_one_stays_as_long_as_they_do() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let backfill: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, created_by)
         VALUES ('keeps_three', '2026-01-01', '2026-01-31', '2026-01-06', 'test') RETURNING backfill_id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    for minutes in 1..=5 {
        finished_chain(pool, "chain_rules", "keeps_three", &[minutes], false).await;
    }
    sqlx::query("UPDATE downbeat.chain SET backfill_id = $1").bind(backfill).execute(pool).await.unwrap();

    measure::prune(pool, definition()).await.unwrap();
    assert_eq!(chains(pool).await.len(), 5);

    let ended = "UPDATE downbeat.backfill SET state = 'done', created_at = now() - interval '31 days'";
    sqlx::query(ended).execute(pool).await.unwrap();
    measure::prune(pool, definition()).await.unwrap();
    assert_eq!(chains(pool).await.len(), 3, "once it has ended, they go as any other");
    let backfills = "SELECT count(*) FROM downbeat.backfill";
    assert_eq!(count(pool, backfills).await, 1, "a retry of what is left still needs it");

    age_every_chain(&database).await;
    measure::prune(pool, definition()).await.unwrap();
    assert_eq!((chains(pool).await.len(), count(pool, backfills).await), (0, 0), "it goes with the last of them");
}

// Pruning removes chains in statements of at most 500.
#[tokio::test]
async fn pruning_deletes_at_most_five_hundred_chains_per_statement() {
    let database = Database::fresh().await;
    for statement in [
        "CREATE TABLE public.chain_deletes (removed bigint)",
        "CREATE FUNCTION public.count_chain_deletes() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO public.chain_deletes SELECT count(*) FROM gone;
             RETURN NULL;
         END $$",
        "CREATE TRIGGER count_chain_deletes AFTER DELETE ON downbeat.chain
             REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION public.count_chain_deletes()",
        // Chains of `echo` started ten years ago, with nothing in them: every one may go.
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
         SELECT gen_random_uuid(), 'basics', 'echo', now() - interval '10 years'
           FROM generate_series(1, 1201)",
    ] {
        sqlx::query(statement).execute(&database.pool).await.unwrap();
    }

    measure::prune(&database.pool, definition()).await.unwrap();

    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.chain").fetch_one(&database.pool).await.unwrap();
    assert_eq!(left, 0, "every old chain went");
    let mut removed: Vec<i64> = sqlx::query_scalar("SELECT removed FROM public.chain_deletes WHERE removed > 0")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    removed.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(removed, [500, 500, 201], "chains removed by each statement");
}

// Pruning runs in every role; its first pass runs at start.
#[tokio::test]
async fn an_app_with_only_the_worker_role_prunes() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let old = finished_chain(pool, "basics", "echo", &[60 * 24 * 365], false).await;
    let latest = finished_chain(pool, "basics", "echo", &[1], false).await;

    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    eventually(pool, &format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.chain WHERE chain_id = '{old}')"), SOON).await;
    assert!(chains(pool).await.contains(&latest));
}

#[tokio::test]
async fn pruning_deletes_auxiliary_tables_in_bounded_batches_and_skips_locked_rows() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    for statement in [
        "CREATE TABLE public.idempotency_deletes (removed bigint)",
        "CREATE FUNCTION public.count_idempotency_deletes() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO public.idempotency_deletes SELECT count(*) FROM gone;
             RETURN NULL;
         END $$",
        "CREATE TRIGGER count_idempotency_deletes AFTER DELETE ON downbeat.idempotency
             REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION public.count_idempotency_deletes()",
        "INSERT INTO downbeat.idempotency (actor, task_name, key, run_id, request_hash, created_at)
         SELECT 'local/local', 'echo', 'k-' || n, gen_random_uuid(), 'h', now() - interval '8 days'
           FROM generate_series(1, 5200) AS n",
        "INSERT INTO downbeat.occurrence_without_run (schedule, due_at, run_id, recorded_at, skipped_because) VALUES
            ('s', now() - interval '3 days', gen_random_uuid(), now() - interval '3 days', 'joined'),
            ('s', now() - interval '1 hour', gen_random_uuid(), now() - interval '1 hour', 'joined')",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }

    // Hold a row lock on one expired idempotency key so pruning must skip it without blocking.
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.idempotency WHERE key = 'k-1' FOR UPDATE").execute(&mut *holder).await.unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(5), measure::prune(pool, definition()))
        .await
        .expect("pruning must skip locked auxiliary rows without blocking")
        .unwrap();

    let remaining_keys: Vec<String> =
        sqlx::query_scalar("SELECT key FROM downbeat.idempotency").fetch_all(pool).await.unwrap();
    assert_eq!(remaining_keys, ["k-1"], "only the locked row remains");
    let mut removed: Vec<i64> = sqlx::query_scalar("SELECT removed FROM public.idempotency_deletes WHERE removed > 0")
        .fetch_all(pool)
        .await
        .unwrap();
    removed.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(removed, [5000, 199], "expired auxiliary rows are deleted in batches of at most 5,000");

    let occurrences: i64 = count(pool, "SELECT count(*) FROM downbeat.occurrence_without_run").await;
    assert_eq!(occurrences, 1, "expired occurrence_without_run rows go while recent ones stay");

    holder.rollback().await.unwrap();
    measure::prune(pool, definition()).await.unwrap();
    assert_eq!(count(pool, "SELECT count(*) FROM downbeat.idempotency").await, 0);
}

/// The chains of a task no build has any more go after 90 days, all but its latest success.
#[tokio::test]
async fn old_chains_of_a_removed_task_are_pruned() {
    const DAY: i64 = 24 * 60;
    let database = Database::fresh().await;
    let pool = &database.pool;
    let old = finished_chain(pool, "gone", "renamed_away", &[200 * DAY], false).await;
    let recent = finished_chain(pool, "gone", "renamed_away", &[60 * DAY], false).await;
    let latest = finished_chain(pool, "gone", "renamed_away", &[50 * DAY], false).await;

    measure::prune(pool, definition()).await.unwrap();

    let mut kept = chains(pool).await;
    kept.sort();
    let mut expected = vec![recent, latest];
    expected.sort();
    assert_eq!(kept, expected, "only the 200-day-old chain {old} goes");
}

/// A backfill's success is not the latest success that pruning keeps for `expect_success_every`.
#[tokio::test]
async fn the_latest_success_outside_a_backfill_is_kept() {
    const DAY: i64 = 24 * 60;
    let database = Database::fresh().await;
    let pool = &database.pool;
    let scheduled = finished_chain(pool, "basics", "echo", &[4000 * DAY], false).await;
    let backfilled = finished_chain(pool, "basics", "echo", &[3900 * DAY], false).await;
    sqlx::query("UPDATE downbeat.chain SET backfill_id = 1 WHERE chain_id = $1")
        .bind(backfilled)
        .execute(pool)
        .await
        .unwrap();

    measure::prune(pool, definition()).await.unwrap();

    assert_eq!(chains(pool).await, vec![scheduled]);
}

// History is kept from a chain's end, not from when it was started, which may be long before.
#[tokio::test]
async fn a_run_started_a_month_ahead_that_just_failed_stays() {
    let (database, rpc) = fresh_local_rpc().await;
    let later = Timestamp::now() + SignedDuration::from_hours(31 * 24);
    let run = rpc.start_task_with("panics", input(()).wait_until(later)).await.run_id();
    // 31 days pass.
    sqlx::raw_sql(
        "UPDATE downbeat.chain SET started_at = started_at - interval '31 days';
         UPDATE downbeat.run SET created_at = created_at - interval '31 days', run_at = run_at - interval '31 days',
                due_at = due_at - interval '31 days', expires_at = expires_at - interval '31 days'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "failed");
    eventually(&database.pool, ALL_DELIVERED, SOON).await;
    let runs_left = "SELECT count(*) FROM downbeat.run";

    measure::prune(&database.pool, definition()).await.unwrap();
    assert_eq!(count(&database.pool, runs_left).await, 1, "a failure of seconds ago stays in the history");

    age_ended_runs(&database).await;
    measure::prune(&database.pool, definition()).await.unwrap();
    assert_eq!(count(&database.pool, runs_left).await, 0, "it goes once its end is old too");
}

#[tokio::test]
async fn audit_pruning_is_not_wedged_by_five_thousand_undelivered_rows() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    // 5,050 old audit rows held in event_delivery with lower audit_ids, followed by 10 old
    // delivered rows with higher audit_ids: pruning must skip the held rows and delete all 10.
    sqlx::raw_sql(
        "WITH held AS (
             INSERT INTO downbeat.audit (at, actor, action)
             SELECT now() - interval '14 months', 'held', 'test'
               FROM generate_series(1, 5050)
             RETURNING audit_id
         )
         INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM held;
         INSERT INTO downbeat.audit (at, actor, action)
         SELECT now() - interval '13 months', 'prunable', 'test'
           FROM generate_series(1, 10);",
    )
    .execute(pool)
    .await
    .unwrap();

    measure::prune(pool, definition()).await.unwrap();

    let (held_left, prunable_left): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE actor = 'held'), count(*) FILTER (WHERE actor = 'prunable')
           FROM downbeat.audit WHERE action = 'test'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((held_left, prunable_left), (5050, 0), "undelivered rows stay while prunable ones are deleted");
}
