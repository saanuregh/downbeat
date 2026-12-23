//! A database of its own for each test, and rows put straight into its tables.

use std::sync::atomic::{AtomicUsize, Ordering};

use sqlx::{Connection, PgConnection, PgPool};
use tokio::sync::{Mutex, OnceCell};
use uuid::Uuid;

const TEMPLATE_SLOTS: usize = 8;
static TEMPLATE_DBS: OnceCell<Vec<String>> = OnceCell::const_new();
static TEMPLATE_LOCKS: [Mutex<()>; TEMPLATE_SLOTS] = [const { Mutex::const_new(()) }; TEMPLATE_SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);

fn base_url() -> String {
    std::env::var("TESTS_DATABASE_URL").expect("TESTS_DATABASE_URL is not set; run the tests with mise-tasks/test-rust")
}

/// Creates and migrates a small pool of template databases per test binary, so `Database::fresh`
/// clones them in parallel instead of running the full schema migration for every test.
async fn template_dbs(base: &str) -> &'static [String] {
    TEMPLATE_DBS
        .get_or_init(|| async {
            let mut admin = PgConnection::connect(base).await.expect("the test cluster is reachable");
            let prefix = format!("downbeat_template_{}", std::process::id());
            let first = format!("{prefix}_0");
            sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {first}")))
                .execute(&mut admin)
                .await
                .expect("a template database");
            let url = base.replacen("/postgres", &format!("/{first}"), 1);
            downbeat::migrate(&url).await.expect("the template schema is migrated");
            // Ensure `downbeat::migrate`'s dropped pool has no lingering backend before cloning.
            loop {
                sqlx::query(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()",
                )
                .bind(&first)
                .execute(&mut admin)
                .await
                .unwrap();
                let remaining: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname = $1")
                        .bind(&first)
                        .fetch_one(&mut admin)
                        .await
                        .unwrap();
                if remaining == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut names = Vec::with_capacity(TEMPLATE_SLOTS);
            names.push(first.clone());
            for slot in 1..TEMPLATE_SLOTS {
                let copy = format!("{prefix}_{slot}");
                sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {copy} TEMPLATE {first}")))
                    .execute(&mut admin)
                    .await
                    .expect("a template database clone");
                names.push(copy);
            }
            let _ = admin.close().await;
            names
        })
        .await
        .as_slice()
}

/// A database of its own for one test, created in the throwaway cluster `mise-tasks/test-rust` starts.
pub struct Database {
    pub url: String,
    pub pool: PgPool,
    name: String,
}

impl Database {
    pub async fn fresh() -> Database {
        let base = base_url();
        let templates = template_dbs(&base).await;
        let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed) % TEMPLATE_SLOTS;
        let name = format!("test_{}", Uuid::new_v4().simple());
        {
            // Postgres rejects concurrent `CREATE DATABASE ... TEMPLATE` on the same source DB.
            let _guard = TEMPLATE_LOCKS[slot].lock().await;
            let mut admin = PgConnection::connect(&base).await.expect("the test cluster is reachable");
            sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name} TEMPLATE {}", templates[slot])))
                .execute(&mut admin)
                .await
                .expect("a test database from template");
            let _ = admin.close().await;
        }
        let url = base.replacen("/postgres", &format!("/{name}"), 1);
        let pool = PgPool::connect(&url).await.expect("the test database is reachable");
        Database { url, pool, name }
    }

    /// A database of its own with nothing in it: no `downbeat` schema.
    pub async fn empty() -> Database {
        let base = base_url();
        let mut admin = PgConnection::connect(&base).await.expect("the test cluster is reachable");
        let name = format!("test_{}", Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .expect("a test database");
        let _ = admin.close().await;
        let url = base.replacen("/postgres", &format!("/{name}"), 1);
        let pool = PgPool::connect(&url).await.expect("the test database is reachable");
        Database { url, pool, name }
    }

    /// Pauses a task directly in the database, so the runs started after stay queued until the test
    /// lets them go with `release`.
    pub async fn hold(&self, task: &str) {
        sqlx::query("INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ('task', $1, 'test', 'held')")
            .bind(task)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    /// Lifts every pause `hold` made.
    pub async fn release(&self) {
        sqlx::query("DELETE FROM downbeat.pause WHERE paused_by = 'test'").execute(&self.pool).await.unwrap();
    }
}

/// Drops the database once its test is done, so the cluster's memory does not grow with every test.
/// On a thread of its own, because the test's runtime is shutting down; a drop still under way when
/// the test process exits is left, and the throwaway cluster goes with it.
impl Drop for Database {
    fn drop(&mut self) {
        let statement = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let mut admin = PgConnection::connect(&base_url()).await.expect("the test cluster is reachable");
                sqlx::query(sqlx::AssertSqlSafe(statement))
                    .execute(&mut admin)
                    .await
                    .expect("the test database is dropped");
                let _ = admin.close().await;
            });
        });
    }
}

