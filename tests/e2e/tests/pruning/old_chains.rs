//! Pruning removes old history a whole chain at a time, in any role, in batches, and never a chain
//! that is still in use; it removes the other rows that expire too.

use crate::support;

use super::chains;

use downbeat::{InAppClient, measure};
use downbeat_e2e::{definition, *};
use sqlx::PgPool;
use support::{App, Database, SOON, eventually, finished, finished_chain};
use uuid::Uuid;

#[tokio::test]
async fn old_chains_go_unless_they_are_unfinished_awaiting_a_callback_or_a_latest_success() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);

    let mut echoes = Vec::new();
    for text in ["first", "second", "latest"] {
        let run = client.start(echo, Text { text: text.into() }).await.unwrap();
        finished(&database.pool, run.run_id(), SOON).await;
        echoes.push(run.run_id());
    }
    let waiting = client.start(waits_for_file, Text { text: "/nonexistent/downbeat-test".into() }).await.unwrap();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls > 0)", waiting.run_id()),
        SOON,
    )
    .await;
    eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)", SOON).await;
    app.stop();

    let [first, second, latest, unfinished] = [
        chain_of(&database, echoes[0]).await,
        chain_of(&database, echoes[1]).await,
        chain_of(&database, echoes[2]).await,
        chain_of(&database, waiting.run_id()).await,
    ];

    // Everything is far past its retention; the second echo's callback has not been delivered.
    sqlx::query("UPDATE downbeat.chain SET started_at = now() - interval '10 years'")
        .execute(&database.pool)
        .await
        .unwrap();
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
    let first_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE chain_id = $1")
        .bind(first)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(first_rows, 0, "a pruned chain's history goes with it");
}

// The latest success is dated by when it was marked, if later, and a dry run is none.
#[tokio::test]
async fn the_latest_success_kept_is_the_one_overdue_checks_read() {
    let database = Database::fresh().await;
    let runs = successes_in_their_own_chains(&database, 3).await;
    let [marked, older, dry] =
        [chain_of(&database, runs[0]).await, chain_of(&database, runs[1]).await, chain_of(&database, runs[2]).await];
    sqlx::query("UPDATE downbeat.run_history SET marked_at = now() + interval '1 minute' WHERE run_id = $1")
        .bind(runs[0])
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.run_history SET dry_run = true WHERE run_id = $1")
        .bind(runs[2])
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.chain SET started_at = now() - interval '10 years'")
        .execute(&database.pool)
        .await
        .unwrap();

    downbeat::measure::prune(&database.pool, definition()).await.unwrap();

    let kept: Vec<Uuid> =
        sqlx::query_scalar("SELECT chain_id FROM downbeat.chain").fetch_all(&database.pool).await.unwrap();
    assert!(kept.contains(&marked), "the success marked last stays");
    assert!(!kept.contains(&older), "an older success goes");
    assert!(!kept.contains(&dry), "a dry run that finished last goes: it is not a success");
}

#[tokio::test]
async fn a_dry_run_that_ended_last_does_not_replace_the_latest_success() {
    let database = Database::fresh().await;
    let runs = successes_in_their_own_chains(&database, 2).await;
    let [real, dry] = [chain_of(&database, runs[0]).await, chain_of(&database, runs[1]).await];
    sqlx::query("UPDATE downbeat.run_history SET dry_run = true WHERE run_id = $1")
        .bind(runs[1])
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.chain SET started_at = now() - interval '10 years'")
        .execute(&database.pool)
        .await
        .unwrap();

    downbeat::measure::prune(&database.pool, definition()).await.unwrap();

    let kept: Vec<Uuid> =
        sqlx::query_scalar("SELECT chain_id FROM downbeat.chain").fetch_all(&database.pool).await.unwrap();
    assert!(kept.contains(&real), "the last real success stays");
    assert!(!kept.contains(&dry), "the dry run goes");
}

