//! A database of its own for each test, and rows put straight into its tables.

use sqlx::PgPool;
use uuid::Uuid;

/// A database of its own for one test, created in the throwaway cluster `mise-tasks/test-rust` starts.
pub struct Database {
    pub url: String,
    pub pool: PgPool,
}

impl Database {
    pub async fn fresh() -> Database {
        let database = Database::empty().await;
        downbeat::migrate(&database.url).await.expect("the engine's tables are created");
        database
    }

    /// A database of its own with nothing in it: no `downbeat` schema.
    pub async fn empty() -> Database {
        let base = std::env::var("DOWNBEAT_TEST_DATABASE_URL")
            .expect("DOWNBEAT_TEST_DATABASE_URL is not set; run the tests with mise-tasks/test-rust");
        let admin = PgPool::connect(&base).await.expect("the test cluster is reachable");
        let name = format!("test_{}", Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
            .expect("a test database");
        admin.close().await;
        let url = base.replacen("/postgres", &format!("/{name}"), 1);
        let pool = PgPool::connect(&url).await.expect("the test database is reachable");
        Database { url, pool }
    }

    /// Pauses a job directly in the database, so the runs started after stay queued until the test
    /// lets them go with `release`.
    pub async fn hold(&self, job: &str) {
        sqlx::query("INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ('job', $1, 'test', 'held')")
            .bind(job)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    /// Lifts every pause `hold` made.
    pub async fn release(&self) {
        sqlx::query("DELETE FROM downbeat.pause WHERE paused_by = 'test'").execute(&self.pool).await.unwrap();
    }
}

/// Puts `count` queued runs of a job straight into the table, each its own chain and input.
pub async fn seed_queued(database: &Database, job: &str, count: i64) {
    seed_backlog(database, Backlog { job, count, priority: None, turn_key: None }).await;
}

/// Queued runs of one job in the `default` queue, due now, put straight into the table.
pub struct Backlog<'a> {
    pub job: &'a str,
    pub count: i64,
    /// Every run's priority; random from 0 to 10 when `None`.
    pub priority: Option<i16>,
    /// One turn key every run shares; each its own when `None`.
    pub turn_key: Option<&'a str>,
}

impl<'a> Backlog<'a> {
    /// Runs of one job, all at one priority, each with its own turn.
    pub fn at_priority(job: &'a str, count: i64, priority: i16) -> Self {
        Backlog { job, count, priority: Some(priority), turn_key: None }
    }
}

/// Puts a backlog into the table, each run its own chain and input.
pub async fn seed_backlog(database: &Database, backlog: Backlog<'_>) {
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_job)
                    SELECT gen_random_uuid(), 'basics', $1 FROM generate_series(1, $2) RETURNING chain_id)
         INSERT INTO downbeat.run (run_id, job_name, queue, priority, due_at, started_by, chain_id, input, input_hash, turn_key)
         SELECT gen_random_uuid(), $1, 'default', coalesce($3, (random() * 10)::int), now(), 'client', chain_id,
                jsonb_build_object('n', (random() * 1000000)::int, 'text', chain_id::text), md5(chain_id::text),
                coalesce($4, $1 || ':' || md5(chain_id::text))
           FROM c",
    )
    .bind(backlog.job)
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
          WHERE run_id = (SELECT run_id FROM downbeat.run WHERE turn_key = $1 LIMIT 1)",
    )
    .bind(turn_key)
    .execute(&database.pool)
    .await
    .unwrap();
}

/// Moves every run of a job back to having been queued two hours ago.
pub async fn queued_two_hours_ago(database: &Database, job: &str) {
    sqlx::query("UPDATE downbeat.run SET created_at = now() - interval '2 hours' WHERE job_name = $1")
        .bind(job)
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
          WHERE run_id IN (SELECT run_id FROM downbeat.run ORDER BY run_id LIMIT $1)",
    )
    .bind(count)
    .execute(&database.pool)
    .await
    .unwrap();
}

/// A worker `serving`, seen just now, with these jobs in its build.
pub async fn worker_serving(database: &Database, jobs: &[&str]) {
    sqlx::query("INSERT INTO downbeat.worker (worker_id, jobs, build) VALUES ('serving', $1, 'b')")
        .bind(jobs)
        .execute(&database.pool)
        .await
        .unwrap();
}