/// Puts `count` queued runs of a task straight into the table, each its own chain and input.
pub async fn seed_queued(database: &Database, task: &str, count: i64) {
    seed_backlog(database, Backlog { task, count, priority: None, turn_key: None }).await;
}

/// Queued runs of one task in the `default` queue, due now, put straight into the table.
pub struct Backlog<'a> {
    pub task: &'a str,
    pub count: i64,
    /// Every run's priority; random from 0 to 10 when `None`.
    pub priority: Option<i16>,
    /// One turn key every run shares; each its own when `None`.
    pub turn_key: Option<&'a str>,
}

impl<'a> Backlog<'a> {
    /// Runs of one task, all at one priority, each with its own turn.
    pub fn at_priority(task: &'a str, count: i64, priority: i16) -> Self {
        Backlog { task, count, priority: Some(priority), turn_key: None }
    }
}

/// Puts a backlog into the table, each run its own chain and input.
pub async fn seed_backlog(database: &Database, backlog: Backlog<'_>) {
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task)
                    SELECT gen_random_uuid(), 'basics', $1 FROM generate_series(1, $2) RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input, input_hash, turn_key,
                                   for_date)
         SELECT gen_random_uuid(), $1, 'default', coalesce($3, (random() * 10)::int), now(), 'client', chain_id,
                jsonb_build_object('n', (random() * 1000000)::int, 'text', chain_id::text), md5(chain_id::text),
                coalesce($4, $1 || '@' || CURRENT_DATE || ':' || md5(chain_id::text)), CURRENT_DATE
           FROM c",
    )
    .bind(backlog.task)
    .bind(backlog.count)
    .bind(backlog.priority)
    .bind(backlog.turn_key)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE downbeat.run").execute(&database.pool).await.unwrap();
}

/// Marks one queued run of a turn as running, so the turn's other runs wait for it.
pub async fn start_one_of_turn(database: &Database, turn_key: &str) {
    sqlx::query(
        "UPDATE downbeat.run SET status = 'running', calls = 1, lease_owner = 'serving'
          WHERE run_id = (SELECT run_id FROM downbeat.run WHERE finished_at IS NULL AND turn_key = $1 LIMIT 1)",
    )
    .bind(turn_key)
    .execute(&database.pool)
    .await
    .unwrap();
}

/// Moves every run of a task back to having been queued two hours ago.
pub async fn queued_two_hours_ago(database: &Database, task: &str) {
    sqlx::query("UPDATE downbeat.run SET created_at = now() - interval '2 hours' WHERE task_name = $1")
        .bind(task)
        .execute(&database.pool)
        .await
        .unwrap();
}

/// Marks the first `count` runs by id as running, with a live lease held by the worker that
/// `worker_serving` adds.
pub async fn start_first_runs(database: &Database, count: i64) {
    sqlx::query(
        "UPDATE downbeat.run SET status = 'running', calls = 1, lease_owner = 'serving',
                lease_expires_at = now() + interval '3 minutes', function_started_at = now()
          WHERE run_id IN (SELECT run_id FROM downbeat.run WHERE finished_at IS NULL ORDER BY run_id LIMIT $1)",
    )
    .bind(count)
    .execute(&database.pool)
    .await
    .unwrap();
}

/// A worker `serving`, seen just now.
pub async fn worker_serving(database: &Database) {
    sqlx::query("INSERT INTO downbeat.worker (worker_id, build) VALUES ('serving', 'b')")
        .execute(&database.pool)
        .await
        .unwrap();
}

/// Fills the history with `per_day` finished runs a day for the last `days` days, each its own
/// chain, spread evenly over time and over `tasks`: nine in ten succeeded, then failed and skipped.
pub async fn seed_history(database: &Database, tasks: &[String], days: i64, per_day: i64) {
    sqlx::query(
        "WITH n AS (SELECT g, now() - g * (86400.0 / $3) * interval '1 second' AS at
                      FROM generate_series(1, $2 * $3) AS g),
              c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
                    SELECT gen_random_uuid(), 'basics', $1[1 + g % cardinality($1)], at FROM n
                    RETURNING chain_id, first_task, started_at)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, created_at,
                                           calls, status, skipped_because, failed_because, reason, started_at, finished_at,
                                           for_date)
         SELECT gen_random_uuid(), first_task, 'default', 0, started_at, 'client', chain_id, started_at, 1,
                o.status, o.skipped_because, o.failed_because, o.reason,
                started_at, started_at + (1 + (hashtext(chain_id::text) & 2147483647) % 20) * interval '1 second',
                started_at::date
           FROM c CROSS JOIN LATERAL (
                SELECT * FROM (VALUES ('succeeded', NULL, NULL, 'Succeeded.'),
                                      ('failed', NULL, 'error', 'Failed: an error.'),
                                      ('skipped', 'not_accepted', NULL, 'Skipped: a task does not accept this input.'))
                                AS o(status, skipped_because, failed_because, reason)
                 WHERE o.status = CASE WHEN (hashtext(c.chain_id::text) & 2147483647) % 100 < 90 THEN 'succeeded'
                                       WHEN (hashtext(c.chain_id::text) & 2147483647) % 100 < 97 THEN 'failed'
                                       ELSE 'skipped' END) o",
    )
    .bind(tasks)
    .bind(days)
    .bind(per_day)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE downbeat.chain, downbeat.run").execute(&database.pool).await.unwrap();
}