/// Runs `child_pid`, which starts nothing after it, `count` times one after the other, so each
/// chain holds one succeeded run, and waits until every callback is delivered.
async fn successes_in_their_own_chains(database: &Database, count: i64) -> Vec<Uuid> {
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(database);
    let mut runs = Vec::new();
    for n in 1..=count {
        let run = client.start(child_pid, Number { n }).await.unwrap().run_id();
        finished(&database.pool, run, SOON).await;
        runs.push(run);
    }
    eventually(
        &database.pool,
        "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run) AND NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)",
        SOON,
    )
    .await;
    app.stop();
    runs
}

async fn chain_of(database: &Database, run: Uuid) -> Uuid {
    sqlx::query_scalar(
        "SELECT chain_id FROM downbeat.run_history WHERE run_id = $1
         UNION ALL SELECT chain_id FROM downbeat.run WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn keep_chains_at_most_keeps_that_many_of_the_newest_chains() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    // `ticker` keeps at most 20 chains.
    let mut runs = Vec::new();
    for _ in 0..23 {
        let run = client.start(ticker, ()).await.unwrap();
        finished(&database.pool, run.run_id(), SOON).await;
        runs.push(run.run_id());
    }
    eventually(
        &database.pool,
        "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run) AND NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)",
        SOON,
    )
    .await;

    downbeat::measure::prune(&database.pool, definition()).await.unwrap();

    let kept: Vec<Uuid> = sqlx::query_scalar(
        "SELECT h.run_id FROM downbeat.run_history h JOIN downbeat.chain c USING (chain_id)
          WHERE h.task_name = 'ticker' ORDER BY h.finished_at",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(kept, runs[3..], "the three oldest chains go, the newest twenty stay");
}

#[tokio::test]
async fn pruning_passes_over_a_chain_whose_lock_is_held() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    let mut runs = Vec::new();
    for text in ["old", "latest"] {
        let run = client.start(echo, Text { text: text.into() }).await.unwrap().run_id();
        finished(&database.pool, run, SOON).await;
        runs.push(run);
    }
    eventually(
        &database.pool,
        "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run) AND NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)",
        SOON,
    )
    .await;
    app.stop();
    let old = chain_of(&database, runs[0]).await;
    sqlx::query("UPDATE downbeat.chain SET started_at = now() - interval '10 years'")
        .execute(&database.pool)
        .await
        .unwrap();

    // As if a run in the chain were ending right now.
    let mut ending = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.chain WHERE chain_id = $1 FOR NO KEY UPDATE")
        .bind(old)
        .execute(&mut *ending)
        .await
        .unwrap();
    downbeat::measure::prune(&database.pool, definition()).await.unwrap();
    let exists = || async {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM downbeat.chain WHERE chain_id = $1)")
            .bind(old)
            .fetch_one(&database.pool)
            .await
            .unwrap()
    };
    assert!(exists().await, "a chain whose lock is held is passed over");
    ending.commit().await.unwrap();

    downbeat::measure::prune(&database.pool, definition()).await.unwrap();
    assert!(!exists().await, "and removed on the next pass");
}

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn one_pass_removes_more_old_chains_than_one_batch_holds() {
    let pool = Database::fresh().await.pool;
    // Pruning deletes 500 chains per statement; 1,201 needs three statements in the same pass.
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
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
async fn pruning_removes_expired_keys_overrides_audit_rows_pauses_and_workers() {
    let pool = Database::fresh().await.pool;
    for statement in [
        "INSERT INTO downbeat.idempotency (actor, task_name, key, run_id, created_at) VALUES
            ('local/local', 'echo', 'old', gen_random_uuid(), now() - interval '8 days'),
            ('local/local', 'echo', 'recent', gen_random_uuid(), now() - interval '6 days')",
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
    let pool = Database::fresh().await.pool;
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

// 13.1: pruning removes chains in statements of at most 500.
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

// 13.1: pruning runs in every role; its first pass runs at start.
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
        "INSERT INTO downbeat.idempotency (actor, task_name, key, run_id, created_at)
         SELECT 'local/local', 'echo', 'k-' || n, gen_random_uuid(), now() - interval '8 days'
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