/// Fills the history with `per_day` finished runs a day for the last `days` days, each its own
/// chain, spread evenly over time and over `jobs`: nine in ten succeeded, then failed and skipped.
pub async fn seed_history(database: &Database, jobs: &[String], days: i64, per_day: i64) {
    sqlx::query(
        "WITH n AS (SELECT g, now() - g * (86400.0 / $3) * interval '1 second' AS at
                      FROM generate_series(1, $2 * $3) AS g),
              c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_job, started_at)
                    SELECT gen_random_uuid(), 'basics', $1[1 + g % cardinality($1)], at FROM n
                    RETURNING chain_id, first_job, started_at)
         INSERT INTO downbeat.run_history (run_id, job_name, queue, priority, due_at, started_by, chain_id, created_at,
                                           calls, status, skipped_because, failed_because, reason, started_at, finished_at)
         SELECT gen_random_uuid(), first_job, 'default', 0, started_at, 'client', chain_id, started_at, 1,
                o.status, o.skipped_because, o.failed_because, o.reason,
                started_at, started_at + (1 + (hashtext(chain_id::text) & 2147483647) % 20) * interval '1 second'
           FROM c CROSS JOIN LATERAL (
                SELECT * FROM (VALUES ('succeeded', NULL, NULL, 'Succeeded.'),
                                      ('failed', NULL, 'error', 'Failed: an error.'),
                                      ('skipped', 'condition_false', NULL, 'Skipped: a condition is false.'))
                                AS o(status, skipped_because, failed_because, reason)
                 WHERE o.status = CASE WHEN (hashtext(c.chain_id::text) & 2147483647) % 100 < 90 THEN 'succeeded'
                                       WHEN (hashtext(c.chain_id::text) & 2147483647) % 100 < 97 THEN 'failed'
                                       ELSE 'skipped' END) o",
    )
    .bind(jobs)
    .bind(days)
    .bind(per_day)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE downbeat.chain, downbeat.run_history").execute(&database.pool).await.unwrap();
}

/// Runs one statement that takes no parameters.
pub async fn execute(database: &Database, statement: &'static str) {
    sqlx::query(statement).execute(&database.pool).await.unwrap();
}

/// Puts a chain of one or more finished runs of `job` straight into the tables, started and
/// finished this many minutes ago (one run per entry); returns the chain.
pub async fn finished_chain(pool: &PgPool, pipeline: &str, job: &str, minutes_ago: &[i64], notify: bool) -> Uuid {
    let chain = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO downbeat.chain (chain_id, pipeline, first_job, started_at)
         VALUES ($1, $2, $3, now() - make_interval(mins => $4))",
    )
    .bind(chain)
    .bind(pipeline)
    .bind(job)
    .bind(i32::try_from(minutes_ago[0]).unwrap())
    .execute(pool)
    .await
    .unwrap();
    for minutes in minutes_ago {
        sqlx::query(
            "WITH h AS (
                INSERT INTO downbeat.run_history (run_id, job_name, queue, priority, due_at, started_by, chain_id,
                        created_at, status, reason, finished_at)
                VALUES ($1, $2, 'default', 0, now(), 'person', $3, now() - make_interval(mins => $4), 'succeeded',
                        'Succeeded.', now() - make_interval(mins => $4))
                RETURNING run_id)
             INSERT INTO downbeat.run_delivery (run_id, deliver_after) SELECT run_id, now() + interval '1 day' FROM h WHERE $5",
        )
        .bind(Uuid::new_v4())
        .bind(job)
        .bind(chain)
        .bind(i32::try_from(*minutes).unwrap())
        .bind(notify)
        .execute(pool)
        .await
        .unwrap();
    }
    chain
}

/// True once no finished run waits to be delivered.
pub const ALL_DELIVERED: &str = "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)";

/// Runs one statement whose one parameter is this run.
pub async fn sql(database: &Database, statement: &'static str, run: Uuid) {
    sqlx::query(statement).bind(run).execute(&database.pool).await.unwrap();
}

/// The chain of this run, whether it is still in `run` or already in `run_history`.
pub async fn chain_of(database: &Database, run: Uuid) -> Uuid {
    sqlx::query_scalar(
        "SELECT chain_id FROM downbeat.run WHERE run_id = $1
         UNION ALL SELECT chain_id FROM downbeat.run_history WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}