/// Runs one statement that takes no parameters.
pub async fn execute(database: &Database, statement: &'static str) {
    sqlx::query(statement).execute(&database.pool).await.unwrap();
}

/// Puts a queued run of a task straight into the table, with this stored input.
pub async fn insert_queued(database: &Database, task: &str, input: serde_json::Value) -> Uuid {
    insert_queued_with_timeout(database, task, input, None).await
}

/// The same with a timeout of its own, an interval such as `2 seconds`; `0` is no timeout.
pub async fn insert_queued_with_timeout(
    database: &Database,
    task: &str,
    input: serde_json::Value,
    timeout: Option<&str>,
) -> Uuid {
    let run_id = Uuid::new_v4();
    let chain_id = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_task) VALUES ($1, 'runtime_rules', $2)")
        .bind(chain_id)
        .bind(task)
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, input, input_hash, turn_key,
                                   for_date, timeout_override)
         VALUES ($1, $2, 'default', 0, now(), 'client', $3, $4, md5($1::text), $2 || '@' || CURRENT_DATE || ':' || md5($1::text),
                 CURRENT_DATE, $5::text::interval)",
    )
    .bind(run_id)
    .bind(task)
    .bind(chain_id)
    .bind(input)
    .bind(timeout)
    .execute(&database.pool)
    .await
    .unwrap();
    run_id
}

/// Moves every chain's start and the end of its runs ten years back, far past any retention.
pub async fn age_every_chain(database: &Database) {
    execute(database, "UPDATE downbeat.chain SET started_at = now() - interval '10 years'").await;
    age_ended_runs(database).await;
}

/// Moves the end of every run that ended lately ten years back, keeping their order.
pub async fn age_ended_runs(database: &Database) {
    execute(
        database,
        "UPDATE downbeat.run SET finished_at = finished_at - interval '10 years', marked_at = marked_at - interval '10 years'
          WHERE finished_at > now() - interval '1 year'",
    )
    .await;
}

/// Records an event with this `detail`, `age` old (an interval such as `2 days`), waiting to be
/// delivered; returns its id.
pub async fn pending_event(executor: impl sqlx::PgExecutor<'_>, detail: serde_json::Value, age: &str) -> i64 {
    sqlx::query_scalar(
        "WITH a AS (INSERT INTO downbeat.audit (at, actor, action, detail)
         VALUES (now() - $2::interval, 'test', 'event', $1) RETURNING audit_id),
         d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
         SELECT audit_id FROM a",
    )
    .bind(detail)
    .bind(age)
    .fetch_one(executor)
    .await
    .unwrap()
}

/// Puts a chain of one or more finished runs of `task` straight into the tables, started and
/// finished this many minutes ago (one run per entry); returns the chain.
pub async fn finished_chain(pool: &PgPool, pipeline: &str, task: &str, minutes_ago: &[i64], notify: bool) -> Uuid {
    let chain = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
         VALUES ($1, $2, $3, now() - make_interval(mins => $4))",
    )
    .bind(chain)
    .bind(pipeline)
    .bind(task)
    .bind(i32::try_from(minutes_ago[0]).unwrap())
    .execute(pool)
    .await
    .unwrap();
    for minutes in minutes_ago {
        sqlx::query(
            "WITH h AS (
                INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id,
                        created_at, status, reason, finished_at, for_date)
                VALUES ($1, $2, 'default', 0, now(), 'person', $3, now() - make_interval(mins => $4), 'succeeded',
                        'Succeeded.', now() - make_interval(mins => $4), CURRENT_DATE)
                RETURNING run_id)
             INSERT INTO downbeat.run_delivery (run_id, deliver_after) SELECT run_id, now() + interval '1 day' FROM h WHERE $5",
        )
        .bind(Uuid::new_v4())
        .bind(task)
        .bind(chain)
        .bind(i32::try_from(*minutes).unwrap())
        .bind(notify)
        .execute(pool)
        .await
        .unwrap();
    }
    chain
}

/// How a run put straight into the history by [`ended_yesterday`] ended.
#[derive(Debug, Clone, Copy, Default)]
// Each flag is its own stored fact of the run.
#[allow(clippy::struct_excessive_bools)]
pub struct Ended<'a> {
    pub task: &'a str,
    pub status: &'a str,
    pub warned: bool,
    pub marked: bool,
    pub expired_quietly: bool,
    pub dry_run: bool,
}

impl<'a> Ended<'a> {
    pub fn new(task: &'a str, status: &'a str) -> Self {
        Ended { task, status, ..Ended::default() }
    }
}

/// Puts a finished run straight into the history, in a chain of its own, as if it had ended a day
/// ago, a second after it started; returns its id.
pub async fn ended_yesterday(pool: &PgPool, ended: Ended<'_>) -> Uuid {
    let run = Uuid::new_v4();
    let reason = if ended.warned { "Succeeded with a warning: rows skipped." } else { "It ended." };
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task, started_at)
                    VALUES (gen_random_uuid(), 'basics', $2, now() - interval '1 day 1 second')
                    RETURNING chain_id, started_at)
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, created_at,
                                           dry_run, calls, status, reason, warnings, started_at, finished_at,
                                           marked_by, marked_at, expired_quietly, for_date)
         SELECT $1, $2, 'default', 0, started_at, 'client', chain_id, started_at, $8, 1, $3, $4,
                CASE WHEN $5 THEN ARRAY['rows skipped'] END, started_at, started_at + interval '1 second',
                CASE WHEN $6 THEN 'alice' END, CASE WHEN $6 THEN now() END, $7, started_at::date
           FROM c",
    )
    .bind(run)
    .bind(ended.task)
    .bind(ended.status)
    .bind(reason)
    .bind(ended.warned)
    .bind(ended.marked)
    .bind(ended.expired_quietly)
    .bind(ended.dry_run)
    .execute(pool)
    .await
    .unwrap();
    run
}

/// True once no finished run waits to be delivered.
pub const ALL_DELIVERED: &str = "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)";

/// Runs one statement whose one parameter is this run.
pub async fn sql(database: &Database, statement: &'static str, run: Uuid) {
    sqlx::query(statement).bind(run).execute(&database.pool).await.unwrap();
}

/// As if worker `gone-1` had claimed the run and started its function an hour ago, then vanished.
pub async fn lost_an_hour_ago(database: &Database, run_id: Uuid) {
    sql(
        database,
        "UPDATE downbeat.run SET status = 'running', fence = fence + 1, lease_owner = 'gone-1', calls = 1,
                lease_expires_at = now() - interval '1 hour', function_started_at = now() - interval '1 hour'
          WHERE run_id = $1",
        run_id,
    )
    .await;
}

/// The chain of this run.
pub async fn chain_of(database: &Database, run: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT chain_id FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

/// How many runs of `task` there are in `chain`.
pub async fn count_in_chain(pool: &PgPool, task: &str, chain: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE task_name = $1 AND chain_id = $2")
        .bind(task)
        .bind(chain)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// How many runs of `task` have not finished.
pub async fn count_unfinished(pool: &PgPool, task: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE task_name = $1 AND finished_at IS NULL")
        .bind(task)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// What an action may change, to show a preview or a refusal wrote nothing: each table's rows, by
/// the columns an action would change.
pub async fn snapshot(database: &Database) -> Vec<String> {
    let queries = [
        "SELECT count(*) || ':' || coalesce(md5(string_agg(run_id || status || run_at || coalesce(queued_because, '') || calls, ',' ORDER BY run_id)), '') FROM downbeat.run WHERE finished_at IS NULL",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(run_id || status, ',' ORDER BY run_id)), '') FROM downbeat.run WHERE finished_at IS NOT NULL",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(chain_id || coalesce(cancelled_at::text, ''), ',' ORDER BY chain_id)), '') FROM downbeat.chain",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(kind || name || coalesce(until::text, '') || paused_by, ',' ORDER BY kind, name)), '') FROM downbeat.pause",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(override_id || ':' || date, ',' ORDER BY override_id)), '') FROM downbeat.schedule_override",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(backfill_id || state || reached || coalesce(current_chain_id::text, ''), ',' ORDER BY backfill_id)), '') FROM downbeat.backfill",
        "SELECT count(*)::text FROM downbeat.audit WHERE action <> 'event'",
    ];
    let mut rows = Vec::new();
    for query in queries {
        rows.push(sqlx::query_scalar(query).fetch_one(&database.pool).await.unwrap());
    }
    rows
}
